//! Batched HTTP JSON-RPC 2.0 `scruple-electrum` client over [`ScrupleTransport`].
//!
//! Works identically across Web WASM, Desktop, and FOSS Android with strict
//! `features.network` validation, response byte caps, UTXO row validation,
//! newest-first globally deduplicated address history, and 0-conf DSProof queries.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use scruple_cash_core::Network;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::coin_selection::SpendableUtxo;
use crate::onchain::fees::{FeeHistogramEntry, FeeRatePresets};
use crate::onchain::tx::{expected_genesis_hash, verify_block_header_hex, OutPoint};
use crate::traits::ScrupleTransport;
use crate::{Hash32, L1_DUST_FLOOR_GRAINS, MAINNET_COINBASE_MATURITY, MIN_RELAY_FEE_PER_BYTE};

const DEFAULT_MAX_BATCH_SIZE: usize = 100;
const MAX_ALLOWED_BATCH_SIZE: usize = 500;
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
    #[serde(default)]
    pub genesis_hash: Option<String>,
    #[serde(default)]
    pub max_batch_size: Option<usize>,
    #[serde(default)]
    pub max_subscriptions: Option<usize>,
    /// True when `/health` returned HTTP 503 or `synced: false` (indexer lagging behind node).
    #[serde(default)]
    pub indexer_lagging: bool,
    #[serde(default)]
    pub node_height: Option<u64>,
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
    /// Affected address hashes/addresses reported by `scruple-electrum` (`blockchain.dsproof.list`).
    #[serde(default)]
    pub affected_addresses: Vec<String>,
}

/// Structured response returned by `blockchain.transaction.broadcast`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElectrumBroadcastResult {
    pub txid: String,
    #[serde(default)]
    pub fee: u64,
    #[serde(default)]
    pub bytes: usize,
    #[serde(default)]
    pub fast_fluff: bool,
}

/// Structured response returned by `blockchain.transaction.bump` (Ownership-Proven FSS-RBF).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElectrumBumpResult {
    pub txid: String,
    #[serde(default)]
    pub fee: u64,
    #[serde(default)]
    pub bytes: usize,
    #[serde(default)]
    pub replaced_txids: Vec<String>,
}

/// Single output inside verbose `blockchain.transaction.get [txid, true]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerboseTxOutput {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub amount: u64,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub addr_hash: String,
    #[serde(default)]
    pub addr_version: u8,
}

/// Verbose transaction returned by `blockchain.transaction.get [txid, true]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerboseTransaction {
    #[serde(default)]
    pub txid: String,
    #[serde(default)]
    pub block_hash: Option<String>,
    #[serde(default)]
    pub block_height: Option<u64>,
    #[serde(default)]
    pub confirmations: u32,
    #[serde(default)]
    pub double_spend_detected: bool,
    #[serde(default)]
    pub fee: Option<u64>,
    #[serde(default)]
    pub fee_per_byte: Option<f64>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub hex: Option<String>,
    #[serde(default)]
    pub outputs: Vec<VerboseTxOutput>,
}

/// Detailed L1 payment verification outcome (fails closed on 0-conf double-spend alerts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1PaymentVerification {
    pub txid: String,
    pub paid_grains: u64,
    pub confirmations: u32,
    pub confirmed: bool,
    pub double_spend_detected: bool,
    pub block_height: Option<u64>,
    pub spv_merkle_verified: bool,
}

/// Scruple dual-root SPV Merkle inclusion proof (`blockchain.transaction.get_merkle`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxMerkleProof {
    pub block_height: u64,
    pub pos: u32,
    #[serde(default)]
    pub tx_branch: Vec<String>,
    pub wt_root: String,
}

/// Block header summary (`blockchain.block.header`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockHeaderSummary {
    pub height: u64,
    pub hash: String,
    pub prev_hash: String,
    pub merkle_root: String,
    pub timestamp: u64,
    #[serde(default)]
    pub target_bits: Option<u32>,
    #[serde(default)]
    pub nonce: Option<u64>,
    #[serde(default)]
    pub hex: Option<String>,
}

impl BlockHeaderSummary {
    /// Cryptographically validate header integrity (`BLAKE3("scruple-header-v1", hex) == hash`,
    /// canonical compact `target_bits`, and matching fields). Fails CLOSED if `hex` is absent.
    pub fn verify_integrity(&self) -> Result<(), String> {
        if !is_64_hex(self.hash.trim())
            || !is_64_hex(self.prev_hash.trim())
            || !is_64_hex(self.merkle_root.trim())
        {
            return Err("block header contains non-64-hex hash field".into());
        }
        let hex_str = self
            .hex
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "block header missing raw hex for cryptographic SPV verification".to_string()
            })?;
        verify_block_header_hex(
            hex_str,
            &self.hash,
            &self.prev_hash,
            &self.merkle_root,
            self.timestamp,
            self.target_bits,
            self.nonce,
        )?;
        Ok(())
    }
}

fn parse_hash32_hex(s: &str) -> Option<Hash32> {
    let bytes = hex::decode(s.trim()).ok()?;
    bytes.try_into().ok()
}

fn blake3_domain(domain: &[u8], data: &[u8]) -> Hash32 {
    let mut h = blake3::Hasher::new();
    h.update(domain);
    h.update(data);
    *h.finalize().as_bytes()
}

/// Cryptographically verify a Scruple dual-root SPV Merkle inclusion proof against
/// `expected_merkle_root` from the block header (`scruple-merkle-leaf`, `scruple-merkle-node`,
/// `scruple-block-root-v1`).
pub fn verify_tx_merkle_inclusion(
    txid_hex: &str,
    proof: &TxMerkleProof,
    expected_merkle_root_hex: &str,
) -> bool {
    let Some(txid) = parse_hash32_hex(txid_hex) else {
        return false;
    };
    let Some(expected_root) = parse_hash32_hex(expected_merkle_root_hex) else {
        return false;
    };
    let Some(wt_root) = parse_hash32_hex(&proof.wt_root) else {
        return false;
    };
    if proof.tx_branch.len() > 32 {
        return false;
    }
    let mut cur = blake3_domain(b"scruple-merkle-leaf", &txid);
    for (level_idx, sib_hex) in proof.tx_branch.iter().enumerate() {
        let Some(sib) = parse_hash32_hex(sib_hex) else {
            return false;
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-merkle-node");
        if ((proof.pos >> level_idx) & 1) == 0 {
            hasher.update(&cur);
            hasher.update(&sib);
        } else {
            hasher.update(&sib);
            hasher.update(&cur);
        }
        cur = *hasher.finalize().as_bytes();
    }
    let mut combined = [0u8; 64];
    combined[..32].copy_from_slice(&cur);
    combined[32..].copy_from_slice(&wt_root);
    let computed_root = blake3_domain(b"scruple-block-root-v1", &combined);
    computed_root == expected_root
}

/// Returns `true` strictly for definite server-side broadcast/bump rejections where
/// the transaction was NOT admitted to the mempool, making it safe to roll back a
/// write-ahead pending spend lock. Ambiguous transport/timeout/5xx errors return `false`
/// so retries cannot accidentally double-spend already-broadcast inputs.
pub fn is_definite_broadcast_rejection(err: &ScrupleError) -> bool {
    matches!(
        err,
        ScrupleError::Electrum {
            code: Some(-32002 | -32602 | -32006),
            ..
        }
    )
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
    #[serde(default)]
    genesis_hash: Option<String>,
    #[serde(default)]
    coinbase_maturity: Option<u64>,
    #[serde(default = "default_dust")]
    dust_floor: u64,
    #[serde(default = "default_min_fee")]
    min_relay_fee_per_byte: u64,
    #[serde(default)]
    max_batch_size: Option<usize>,
    #[serde(default)]
    max_subscriptions: Option<usize>,
}

fn default_maturity_for_network(network: Network) -> u64 {
    match network {
        Network::Mainnet => MAINNET_COINBASE_MATURITY,
        Network::Testnet => 6,
        Network::Devnet => 2,
    }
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
    node_height: Option<u64>,
    synced: Option<bool>,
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
    #[serde(default)]
    affected_addresses: Vec<String>,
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
    max_batch_size: AtomicUsize,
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
            max_batch_size: AtomicUsize::new(DEFAULT_MAX_BATCH_SIZE),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_fee_rate_per_byte: DEFAULT_MAX_FEE_RATE_PER_BYTE,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Current effective JSON-RPC batch chunk size (respecting server-advertised `max_batch_size`).
    pub fn effective_max_batch_size(&self) -> usize {
        self.max_batch_size
            .load(Ordering::Relaxed)
            .clamp(1, MAX_ALLOWED_BATCH_SIZE)
    }

    /// Update the client's batch chunk size (clamped to `[1, 500]`).
    pub fn set_max_batch_size(&self, max_batch_size: usize) {
        self.max_batch_size.store(
            max_batch_size.clamp(1, MAX_ALLOWED_BATCH_SIZE),
            Ordering::Relaxed,
        );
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
        let chunk_size = self.effective_max_batch_size();
        let mut out = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(chunk_size) {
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

    /// Fetch verified chain tip info & validate `features.network` and `features.genesis_hash` strictly.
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
        let expected_genesis = hex::encode(expected_genesis_hash(network));
        let server_genesis = features
            .genesis_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ScrupleError::InvalidResponse(
                    "scruple-electrum server.features missing required genesis_hash".into(),
                )
            })?;
        if !server_genesis.eq_ignore_ascii_case(&expected_genesis) {
            return Err(ScrupleError::NetworkMismatch {
                expected: format!("{} (genesis {expected_genesis})", network_name(network)),
                actual: format!("{} (genesis {server_genesis})", network_name(network)),
            });
        }
        if let Some(server_max_batch) = features.max_batch_size {
            self.set_max_batch_size(server_max_batch);
        }

        let health_url = format!("{}/health", self.base_url);
        // `scruple-electrum` returns valid health JSON on both HTTP 200 and HTTP 503 (when lagging > 10 blocks).
        // Never silently report `height = 0` when `/health` fails or omits `height` (`SCR-09`).
        let resp = self.transport.get(&health_url).await?;
        if !((200..300).contains(&resp.status) || resp.status == 503) {
            return Err(ScrupleError::Transport(format!(
                "electrum GET /health failed with HTTP {}",
                resp.status
            )));
        }
        if resp.body.len() > 65_536 {
            return Err(ScrupleError::InvalidResponse(format!(
                "electrum /health response {} bytes exceeds 65536-byte cap",
                resp.body.len()
            )));
        }
        let h: HealthDto = serde_json::from_slice(&resp.body)
            .map_err(|e| ScrupleError::InvalidResponse(format!("electrum /health JSON decode: {e}")))?;
        let height = h.height.ok_or_else(|| {
            ScrupleError::InvalidResponse("electrum /health response missing chain height".into())
        })?;
        let node_height = h.node_height;
        let indexer_lagging = resp.status == 503 || h.synced == Some(false);
        let best_block_hash = h.tip_hash.or(h.best_block_hash);
        let mempool_count = h.mempool_txs;

        Ok(ChainTipInfo {
            network,
            height,
            best_block_hash,
            mempool_count,
            coinbase_maturity: features
                .coinbase_maturity
                .unwrap_or_else(|| default_maturity_for_network(network)),
            dust_floor: features.dust_floor.max(L1_DUST_FLOOR_GRAINS),
            min_relay_fee_per_byte: features
                .min_relay_fee_per_byte
                .max(MIN_RELAY_FEE_PER_BYTE),
            genesis_hash: Some(server_genesis.to_ascii_lowercase()),
            max_batch_size: features
                .max_batch_size
                .map(|sz| sz.clamp(1, MAX_ALLOWED_BATCH_SIZE)),
            max_subscriptions: features.max_subscriptions,
            indexer_lagging,
            node_height,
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

    /// Fetch raw hex transaction by `txid`, returning `None` if unknown (`-32001` `NOT_FOUND`).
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
                code: Some(-32001), ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Broadcast a signed canonical transaction hex; parses `BroadcastResult` JSON object
    /// (with fallback for legacy bare-string txid responses).
    pub async fn broadcast_transaction(
        &self,
        tx_hex: &str,
        fast_fluff: bool,
    ) -> ScrupleResult<ElectrumBroadcastResult> {
        let params = if fast_fluff {
            json!([tx_hex, true])
        } else {
            json!([tx_hex])
        };
        let val: Value = self.call("blockchain.transaction.broadcast", params).await?;
        if let Some(txid) = val.as_str() {
            return Ok(ElectrumBroadcastResult {
                txid: txid.to_ascii_lowercase(),
                fee: 0,
                bytes: 0,
                fast_fluff,
            });
        }
        let mut parsed: ElectrumBroadcastResult = serde_json::from_value(val).map_err(|e| {
            ScrupleError::InvalidResponse(format!(
                "electrum result (blockchain.transaction.broadcast): {e}"
            ))
        })?;
        parsed.txid = parsed.txid.to_ascii_lowercase();
        Ok(parsed)
    }

    /// Broadcast an Ownership-Proven FSS-RBF `TxBump` hex; parses `BumpResult` JSON object
    /// (with fallback for legacy bare-string txid responses).
    pub async fn bump_transaction(&self, bump_hex: &str) -> ScrupleResult<ElectrumBumpResult> {
        let val: Value = self
            .call("blockchain.transaction.bump", json!([bump_hex]))
            .await?;
        if let Some(txid) = val.as_str() {
            return Ok(ElectrumBumpResult {
                txid: txid.to_ascii_lowercase(),
                fee: 0,
                bytes: 0,
                replaced_txids: Vec::new(),
            });
        }
        let mut parsed: ElectrumBumpResult = serde_json::from_value(val).map_err(|e| {
            ScrupleError::InvalidResponse(format!(
                "electrum result (blockchain.transaction.bump): {e}"
            ))
        })?;
        parsed.txid = parsed.txid.to_ascii_lowercase();
        for r in &mut parsed.replaced_txids {
            *r = r.to_ascii_lowercase();
        }
        Ok(parsed)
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

    /// Fetch verbose transaction details (`blockchain.transaction.get [txid, true]`),
    /// returning `Ok(None)` when the server reports `-32001` (`NOT_FOUND`).
    pub async fn get_transaction_verbose(
        &self,
        txid: &str,
    ) -> ScrupleResult<Option<VerboseTransaction>> {
        match self
            .call::<Value>("blockchain.transaction.get", json!([txid.trim(), true]))
            .await
        {
            Ok(Value::Null) => Ok(None),
            Ok(val) => {
                let mut tx: VerboseTransaction = serde_json::from_value(val).map_err(|e| {
                    ScrupleError::InvalidResponse(format!(
                        "electrum verbose transaction decode: {e}"
                    ))
                })?;
                tx.txid = tx.txid.to_ascii_lowercase();
                Ok(Some(tx))
            }
            Err(ScrupleError::Electrum {
                code: Some(-32001), ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Fetch Scruple dual-root SPV Merkle inclusion proof (`blockchain.transaction.get_merkle`).
    pub async fn get_transaction_merkle(
        &self,
        txid: &str,
        height: u64,
    ) -> ScrupleResult<TxMerkleProof> {
        self.call(
            "blockchain.transaction.get_merkle",
            json!([txid.trim(), height]),
        )
        .await
    }

    /// Fetch block header summary at `height` (`blockchain.block.header`).
    pub async fn get_block_header(&self, height: u64) -> ScrupleResult<BlockHeaderSummary> {
        self.call("blockchain.block.header", json!([height])).await
    }

    /// Fetch mempool fee histogram buckets (`mempool.get_fee_histogram`).
    pub async fn get_mempool_fee_histogram(&self) -> ScrupleResult<Vec<FeeHistogramEntry>> {
        let raw: Vec<Value> = self.call("mempool.get_fee_histogram", json!([])).await?;
        let mut out = Vec::with_capacity(raw.len());
        for entry in raw {
            if let Some(arr) = entry.as_array()
                && arr.len() >= 2
                && let (Some(rate), Some(bytes)) = (arr[0].as_f64(), arr[1].as_u64())
            {
                out.push(FeeHistogramEntry {
                    fee_rate_per_byte: rate,
                    bytes,
                });
            }
        }
        Ok(out)
    }

    /// Batch-fetch `blockchain.estimatefee` (`[1]`, `[3]`, `[6]`) + `mempool.get_fee_histogram`
    /// in a single HTTP round-trip and compute quiet-mempool-safe `Eco / Normal / Priority` presets.
    pub async fn get_fee_presets(
        &self,
        min_relay_fee: u64,
        mempool_txs: usize,
    ) -> FeeRatePresets {
        let calls = vec![
            ("blockchain.estimatefee".to_string(), json!([1])),
            ("blockchain.estimatefee".to_string(), json!([3])),
            ("blockchain.estimatefee".to_string(), json!([6])),
            ("mempool.get_fee_histogram".to_string(), json!([])),
        ];
        let Ok(results) = self.batch::<Value>(&calls).await else {
            return FeeRatePresets::quiet_defaults(min_relay_fee, mempool_txs, 0);
        };
        let parse_est = |v: Option<&Value>| -> Option<u64> {
            let f = v?.as_f64()?;
            if f.is_finite() && f > 0.0 {
                Some((f.ceil() as u64).max(MIN_RELAY_FEE_PER_BYTE))
            } else {
                None
            }
        };
        let est1 = parse_est(results.first());
        let est3 = parse_est(results.get(1));
        let est6 = parse_est(results.get(2));
        let mut histogram = Vec::new();
        if let Some(arr) = results.get(3).and_then(Value::as_array) {
            for item in arr {
                if let Some(pair) = item.as_array()
                    && pair.len() >= 2
                    && let (Some(rate), Some(bytes)) = (pair[0].as_f64(), pair[1].as_u64())
                {
                    histogram.push(FeeHistogramEntry {
                        fee_rate_per_byte: rate,
                        bytes,
                    });
                }
            }
        }
        FeeRatePresets::from_electrum_signals(min_relay_fee, est1, est3, est6, &histogram, mempool_txs)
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
                affected_addresses: item
                    .affected_addresses
                    .into_iter()
                    .map(|a| a.trim().to_ascii_lowercase())
                    .filter(|a| !a.is_empty())
                    .collect(),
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
                    "genesis_hash": hex::encode(expected_genesis_hash(Network::Mainnet)),
                    "coinbase_maturity": 24,
                    "dust_floor": 5000,
                    "min_relay_fee_per_byte": 1
                }),
                "blockchain.estimatefee" => json!(2.5),
                "blockchain.transaction.broadcast" => {
                    let tx_hex = v["params"][0].as_str().unwrap_or("");
                    if tx_hex == "legacy_bare" {
                        json!("bb".repeat(32))
                    } else if tx_hex == "reject_32002" {
                        return Ok(HttpResponse {
                            status: 200,
                            body: serde_json::to_vec(&json!({
                                "jsonrpc":"2.0",
                                "id":id,
                                "error":{"code":-32002,"message":"bad tx"}
                            }))
                            .unwrap(),
                        });
                    } else {
                        json!({
                            "txid": "cc".repeat(32),
                            "fee": 420,
                            "bytes": 380,
                            "fast_fluff": v["params"].get(1).and_then(Value::as_bool).unwrap_or(false)
                        })
                    }
                }
                "blockchain.transaction.bump" => json!({
                    "txid": "dd".repeat(32),
                    "fee": 900,
                    "bytes": 395,
                    "replaced_txids": ["cc".repeat(32)]
                }),
                "blockchain.transaction.get" => {
                    let txid = v["params"][0].as_str().unwrap_or("");
                    if txid == "missing_32001" {
                        return Ok(HttpResponse {
                            status: 200,
                            body: serde_json::to_vec(&json!({
                                "jsonrpc":"2.0",
                                "id":id,
                                "error":{"code":-32001,"message":"not found"}
                            }))
                            .unwrap(),
                        });
                    } else if txid == "err_32004" {
                        return Ok(HttpResponse {
                            status: 200,
                            body: serde_json::to_vec(&json!({
                                "jsonrpc":"2.0",
                                "id":id,
                                "error":{"code":-32004,"message":"internal failure"}
                            }))
                            .unwrap(),
                        });
                    }
                    json!("deadbeef")
                }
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

    #[tokio::test]
    async fn electrum_broadcast_bump_error_codes_and_spv_merkle() {
        let client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(MockElectrumTransport),
        );

        // Structured BroadcastResult JSON object + fast_fluff
        let b_obj = client.broadcast_transaction("00deadbeef", true).await.unwrap();
        assert_eq!(b_obj.txid, "cc".repeat(32));
        assert_eq!(b_obj.fee, 420);
        assert!(b_obj.fast_fluff);

        // Legacy bare-string fallback
        let b_str = client.broadcast_transaction("legacy_bare", false).await.unwrap();
        assert_eq!(b_str.txid, "bb".repeat(32));

        // Definite rejection classification (-32002 rolls back; transport error does not)
        let rej_err = client.broadcast_transaction("reject_32002", false).await.unwrap_err();
        assert!(is_definite_broadcast_rejection(&rej_err));
        assert!(!is_definite_broadcast_rejection(&ScrupleError::Transport("timeout".into())));

        // Structured BumpResult JSON object
        let bump = client.bump_transaction("01deadbeef").await.unwrap();
        assert_eq!(bump.txid, "dd".repeat(32));
        assert_eq!(bump.replaced_txids, vec!["cc".repeat(32)]);

        // -32001 NOT_FOUND -> Ok(None), while -32004 propagates Err
        assert!(client.get_raw_transaction("missing_32001").await.unwrap().is_none());
        assert!(client.get_raw_transaction("err_32004").await.is_err());

        // Dual-root SPV Merkle inclusion proof verification (valid vs tampered)
        let txid_bytes = [0x11u8; 32];
        let sib_bytes = [0x22u8; 32];
        let leaf = blake3_domain(b"scruple-merkle-leaf", &txid_bytes);
        let mut h_tx = blake3::Hasher::new();
        h_tx.update(b"scruple-merkle-node");
        h_tx.update(&leaf);
        h_tx.update(&sib_bytes);
        let tx_root = *h_tx.finalize().as_bytes();
        let wt_root = [0x33u8; 32];
        let mut combined = [0u8; 64];
        combined[..32].copy_from_slice(&tx_root);
        combined[32..].copy_from_slice(&wt_root);
        let header_merkle = hex::encode(blake3_domain(b"scruple-block-root-v1", &combined));

        let valid_proof = TxMerkleProof {
            block_height: 100,
            pos: 0,
            tx_branch: vec![hex::encode(sib_bytes)],
            wt_root: hex::encode(wt_root),
        };
        assert!(verify_tx_merkle_inclusion(
            &hex::encode(txid_bytes),
            &valid_proof,
            &header_merkle
        ));
        // Tampering with sibling or header root must fail closed!
        assert!(!verify_tx_merkle_inclusion(
            &hex::encode(txid_bytes),
            &valid_proof,
            &"ff".repeat(32)
        ));
    }

    #[test]
    fn deserializes_coinbase_tx_and_history_with_null_fee() {
        let coinbase_tx_json = format!(
            r#"{{
                "txid": "{}",
                "block_hash": "{}",
                "block_height": 1,
                "confirmations": 10,
                "double_spend_detected": false,
                "fee": null,
                "fee_per_byte": null,
                "status": "confirmed",
                "timestamp": 1796421900,
                "outputs": [
                    {{"index": 0, "amount": 100000000, "address": "xsl1p...", "addr_hash": "{}", "addr_version": 1}}
                ]
            }}"#,
            "11".repeat(32),
            "22".repeat(32),
            "33".repeat(32),
        );
        let vtx: VerboseTransaction = serde_json::from_str(&coinbase_tx_json).unwrap();
        assert_eq!(vtx.fee, None);
        assert_eq!(vtx.outputs.len(), 1);
    }

    #[test]
    fn rejects_merkle_branch_deeper_than_32() {
        let proof = TxMerkleProof {
            block_height: 100,
            pos: 0,
            tx_branch: vec!["aa".repeat(32); 33],
            wt_root: "bb".repeat(32),
        };
        assert!(!verify_tx_merkle_inclusion(
            &"11".repeat(32),
            &proof,
            &"cc".repeat(32),
        ));
    }

    #[tokio::test]
    async fn rejects_wrong_genesis_hash_and_parses_503_health() {
        struct BadGenesisAnd503Transport {
            bad_genesis: bool,
        }

        #[async_trait(?Send)]
        impl ScrupleTransport for BadGenesisAnd503Transport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/health") {
                    return Ok(HttpResponse {
                        status: 503,
                        body: br#"{"status":"degraded","network":"mainnet","height":500,"node_height":525,"synced":false,"tip_hash":null,"mempool_txs":7}"#.to_vec(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }

            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                let genesis = if self.bad_genesis {
                    "ff".repeat(32)
                } else {
                    hex::encode(expected_genesis_hash(Network::Mainnet))
                };
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "network": "mainnet",
                            "genesis_hash": genesis,
                            "coinbase_maturity": 24,
                            "dust_floor": 5000,
                            "min_relay_fee_per_byte": 1,
                            "max_batch_size": 100,
                            "max_subscriptions": 500
                        }
                    }))
                    .unwrap(),
                })
            }
        }

        let bad_client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(BadGenesisAnd503Transport { bad_genesis: true }),
        );
        assert!(matches!(
            bad_client.get_chain_info().await,
            Err(ScrupleError::NetworkMismatch { .. })
        ));

        let lagging_client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(BadGenesisAnd503Transport { bad_genesis: false }),
        );
        let tip = lagging_client.get_chain_info().await.unwrap();
        assert_eq!(tip.height, 500);
        assert_eq!(tip.node_height, Some(525));
        assert!(tip.indexer_lagging);
        assert_eq!(tip.best_block_hash, None);
        assert_eq!(tip.max_batch_size, Some(100));
        assert_eq!(tip.max_subscriptions, Some(500));
    }

    #[tokio::test]
    async fn fails_closed_on_missing_genesis_health_failure_missing_hex_and_clamps_batch() {
        use std::sync::Mutex;

        // 1. Missing/empty genesis_hash MUST fail closed (`P2-24`).
        struct MissingGenesisTransport {
            empty_str: bool,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for MissingGenesisTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 200,
                    body: br#"{"height":10,"tip_hash":"aa"}"#.to_vec(),
                })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                let res = if self.empty_str {
                    json!({"network":"mainnet","genesis_hash":"   "})
                } else {
                    json!({"network":"mainnet"})
                };
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":res})).unwrap(),
                })
            }
        }
        let c_none = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(MissingGenesisTransport { empty_str: false }),
        );
        assert!(c_none.get_chain_info().await.is_err());
        let c_empty = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(MissingGenesisTransport { empty_str: true }),
        );
        assert!(c_empty.get_chain_info().await.is_err());

        // 2. SPV BlockHeaderSummary::verify_integrity() MUST fail closed when `hex` is None (`P2-24`).
        let no_hex = BlockHeaderSummary {
            height: 10,
            hash: "11".repeat(32),
            prev_hash: "22".repeat(32),
            merkle_root: "33".repeat(32),
            timestamp: 1_796_421_900,
            target_bits: Some(0x1e0fffff),
            nonce: Some(1),
            hex: None,
        };
        assert!(no_hex.verify_integrity().is_err());

        // 3. Failed `/health` MUST return Err instead of silently reporting height = 0 (`P2-37`).
        struct FailingHealthAndSmallBatchTransport {
            fail_health: bool,
            observed_batch_lens: Mutex<Vec<usize>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for FailingHealthAndSmallBatchTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/health") {
                    if self.fail_health {
                        return Ok(HttpResponse {
                            status: 502,
                            body: b"bad gateway".to_vec(),
                        });
                    }
                    return Ok(HttpResponse {
                        status: 200,
                        body: br#"{"height":4242,"tip_hash":"abcd"}"#.to_vec(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: Value = serde_json::from_str(body_json).unwrap();
                if let Some(arr) = v.as_array() {
                    self.observed_batch_lens.lock().unwrap().push(arr.len());
                    let resp: Vec<Value> = arr
                        .iter()
                        .map(|item| {
                            json!({
                                "jsonrpc": "2.0",
                                "id": item["id"],
                                "result": []
                            })
                        })
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                let id = v["id"].as_u64().unwrap();
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "network": "mainnet",
                            "genesis_hash": hex::encode(expected_genesis_hash(Network::Mainnet)),
                            "max_batch_size": 2
                        }
                    }))
                    .unwrap(),
                })
            }
        }
        let fail_t = Arc::new(FailingHealthAndSmallBatchTransport {
            fail_health: true,
            observed_batch_lens: Mutex::new(Vec::new()),
        });
        let fail_client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            fail_t,
        );
        assert!(fail_client.get_chain_info().await.is_err());

        // 4. `ElectrumClient` updates & respects server-advertised `max_batch_size = 2` (`P2-37`).
        let small_t = Arc::new(FailingHealthAndSmallBatchTransport {
            fail_health: false,
            observed_batch_lens: Mutex::new(Vec::new()),
        });
        let small_client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::clone(&small_t),
        );
        let tip = small_client.get_chain_info().await.unwrap();
        assert_eq!(tip.height, 4242);
        assert_eq!(small_client.effective_max_batch_size(), 2);
        let addrs: Vec<(String, u32)> = (0..5u32).map(|i| (format!("{i:064x}"), i)).collect();
        let _ = small_client.get_utxos(&addrs).await.unwrap();
        assert_eq!(*small_t.observed_batch_lens.lock().unwrap(), vec![2, 2, 1]);
    }
}
