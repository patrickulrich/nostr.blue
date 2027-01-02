//! Electrum Cash / Fulcrum JSON-RPC 1.4/1.5 client over [`BchFulcrumTransport`].
//!
//! Enforces:
//! - Post-fork BCH CashTokens activation block `792,772` SHA256d checkpoint on every mainnet handshake
//! - Lossless raw transaction hex fetching (`verbose = false`) with txid hash verification
//! - Batched `listunspent` (`token_data` parsing) and `get_history` (50 scripthashes per batch)
//! - 80-byte block header decoding for confirmed timestamps & SPV Merkle inclusion verification
//! - 0-conf Double-Spend Proof (`blockchain.transaction.dsproof.get`) queries

use bitcoin::hashes::{sha256d, Hash};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::coin_selection::{DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE};
use crate::error::{BchError, BchResult};
use crate::hd::BchNetwork;
use crate::traits::{BchFulcrumTransport, BchRpcRequest};
use crate::tx::{compute_txid_hex, parse_raw_tx_hex, ParsedRawTx};

/// Post-BTC/BSV/XEC BCH CashTokens activation checkpoint height.
pub const BCH_CHECKPOINT_HEIGHT: u64 = 792_772;

/// Unix timestamp of mainnet block `792,772` (2023-05-15 CashTokens upgrade).
pub const BCH_CHECKPOINT_TIME_SECS: u64 = 1_684_150_000;

/// Expected display-order SHA256d block hash at mainnet height `792,772`.
pub const BCH_CHECKPOINT_HASH: &str =
    "000000000000000002b678c471841c3e404ec7ae9ca9c32026fe27eb6e3a1ed1";

/// Exact 80-byte raw mainnet block header hex at height `792,772` (`nBits = 0x1805842c`,
/// timestamp `1_684_157_063`, `SHA256d == BCH_CHECKPOINT_HASH`).
pub const BCH_CHECKPOINT_RAW_HEADER_HEX: &str =
    "00e0f122c658c4b3ec581022fc9ebef8120ea4dbce35d180903234010000000000000000e5da79ced7891d29e9e213eb83d68b91e161056b2252f11af1dcf2fa0ce14793873262642c84051842540178";

/// Maximum permitted compact PoW target on BCH mainnet (`nBits = 0x197fffff`, difficulty ~33.55M:
/// ~6,000x easier than the May 2023 ~200G trough yet ~7.21e16x harder than regtest `0x207fffff`).
pub const MAX_MAINNET_TARGET_BITS: u32 = 0x197f_ffff;

/// Bitcoin `nLockTime` block-height ceiling (`< 500_000_000`, above which values are Unix timestamps).
pub const LOCKTIME_HEIGHT_MAX: u64 = 499_999_999;

/// Tight upper bound on plausible BCH chain tip height at `now_secs`:
/// `792_772 + (elapsed / 600) + (elapsed / 6_000) + 1_000` (+10% drift + 1,000 blocks).
pub fn max_plausible_chain_tip(now_secs: u64, network: BchNetwork) -> u64 {
    if network != BchNetwork::Mainnet {
        return LOCKTIME_HEIGHT_MAX;
    }
    let elapsed_secs = now_secs.saturating_sub(BCH_CHECKPOINT_TIME_SECS);
    BCH_CHECKPOINT_HEIGHT
        .saturating_add(elapsed_secs / 600)
        .saturating_add(elapsed_secs / 6_000)
        .saturating_add(1_000)
        .min(LOCKTIME_HEIGHT_MAX)
}

pub use nostrblue_protocol::bch_types::{BchDsProof, CURATED_FULCRUM_MAINNET_SERVERS};

const BATCH_CHUNK_SIZE: usize = 50;
const RAW_TX_BATCH_CHUNK_SIZE: usize = 25;

/// Verified Fulcrum connection handshake metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FulcrumHandshake {
    pub server_software: String,
    pub protocol_version: (u32, u32),
    #[serde(default)]
    pub protocol_patch: u32,
    pub tip_height: u64,
    pub tip_hash: Option<String>,
    pub checkpoint_verified: bool,
}

impl FulcrumHandshake {
    /// Full negotiated Electrum Cash `(major, minor, patch)` version tuple.
    pub const fn protocol_semver(&self) -> (u32, u32, u32) {
        (
            self.protocol_version.0,
            self.protocol_version.1,
            self.protocol_patch,
        )
    }

    /// Returns `true` when the server supports `blockchain.scripthash.unsubscribe`
    /// (Electrum Cash `1.4.2+`).
    pub const fn supports_scripthash_unsubscribe(&self) -> bool {
        let (maj, min, patch) = self.protocol_semver();
        maj > 1 || (maj == 1 && (min > 4 || (min == 4 && patch >= 2)))
    }

    /// Returns `true` when the server supports live Double-Spend Proof push subscriptions
    /// (`blockchain.transaction.dsproof.subscribe` / `unsubscribe`, Fulcrum / Electrum Cash `>= 1.4.2`).
    pub const fn supports_dsproof_subscriptions(&self) -> bool {
        self.supports_scripthash_unsubscribe()
    }
}

/// Decoded 80-byte Bitcoin Cash block header metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockHeaderInfo {
    pub height: u64,
    /// Display-order (big-endian) 64-char hex block hash.
    pub block_hash: String,
    /// Internal-order (little-endian) 32-byte Merkle root hex for SPV branch verification.
    pub merkle_root_le_hex: String,
    /// Block header Unix timestamp (bytes `68..72` LE).
    pub timestamp: u64,
}

/// One UTXO row returned by `blockchain.scripthash.listunspent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FulcrumUtxoRow {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub height: u64,
    /// True if Fulcrum 1.5+ reported a non-null `token_data` object on this UTXO.
    pub has_token_data: bool,
}

/// One history row returned by `blockchain.scripthash.get_history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FulcrumHistoryRow {
    pub txid: String,
    /// `> 0` confirmed height, `0` unconfirmed mempool, `-1` unconfirmed with unconfirmed parents.
    pub height: i64,
    pub fee_sats: Option<u64>,
}

/// SPV Merkle inclusion proof returned by `blockchain.transaction.get_merkle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchMerkleProof {
    pub block_height: u64,
    pub pos: u64,
    /// Display-order 64-char hex sibling hashes from leaf to root.
    pub merkle: Vec<String>,
}

/// Confirmation metadata parsed from `blockchain.transaction.get(txid, true)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerboseTxStatus {
    pub confirmations: Option<u64>,
    pub blockhash: Option<String>,
}

/// Batch of raw 80-byte headers returned by Electrum 1.4/1.5 `blockchain.block.headers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FulcrumHeadersChunk {
    pub count: u64,
    pub max: u64,
    pub headers: Vec<[u8; 80]>,
}

/// Historical block header + Electrum 1.4 checkpoint Merkle inclusion proof returned by
/// `blockchain.block.header(height, cp_height)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointHeaderProof {
    pub height: u64,
    pub cp_height: u64,
    pub raw_header: [u8; 80],
    /// Display-order 64-char lowercase hex Merkle root of headers `0..=cp_height`.
    pub root: String,
    /// Display-order 64-char lowercase hex sibling hashes from leaf (`height`) to `root`.
    pub branch: Vec<String>,
}

/// High-level Electrum Cash / Fulcrum RPC client.
pub struct FulcrumClient<'a, T: BchFulcrumTransport> {
    transport: &'a T,
}

impl<'a, T: BchFulcrumTransport> FulcrumClient<'a, T> {
    pub fn new(transport: &'a T) -> Self {
        Self { transport }
    }

    pub fn transport(&self) -> &'a T {
        self.transport
    }

    /// Return cached handshake metadata if this persistent transport already completed
    /// `server.version` + checkpoint verification, otherwise perform [`Self::handshake`] once
    /// and cache it on the transport.
    ///
    /// Electrum Cash / Fulcrum servers reject a second `server.version` call on the same
    /// session (`"server.version already sent"`), so all wallet operations MUST call
    /// `ensure_handshake` rather than repeating `handshake`.
    pub async fn ensure_handshake(&self, network: BchNetwork) -> BchResult<FulcrumHandshake> {
        if let Some(hs) = self.transport.handshake_info()
            && (network != BchNetwork::Mainnet || hs.checkpoint_verified)
        {
            return Ok(hs);
        }
        let hs = self.handshake(network).await?;
        self.transport.set_handshake_info(hs.clone());
        Ok(hs)
    }

    /// Ensure the session handshake is verified AND refresh the server's live `(tip_height,
    /// tip_hash)` via `blockchain.headers.subscribe` without re-sending `server.version`.
    ///
    /// Used by `BchHeaderChain::sync_headers_step` so same-height competing tips and newly mined
    /// blocks are always observed even on long-lived connections with a cached handshake.
    pub async fn ensure_handshake_with_fresh_tip(
        &self,
        network: BchNetwork,
    ) -> BchResult<FulcrumHandshake> {
        if let Some(mut hs) = self.transport.handshake_info()
            && (network != BchNetwork::Mainnet || hs.checkpoint_verified)
        {
            let (tip_height, tip_hash) = self.fetch_live_tip(network).await?;
            hs.tip_height = tip_height;
            hs.tip_hash = tip_hash;
            self.transport.set_handshake_info(hs.clone());
            return Ok(hs);
        }
        let hs = self.handshake(network).await?;
        self.transport.set_handshake_info(hs.clone());
        Ok(hs)
    }

    async fn fetch_live_tip(&self, network: BchNetwork) -> BchResult<(u64, Option<String>)> {
        let tip_val = self
            .transport
            .call("blockchain.headers.subscribe", vec![])
            .await?;
        let tip_height = tip_val
            .get("height")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| BchError::Electrum {
                method: "blockchain.headers.subscribe".into(),
                code: None,
                message: "missing tip height".into(),
            })?;
        let tip_hash = if network == BchNetwork::Mainnet {
            if !(BCH_CHECKPOINT_HEIGHT..=LOCKTIME_HEIGHT_MAX).contains(&tip_height) {
                return Err(BchError::Electrum {
                    method: "blockchain.headers.subscribe".into(),
                    code: None,
                    message: format!(
                        "implausible mainnet tip height {tip_height} outside {BCH_CHECKPOINT_HEIGHT}..={LOCKTIME_HEIGHT_MAX}"
                    ),
                });
            }
            let tip_hex = tip_val
                .get("hex")
                .and_then(|v| v.as_str())
                .ok_or_else(|| BchError::Electrum {
                    method: "blockchain.headers.subscribe".into(),
                    code: None,
                    message: "missing mainnet tip header hex".into(),
                })?;
            let tip_info = decode_block_header_for_network(network, tip_height, tip_hex)?;
            Some(tip_info.block_hash)
        } else {
            tip_val
                .get("hex")
                .and_then(|v| v.as_str())
                .and_then(|h| decode_block_header_for_network(network, tip_height, h).ok())
                .map(|info| info.block_hash)
        };
        Ok((tip_height, tip_hash))
    }

    /// Negotiate Electrum protocol version (`1.4`/`1.5.2`), verify the BCH mainnet post-fork
    /// block `792,772` SHA256d checkpoint, and read the current chain tip height.
    pub async fn handshake(&self, network: BchNetwork) -> BchResult<FulcrumHandshake> {
        let ver_val = self
            .transport
            .call(
                "server.version",
                vec![json!("nostr.blue"), json!(["1.4", "1.5.2"])],
            )
            .await?;
        let arr = ver_val.as_array().ok_or_else(|| {
            BchError::Electrum {
                method: "server.version".into(),
                code: None,
                message: "expected 2-element array".into(),
            }
        })?;
        let server_software = arr
            .first()
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let proto_str = arr.get(1).and_then(|v| v.as_str()).unwrap_or("1.4");
        let (proto_major, proto_minor, protocol_patch) = parse_protocol_version_triplet(proto_str);
        let protocol_version = (proto_major, proto_minor);

        let checkpoint_verified = if network == BchNetwork::Mainnet {
            let hdr_hex = self
                .transport
                .call("blockchain.block.header", vec![json!(BCH_CHECKPOINT_HEIGHT)])
                .await?
                .as_str()
                .ok_or_else(|| {
                    BchError::CheckpointMismatch("server returned non-string checkpoint header".into())
                })?
                .to_string();
            let info = decode_block_header_for_network(network, BCH_CHECKPOINT_HEIGHT, &hdr_hex)?;
            if info.block_hash != BCH_CHECKPOINT_HASH {
                return Err(BchError::CheckpointMismatch(format!(
                    "height {} hash {} != expected BCH mainnet {}",
                    BCH_CHECKPOINT_HEIGHT, info.block_hash, BCH_CHECKPOINT_HASH
                )));
            }
            true
        } else {
            false
        };

        let (tip_height, tip_hash) = self.fetch_live_tip(network).await?;

        Ok(FulcrumHandshake {
            server_software,
            protocol_version,
            protocol_patch,
            tip_height,
            tip_hash,
            checkpoint_verified,
        })
    }

    /// Fetch and decode an 80-byte block header at `height` (timestamp + SPV Merkle root),
    /// enforcing network PoW rules.
    pub async fn get_block_header(
        &self,
        network: BchNetwork,
        height: u64,
    ) -> BchResult<BlockHeaderInfo> {
        let val = self
            .transport
            .call("blockchain.block.header", vec![json!(height)])
            .await?;
        let hex_str = val.as_str().ok_or_else(|| BchError::Electrum {
            method: "blockchain.block.header".into(),
            code: None,
            message: "expected hex string header".into(),
        })?;
        decode_block_header_for_network(network, height, hex_str)
    }

    /// Fetch a batch of consecutive 80-byte raw block headers via Electrum 1.4/1.5
    /// `blockchain.block.headers(start_height, count)`.
    pub async fn get_block_headers(
        &self,
        start_height: u64,
        count: u64,
    ) -> BchResult<FulcrumHeadersChunk> {
        if count == 0 {
            return Ok(FulcrumHeadersChunk {
                count: 0,
                max: 2_016,
                headers: Vec::new(),
            });
        }
        let val = self
            .transport
            .call(
                "blockchain.block.headers",
                vec![json!(start_height), json!(count)],
            )
            .await?;
        let obj = val.as_object().ok_or_else(|| BchError::Electrum {
            method: "blockchain.block.headers".into(),
            code: None,
            message: "expected JSON object response".into(),
        })?;
        let returned_count = obj
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| BchError::Electrum {
                method: "blockchain.block.headers".into(),
                code: None,
                message: "missing count in blockchain.block.headers".into(),
            })?;
        let max = obj
            .get("max")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(2_016)
            .clamp(1, 2_016);
        let hex_str = obj
            .get("hex")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| BchError::Electrum {
                method: "blockchain.block.headers".into(),
                code: None,
                message: "missing hex in blockchain.block.headers".into(),
            })?
            .trim();
        let expected_hex_len = (returned_count as usize).checked_mul(160).ok_or_else(|| {
            BchError::InvalidTx("blockchain.block.headers count overflow".into())
        })?;
        if hex_str.len() != expected_hex_len {
            return Err(BchError::InvalidTx(format!(
                "blockchain.block.headers hex length {} != expected {} for count {returned_count}",
                hex_str.len(),
                expected_hex_len
            )));
        }
        let raw = hex::decode(hex_str)
            .map_err(|e| BchError::InvalidTx(format!("invalid block headers hex: {e}")))?;
        let (chunks, _) = raw.as_chunks::<80>();
        let mut headers = Vec::with_capacity(returned_count as usize);
        for &arr in chunks {
            headers.push(arr);
        }
        Ok(FulcrumHeadersChunk {
            count: returned_count,
            max,
            headers,
        })
    }

    /// Fetch a historical block header together with its Electrum 1.4 Merkle proof up to
    /// `cp_height` via `blockchain.block.header(height, cp_height)`.
    pub async fn get_block_header_with_checkpoint(
        &self,
        height: u64,
        cp_height: u64,
    ) -> BchResult<CheckpointHeaderProof> {
        if cp_height == 0 || height > cp_height {
            return Err(BchError::InvalidArgument(format!(
                "invalid checkpoint proof request: height {height} must satisfy height <= cp_height ({cp_height}) and cp_height > 0"
            )));
        }
        let val = self
            .transport
            .call(
                "blockchain.block.header",
                vec![json!(height), json!(cp_height)],
            )
            .await?;
        let obj = val.as_object().ok_or_else(|| BchError::Electrum {
            method: "blockchain.block.header".into(),
            code: None,
            message: "expected JSON object for checkpoint header proof".into(),
        })?;
        let header_hex = obj
            .get("header")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| BchError::Electrum {
                method: "blockchain.block.header".into(),
                code: None,
                message: "missing header hex in checkpoint proof".into(),
            })?
            .trim();
        let raw_vec = hex::decode(header_hex)
            .map_err(|e| BchError::InvalidTx(format!("invalid checkpoint header hex: {e}")))?;
        let raw_header: [u8; 80] = raw_vec.try_into().map_err(|v: Vec<u8>| {
            BchError::InvalidTx(format!(
                "invalid checkpoint header length {} (expected 80 bytes)",
                v.len()
            ))
        })?;
        let root = obj
            .get("root")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| BchError::InvalidTx("invalid or missing checkpoint root hex".into()))?;
        let branch_arr = obj
            .get("branch")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| BchError::InvalidTx("missing branch array in checkpoint proof".into()))?;
        let mut branch = Vec::with_capacity(branch_arr.len());
        for item in branch_arr {
            let h = item
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| {
                    BchError::InvalidTx("invalid 64-hex hash in checkpoint branch".into())
                })?;
            branch.push(h);
        }
        Ok(CheckpointHeaderProof {
            height,
            cp_height,
            raw_header,
            root,
            branch,
        })
    }

    /// Batched `blockchain.block.header(height)` in chunks of 50, preserving per-item results
    /// and enforcing network PoW rules via [`decode_block_header_for_network`].
    pub async fn batch_get_block_headers(
        &self,
        network: BchNetwork,
        heights: &[u64],
    ) -> BchResult<Vec<BchResult<BlockHeaderInfo>>> {
        let mut all = Vec::with_capacity(heights.len());
        for chunk in heights.chunks(BATCH_CHUNK_SIZE) {
            let reqs: Vec<BchRpcRequest> = chunk
                .iter()
                .map(|&h| BchRpcRequest::new("blockchain.block.header", vec![json!(h)]))
                .collect();
            let responses = self.transport.batch(reqs).await?;
            if responses.len() != chunk.len() {
                return Err(BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "batch response count mismatch".into(),
                });
            }
            for (&h, resp) in chunk.iter().zip(responses) {
                let parsed = resp.and_then(|val| {
                    let hex_str = val.as_str().ok_or_else(|| BchError::Electrum {
                        method: "blockchain.block.header".into(),
                        code: None,
                        message: "expected hex string header".into(),
                    })?;
                    decode_block_header_for_network(network, h, hex_str)
                });
                all.push(parsed);
            }
        }
        Ok(all)
    }

    /// Batched `blockchain.scripthash.listunspent` across any number of scripthashes.
    /// Fails atomically if any batch item returns an error (never returns partial empty lists!).
    pub async fn batch_list_unspent(
        &self,
        scripthashes: &[String],
    ) -> BchResult<Vec<Vec<FulcrumUtxoRow>>> {
        let supports_token_filter = self.transport.server_protocol_version() >= (1, 5);
        let mut all = Vec::with_capacity(scripthashes.len());
        for chunk in scripthashes.chunks(BATCH_CHUNK_SIZE) {
            let reqs: Vec<BchRpcRequest> = chunk
                .iter()
                .map(|sh| {
                    let params = if supports_token_filter {
                        vec![json!(sh), json!("include_tokens")]
                    } else {
                        vec![json!(sh)]
                    };
                    BchRpcRequest::new("blockchain.scripthash.listunspent", params)
                })
                .collect();
            let responses = self.transport.batch(reqs).await?;
            if responses.len() != chunk.len() {
                return Err(BchError::Electrum {
                    method: "blockchain.scripthash.listunspent".into(),
                    code: None,
                    message: "batch response count mismatch".into(),
                });
            }
            for resp in responses {
                let val = resp?;
                let arr = val.as_array().ok_or_else(|| BchError::Electrum {
                    method: "blockchain.scripthash.listunspent".into(),
                    code: None,
                    message: "expected array of UTXOs".into(),
                })?;
                let mut rows = Vec::with_capacity(arr.len());
                for item in arr {
                    let txid = item
                        .get("tx_hash")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| BchError::InvalidTx("missing tx_hash in listunspent".into()))?
                        .trim()
                        .to_ascii_lowercase();
                    let vout = item
                        .get("tx_pos")
                        .and_then(|v| v.as_u64())
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| BchError::InvalidTx("missing tx_pos in listunspent".into()))?;
                    let value_sats = item
                        .get("value")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| BchError::InvalidTx("missing value in listunspent".into()))?;
                    let height = item
                        .get("height")
                        .and_then(|v| v.as_i64())
                        .map(|h| if h > 0 { h as u64 } else { 0 })
                        .unwrap_or(0);
                    let has_token_data = item
                        .get("token_data")
                        .is_some_and(|v| !v.is_null());
                    rows.push(FulcrumUtxoRow {
                        txid,
                        vout,
                        value_sats,
                        height,
                        has_token_data,
                    });
                }
                all.push(rows);
            }
        }
        Ok(all)
    }

    /// Batched `blockchain.scripthash.get_history` across any number of scripthashes.
    pub async fn batch_get_history(
        &self,
        scripthashes: &[String],
    ) -> BchResult<Vec<Vec<FulcrumHistoryRow>>> {
        let mut all = Vec::with_capacity(scripthashes.len());
        for chunk in scripthashes.chunks(BATCH_CHUNK_SIZE) {
            let reqs: Vec<BchRpcRequest> = chunk
                .iter()
                .map(|sh| BchRpcRequest::new("blockchain.scripthash.get_history", vec![json!(sh)]))
                .collect();
            let responses = self.transport.batch(reqs).await?;
            if responses.len() != chunk.len() {
                return Err(BchError::Electrum {
                    method: "blockchain.scripthash.get_history".into(),
                    code: None,
                    message: "batch response count mismatch".into(),
                });
            }
            for resp in responses {
                let val = resp?;
                let arr = val.as_array().ok_or_else(|| BchError::Electrum {
                    method: "blockchain.scripthash.get_history".into(),
                    code: None,
                    message: "expected array of history entries".into(),
                })?;
                let mut rows = Vec::with_capacity(arr.len());
                for item in arr {
                    let txid = item
                        .get("tx_hash")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| BchError::InvalidTx("missing tx_hash in get_history".into()))?
                        .trim()
                        .to_ascii_lowercase();
                    let height = item.get("height").and_then(|v| v.as_i64()).unwrap_or(0);
                    let fee_sats = item.get("fee").and_then(|v| v.as_u64());
                    rows.push(FulcrumHistoryRow {
                        txid,
                        height,
                        fee_sats,
                    });
                }
                all.push(rows);
            }
        }
        Ok(all)
    }

    /// Fetch raw transaction hex (`verbose = false`), verify `reverse(SHA256d(raw)) == txid`,
    /// and parse exact `u64` satoshis + CashTokens `0xef` flags.
    pub async fn get_raw_transaction(&self, txid: &str) -> BchResult<ParsedRawTx> {
        let norm_txid = txid.trim().to_ascii_lowercase();
        let val = self
            .transport
            .call("blockchain.transaction.get", vec![json!(norm_txid), json!(false)])
            .await?;
        let raw_hex = val.as_str().ok_or_else(|| BchError::Electrum {
            method: "blockchain.transaction.get".into(),
            code: None,
            message: "expected raw hex string".into(),
        })?;
        parse_raw_tx_hex(raw_hex, Some(&norm_txid))
    }

    /// Batched `blockchain.transaction.get(txid, false)` in chunks of 25, preserving per-item
    /// `BchResult` so a single missing/pruned tx does not discard the rest of the chunk, while
    /// still verifying `reverse(SHA256d(raw)) == txid` on every returned transaction.
    pub async fn batch_get_raw_transactions(
        &self,
        txids: &[String],
    ) -> BchResult<Vec<BchResult<ParsedRawTx>>> {
        let mut all = Vec::with_capacity(txids.len());
        for chunk in txids.chunks(RAW_TX_BATCH_CHUNK_SIZE) {
            let norm_chunk: Vec<String> = chunk
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .collect();
            let reqs: Vec<BchRpcRequest> = norm_chunk
                .iter()
                .map(|txid| {
                    BchRpcRequest::new(
                        "blockchain.transaction.get",
                        vec![json!(txid), json!(false)],
                    )
                })
                .collect();
            let responses = self.transport.batch(reqs).await?;
            if responses.len() != norm_chunk.len() {
                return Err(BchError::Electrum {
                    method: "blockchain.transaction.get".into(),
                    code: None,
                    message: "batch response count mismatch".into(),
                });
            }
            for (norm_txid, resp) in norm_chunk.into_iter().zip(responses) {
                let parsed = resp.and_then(|val| {
                    let raw_hex = val.as_str().ok_or_else(|| BchError::Electrum {
                        method: "blockchain.transaction.get".into(),
                        code: None,
                        message: "expected raw hex string".into(),
                    })?;
                    parse_raw_tx_hex(raw_hex, Some(&norm_txid))
                });
                all.push(parsed);
            }
        }
        Ok(all)
    }

    /// Query exact confirmation height via Electrum Cash `1.4.5+` `blockchain.transaction.get_height`.
    ///
    /// Returns:
    /// - `Ok(Some(h))` (`h > 0`) when confirmed at block height `h`
    /// - `Ok(Some(0))` when present in mempool (`0` or `-1`)
    /// - `Ok(None)` when the server returns JSON `null` (transaction unknown / evicted)
    /// - `Err(BchError::Electrum { code: Some(-32601), .. })` when unsupported by server
    pub async fn get_transaction_height(&self, txid: &str) -> BchResult<Option<u64>> {
        let norm = txid.trim().to_ascii_lowercase();
        let val = self
            .transport
            .call("blockchain.transaction.get_height", vec![json!(norm)])
            .await?;
        if val.is_null() {
            return Ok(None);
        }
        let h = val.as_i64().ok_or_else(|| BchError::Electrum {
            method: "blockchain.transaction.get_height".into(),
            code: None,
            message: format!("expected integer or null height, got {val}"),
        })?;
        if h > 0 {
            Ok(Some(h as u64))
        } else {
            Ok(Some(0))
        }
    }

    /// Fetch verbose transaction confirmation metadata (`blockchain.transaction.get(txid, true)`)
    /// as a Tier-2 fallback when `get_history` fails and `get_height` is unsupported (`-32601`).
    pub async fn get_transaction_verbose(&self, txid: &str) -> BchResult<VerboseTxStatus> {
        let norm = txid.trim().to_ascii_lowercase();
        let val = self
            .transport
            .call(
                "blockchain.transaction.get",
                vec![json!(norm), json!(true)],
            )
            .await?;
        let obj = val.as_object().ok_or_else(|| BchError::Electrum {
            method: "blockchain.transaction.get".into(),
            code: None,
            message: "expected verbose transaction JSON object".into(),
        })?;
        let confirmations = obj.get("confirmations").and_then(serde_json::Value::as_u64);
        let blockhash = obj
            .get("blockhash")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        Ok(VerboseTxStatus {
            confirmations,
            blockhash,
        })
    }

    /// Broadcast a signed raw BCH transaction hex, cleanly separating definite pre-mempool
    /// rejection (`BroadcastRejected`) from ambiguous transport/timeout outcomes (`BroadcastAmbiguous`).
    pub async fn broadcast_transaction(&self, raw_tx_hex: &str) -> BchResult<String> {
        let expected_txid = hex::decode(raw_tx_hex.trim())
            .ok()
            .map(|raw| compute_txid_hex(&raw));
        match self
            .transport
            .call("blockchain.transaction.broadcast", vec![json!(raw_tx_hex)])
            .await
        {
            Ok(val) => {
                let txid = val
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| {
                        BchError::BroadcastAmbiguous(format!(
                            "unexpected non-txid broadcast response: {val}"
                        ))
                    })?;
                if let Some(ref expected) = expected_txid
                    && !txid.eq_ignore_ascii_case(expected)
                {
                    return Err(BchError::BroadcastAmbiguous(format!(
                        "Fulcrum server returned mismatched txid {txid} != signed {expected}"
                    )));
                }
                Ok(expected_txid.unwrap_or(txid))
            }
            Err(BchError::Electrum { code, message, .. }) => {
                if is_already_broadcast_message(&message)
                    && let Ok(raw) = hex::decode(raw_tx_hex.trim())
                {
                    return Ok(compute_txid_hex(&raw));
                }
                Err(BchError::BroadcastRejected { code, message })
            }
            Err(BchError::BroadcastRejected { code, message }) => {
                if is_already_broadcast_message(&message)
                    && let Ok(raw) = hex::decode(raw_tx_hex.trim())
                {
                    return Ok(compute_txid_hex(&raw));
                }
                Err(BchError::BroadcastRejected { code, message })
            }
            Err(other) => Err(BchError::BroadcastAmbiguous(other.to_string())),
        }
    }

    /// Query 0-conf Double-Spend Proof (`blockchain.transaction.dsproof.get`).
    pub async fn get_dsproof(&self, txid: &str) -> BchResult<Option<BchDsProof>> {
        let norm = txid.trim().to_ascii_lowercase();
        let resp = self
            .transport
            .call("blockchain.transaction.dsproof.get", vec![json!(norm)])
            .await;
        parse_dsproof_response(&norm, resp)
    }

    /// Batched `blockchain.transaction.dsproof.get(txid)` in chunks of 50, preserving per-item
    /// results and treating unsupported `-32601` / `"not found"` gracefully as `Ok(None)`.
    pub async fn batch_get_dsproofs(
        &self,
        txids: &[String],
    ) -> BchResult<Vec<BchResult<Option<BchDsProof>>>> {
        let mut all = Vec::with_capacity(txids.len());
        for chunk in txids.chunks(BATCH_CHUNK_SIZE) {
            let norm_chunk: Vec<String> = chunk
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .collect();
            let reqs: Vec<BchRpcRequest> = norm_chunk
                .iter()
                .map(|txid| {
                    BchRpcRequest::new("blockchain.transaction.dsproof.get", vec![json!(txid)])
                })
                .collect();
            let responses = self.transport.batch(reqs).await?;
            if responses.len() != norm_chunk.len() {
                return Err(BchError::Electrum {
                    method: "blockchain.transaction.dsproof.get".into(),
                    code: None,
                    message: "batch response count mismatch".into(),
                });
            }
            for (norm_txid, resp) in norm_chunk.into_iter().zip(responses) {
                all.push(parse_dsproof_response(&norm_txid, resp));
            }
        }
        Ok(all)
    }

    /// Fetch SPV Merkle branch (`blockchain.transaction.get_merkle`).
    pub async fn get_merkle_proof(&self, txid: &str, height: u64) -> BchResult<BchMerkleProof> {
        let norm = txid.trim().to_ascii_lowercase();
        let val = self
            .transport
            .call(
                "blockchain.transaction.get_merkle",
                vec![json!(norm), json!(height)],
            )
            .await?;
        let block_height = val
            .get("block_height")
            .and_then(|v| v.as_u64())
            .unwrap_or(height);
        let pos = val
            .get("pos")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| BchError::InvalidTx("missing pos in get_merkle".into()))?;
        let merkle = val
            .get("merkle")
            .and_then(|v| v.as_array())
            .ok_or_else(|| BchError::InvalidTx("missing merkle array in get_merkle".into()))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .ok_or_else(|| BchError::InvalidTx("non-string merkle branch element".into()))
            })
            .collect::<BchResult<Vec<String>>>()?;
        Ok(BchMerkleProof {
            block_height,
            pos,
            merkle,
        })
    }

    /// Fetch recommended relay fee in satoshis per byte (`1..=50`, defaulting to `1`).
    pub async fn get_relay_fee_sat_per_byte(&self) -> BchResult<u64> {
        let val = match self.transport.call("blockchain.relayfee", vec![]).await {
            Ok(v) => v,
            Err(_) => return Ok(DEFAULT_MIN_FEE_PER_BYTE),
        };
        let bch_per_kb = val.as_f64().unwrap_or(0.00001);
        if !bch_per_kb.is_finite() || bch_per_kb <= 0.0 {
            return Ok(DEFAULT_MIN_FEE_PER_BYTE);
        }
        // 1 BCH/kB = 100,000 sat/byte -> 0.00001 BCH/kB = 1 sat/byte
        let sat_per_byte = (bch_per_kb * 100_000.0).ceil() as u64;
        Ok(sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE))
    }
}

fn parse_dsproof_response(
    norm_txid: &str,
    resp: BchResult<serde_json::Value>,
) -> BchResult<Option<BchDsProof>> {
    let val = match resp {
        Ok(v) => v,
        Err(BchError::Electrum { code: Some(-32601), .. }) => return Ok(None),
        Err(BchError::Electrum { message, .. })
            if message.to_ascii_lowercase().contains("unknown method")
                || message.to_ascii_lowercase().contains("not found") =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if val.is_null() {
        return Ok(None);
    }
    let dspid = val
        .get("dspid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let proof_txid = val
        .get("txid")
        .and_then(|v| v.as_str())
        .unwrap_or(norm_txid)
        .to_ascii_lowercase();
    let outpoint_txid = val
        .get("outpoint")
        .and_then(|o| o.get("txid"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let outpoint_vout = val
        .get("outpoint")
        .and_then(|o| o.get("vout"))
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let descendants = val
        .get("descendants")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_ascii_lowercase()))
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(BchDsProof {
        dspid,
        txid: proof_txid,
        outpoint_txid,
        outpoint_vout,
        descendants,
    }))
}

/// Expand Bitcoin compact `nBits` into a 32-byte big-endian target, returning `None`
/// if the encoding is invalid, zero, negative, or overflows 256 bits.
fn compact_bits_to_target_be(bits: u32) -> Option<[u8; 32]> {
    let exponent = (bits >> 24) as usize;
    let mantissa = bits & 0x007f_ffff;
    if mantissa == 0 || (bits & 0x0080_0000) != 0 {
        return None;
    }
    let mut target = [0u8; 32];
    if exponent <= 3 {
        let shifted = mantissa >> (8 * (3 - exponent));
        if shifted == 0 {
            return None;
        }
        target[29] = ((shifted >> 16) & 0xff) as u8;
        target[30] = ((shifted >> 8) & 0xff) as u8;
        target[31] = (shifted & 0xff) as u8;
    } else {
        if exponent > 32 {
            return None;
        }
        let start = 32 - exponent;
        if start + 3 > 32 {
            return None;
        }
        target[start] = ((mantissa >> 16) & 0xff) as u8;
        target[start + 1] = ((mantissa >> 8) & 0xff) as u8;
        target[start + 2] = (mantissa & 0xff) as u8;
    }
    Some(target)
}

/// Decode an 80-byte Bitcoin Cash block header hex into hash, Merkle root (LE), and Unix
/// timestamp, verifying that the SHA256d block hash satisfies its declared `nBits`
/// Proof-of-Work target AND, on [`BchNetwork::Mainnet`], that the decoded 256-bit target meets
/// the mainnet minimum-difficulty ceiling ([`MAX_MAINNET_TARGET_BITS`]).
pub fn decode_block_header_for_network(
    network: BchNetwork,
    height: u64,
    header_hex: &str,
) -> BchResult<BlockHeaderInfo> {
    let raw = hex::decode(header_hex.trim())
        .map_err(|e| BchError::InvalidTx(format!("invalid block header hex: {e}")))?;
    if raw.len() != 80 {
        return Err(BchError::InvalidTx(format!(
            "invalid block header length {} (expected 80 bytes)",
            raw.len()
        )));
    }
    let mut hash_be = *sha256d::Hash::hash(&raw).as_byte_array();
    hash_be.reverse();
    let bits = u32::from_le_bytes(raw[72..76].try_into().expect("4 bytes"));
    let target_be = compact_bits_to_target_be(bits).ok_or_else(|| {
        BchError::InvalidTx(format!("invalid block header nBits 0x{bits:08x}"))
    })?;
    if network == BchNetwork::Mainnet {
        let max_target_be = compact_bits_to_target_be(MAX_MAINNET_TARGET_BITS)
            .expect("valid MAX_MAINNET_TARGET_BITS");
        if target_be.as_slice() > max_target_be.as_slice() {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} violates mainnet PoW difficulty floor (nBits 0x{bits:08x} exceeds max target 0x{MAX_MAINNET_TARGET_BITS:08x})"
            )));
        }
    }
    if hash_be.as_slice() > target_be.as_slice() {
        return Err(BchError::InvalidTx(format!(
            "block header at height {height} fails Proof-of-Work target (nBits 0x{bits:08x})"
        )));
    }
    let merkle_root_le_hex = hex::encode(&raw[36..68]);
    let timestamp = u64::from(u32::from_le_bytes(
        raw[68..72].try_into().expect("4 bytes"),
    ));
    Ok(BlockHeaderInfo {
        height,
        block_hash: hex::encode(hash_be),
        merkle_root_le_hex,
        timestamp,
    })
}

/// Decode an 80-byte Bitcoin Cash mainnet block header hex (enforcing [`MAX_MAINNET_TARGET_BITS`]).
pub fn decode_block_header(height: u64, header_hex: &str) -> BchResult<BlockHeaderInfo> {
    decode_block_header_for_network(BchNetwork::Mainnet, height, header_hex)
}

/// Verify an Electrum SPV Merkle inclusion proof against the block header's internal-order
/// (`merkle_root_le_hex`) Merkle root using Bitcoin's SHA256d Merkle construction.
/// Enforces post-loop `index == 0` and rejects CVE-2012-2459 duplicate-left-sibling inner nodes.
pub fn verify_spv_merkle_inclusion(
    txid_display_hex: &str,
    proof: &BchMerkleProof,
    expected_merkle_root_le_hex: &str,
) -> BchResult<bool> {
    let mut current = decode_display_hash_to_le(txid_display_hex)?;
    let expected = hex::decode(expected_merkle_root_le_hex.trim())
        .map_err(|e| BchError::InvalidTx(format!("invalid merkle root hex: {e}")))?;
    if expected.len() != 32 {
        return Err(BchError::InvalidTx("merkle root must be 32 bytes".into()));
    }

    let mut index = proof.pos;
    for sibling_hex in &proof.merkle {
        let sibling = decode_display_hash_to_le(sibling_hex)?;
        let mut concat = [0u8; 64];
        if (index & 1) == 0 {
            concat[..32].copy_from_slice(&current);
            concat[32..].copy_from_slice(&sibling);
        } else {
            // In Bitcoin's Merkle construction a trailing odd node is duplicated only on the
            // RIGHT (when index is even); an identical LEFT sibling is an invalid duplicate-node
            // collision (CVE-2012-2459).
            if sibling == current {
                return Ok(false);
            }
            concat[..32].copy_from_slice(&sibling);
            concat[32..].copy_from_slice(&current);
        }
        current = *sha256d::Hash::hash(&concat).as_byte_array();
        index >>= 1;
    }

    if index != 0 {
        return Ok(false);
    }

    Ok(current.as_slice() == expected.as_slice())
}

pub(crate) fn decode_display_hash_to_le(display_hex: &str) -> BchResult<[u8; 32]> {
    let mut bytes = hex::decode(display_hex.trim())
        .map_err(|e| BchError::InvalidTx(format!("invalid 32-byte hash hex: {e}")))?;
    if bytes.len() != 32 {
        return Err(BchError::InvalidTx("hash must be 32 bytes".into()));
    }
    bytes.reverse();
    Ok(bytes.try_into().expect("32 bytes"))
}

pub(crate) fn is_already_broadcast_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("txn-already-known")
        || lower.contains("txn-already-in-mempool")
        || lower.contains("transaction already in block chain")
        || lower.contains("already in mempool")
        || lower.contains("already in block chain")
}

pub(crate) fn is_electrum_method_not_found(err: &BchError) -> bool {
    match err {
        BchError::Electrum {
            code: Some(-32601), ..
        } => true,
        BchError::Electrum { message, .. } => {
            let lower = message.to_ascii_lowercase();
            lower.contains("unknown method") || lower.contains("method not found")
        }
        _ => false,
    }
}

pub(crate) fn parse_protocol_version_triplet(s: &str) -> (u32, u32, u32) {
    let mut parts = s.trim().split('.');
    let major = parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(1);
    let minor = parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(4);
    let patch = parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
    (major, minor, patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_header_decoding_and_spv_merkle_verification() {
        // Construct a synthetic 2-tx block: tx0 at pos 0, tx1 at pos 1
        let tx0_le = [0x11u8; 32];
        let tx1_le = [0x22u8; 32];
        let mut pair = [0u8; 64];
        pair[..32].copy_from_slice(&tx0_le);
        pair[32..].copy_from_slice(&tx1_le);
        let root_le = *sha256d::Hash::hash(&pair).as_byte_array();

        let mut header = [0u8; 80];
        header[36..68].copy_from_slice(&root_le);
        header[68..72].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        // Maximum easy compact target (`0x207fffff`) so the synthetic header satisfies Chipnet PoW.
        header[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let info =
            decode_block_header_for_network(BchNetwork::Chipnet, 800_000, &hex::encode(header))
                .unwrap();
        assert_eq!(info.timestamp, 1_700_000_000);
        assert_eq!(info.merkle_root_le_hex, hex::encode(root_le));

        let mut tx0_display = tx0_le;
        tx0_display.reverse();
        let mut tx1_display = tx1_le;
        tx1_display.reverse();

        // High-bit overflow in `pos` (leaving index != 0 after branch loop) must fail
        let overflow_pos_proof = BchMerkleProof {
            block_height: 800_000,
            pos: 2,
            merkle: vec![hex::encode(tx1_display)],
        };
        assert!(!verify_spv_merkle_inclusion(
            &hex::encode(tx0_display),
            &overflow_pos_proof,
            &info.merkle_root_le_hex
        )
        .unwrap());

        // CVE-2012-2459 duplicate left sibling must fail
        let mut dup_pair = [0u8; 64];
        dup_pair[..32].copy_from_slice(&tx0_le);
        dup_pair[32..].copy_from_slice(&tx0_le);
        let dup_root_le = *sha256d::Hash::hash(&dup_pair).as_byte_array();
        let dup_left_proof = BchMerkleProof {
            block_height: 800_000,
            pos: 1,
            merkle: vec![hex::encode(tx0_display)],
        };
        assert!(!verify_spv_merkle_inclusion(
            &hex::encode(tx0_display),
            &dup_left_proof,
            &hex::encode(dup_root_le)
        )
        .unwrap());

        let proof_tx0 = BchMerkleProof {
            block_height: 800_000,
            pos: 0,
            merkle: vec![hex::encode(tx1_display)],
        };
        assert!(verify_spv_merkle_inclusion(
            &hex::encode(tx0_display),
            &proof_tx0,
            &info.merkle_root_le_hex
        )
        .unwrap());

        // Wrong position must fail
        let bad_proof = BchMerkleProof {
            block_height: 800_000,
            pos: 1,
            merkle: vec![hex::encode(tx1_display)],
        };
        assert!(!verify_spv_merkle_inclusion(
            &hex::encode(tx0_display),
            &bad_proof,
            &info.merkle_root_le_hex
        )
        .unwrap());
    }

    #[test]
    fn mainnet_pow_floor_rejects_regtest_and_accepts_checkpoint_block_792772() {
        // Synthetic regtest-difficulty header (`nBits = 0x207fffff`) mined to satisfy its own
        // easy target must be accepted on Chipnet and REJECTED on Mainnet.
        let mut regtest_header = [0u8; 80];
        regtest_header[68..72].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        regtest_header[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let regtest_hex = (0u32..1024)
            .find_map(|nonce| {
                regtest_header[76..80].copy_from_slice(&nonce.to_le_bytes());
                let hex_str = hex::encode(regtest_header);
                decode_block_header_for_network(BchNetwork::Chipnet, 800_000, &hex_str)
                    .ok()
                    .map(|_| hex_str)
            })
            .expect("regtest-difficulty header should satisfy Chipnet PoW within a few nonces");

        assert!(
            decode_block_header_for_network(BchNetwork::Chipnet, 800_000, &regtest_hex).is_ok(),
            "regtest-difficulty header should pass on Chipnet"
        );
        let mainnet_err =
            decode_block_header_for_network(BchNetwork::Mainnet, 800_000, &regtest_hex)
                .expect_err("regtest-difficulty header must be rejected on Mainnet");
        assert!(
            matches!(mainnet_err, BchError::InvalidTx(ref msg) if msg.contains("mainnet PoW difficulty floor")),
            "expected mainnet PoW floor error, got: {mainnet_err:?}"
        );

        // Genuine BCH mainnet CashTokens activation block 792,772 (`nBits = 0x1805842c`,
        // timestamp 1_684_157_063) must pass the mainnet PoW floor and hash to `BCH_CHECKPOINT_HASH`.
        const BLOCK_792772_HEADER_HEX: &str =
            "00e0f122c658c4b3ec581022fc9ebef8120ea4dbce35d180903234010000000000000000e5da79ced7891d29e9e213eb83d68b91e161056b2252f11af1dcf2fa0ce14793873262642c84051842540178";
        let cp_info = decode_block_header_for_network(
            BchNetwork::Mainnet,
            BCH_CHECKPOINT_HEIGHT,
            BLOCK_792772_HEADER_HEX,
        )
        .expect("genuine mainnet block 792,772 header must pass mainnet PoW floor");
        assert_eq!(cp_info.block_hash, BCH_CHECKPOINT_HASH);
        assert_eq!(cp_info.timestamp, 1_684_157_063);
    }

    #[tokio::test]
    async fn batched_raw_tx_header_and_dsproof_helpers_chunk_and_preserve_per_item_errors() {
        use std::collections::HashMap;
        use std::sync::Mutex;

        struct BatchCountingTransport {
            batch_sizes: Mutex<Vec<(String, usize)>>,
            call_count: Mutex<usize>,
            raw_txs: HashMap<String, String>,
            headers: HashMap<u64, String>,
            dsproofs: HashMap<String, serde_json::Value>,
        }

        #[async_trait::async_trait(?Send)]
        impl BchFulcrumTransport for BatchCountingTransport {
            async fn call(
                &self,
                method: &str,
                params: Vec<serde_json::Value>,
            ) -> BchResult<serde_json::Value> {
                *self.call_count.lock().unwrap() += 1;
                match method {
                    "blockchain.transaction.get" => {
                        let txid = params[0].as_str().unwrap_or("");
                        self.raw_txs
                            .get(txid)
                            .cloned()
                            .map(serde_json::Value::String)
                            .ok_or_else(|| BchError::Electrum {
                                method: method.into(),
                                code: Some(-5),
                                message: "tx not found".into(),
                            })
                    }
                    "blockchain.block.header" => {
                        let h = params[0].as_u64().unwrap_or(0);
                        self.headers
                            .get(&h)
                            .cloned()
                            .map(serde_json::Value::String)
                            .ok_or_else(|| BchError::Electrum {
                                method: method.into(),
                                code: Some(-1),
                                message: "header not found".into(),
                            })
                    }
                    "blockchain.transaction.dsproof.get" => {
                        let txid = params[0].as_str().unwrap_or("");
                        Ok(self
                            .dsproofs
                            .get(txid)
                            .cloned()
                            .unwrap_or(serde_json::Value::Null))
                    }
                    _ => Ok(serde_json::Value::Null),
                }
            }

            async fn batch(
                &self,
                requests: Vec<BchRpcRequest>,
            ) -> BchResult<Vec<BchResult<serde_json::Value>>> {
                let first_method = requests
                    .first()
                    .map(|r| r.method.clone())
                    .unwrap_or_default();
                self.batch_sizes
                    .lock()
                    .unwrap()
                    .push((first_method, requests.len()));
                let mut out = Vec::with_capacity(requests.len());
                for req in requests {
                    let res = match req.method.as_str() {
                        "blockchain.transaction.get" => {
                            let txid = req.params[0].as_str().unwrap_or("");
                            self.raw_txs
                                .get(txid)
                                .cloned()
                                .map(serde_json::Value::String)
                                .ok_or_else(|| BchError::Electrum {
                                    method: req.method,
                                    code: Some(-5),
                                    message: "tx not found".into(),
                                })
                        }
                        "blockchain.block.header" => {
                            let h = req.params[0].as_u64().unwrap_or(0);
                            self.headers
                                .get(&h)
                                .cloned()
                                .map(serde_json::Value::String)
                                .ok_or_else(|| BchError::Electrum {
                                    method: req.method,
                                    code: Some(-1),
                                    message: "header not found".into(),
                                })
                        }
                        "blockchain.transaction.dsproof.get" => {
                            let txid = req.params[0].as_str().unwrap_or("");
                            Ok(self
                                .dsproofs
                                .get(txid)
                                .cloned()
                                .unwrap_or(serde_json::Value::Null))
                        }
                        _ => Ok(serde_json::Value::Null),
                    };
                    out.push(res);
                }
                Ok(out)
            }

            fn server_url(&self) -> &str {
                "wss://mock.batch:50004"
            }
        }

        // Build one valid raw tx and one valid Chipnet header.
        let mut raw = Vec::new();
        raw.extend_from_slice(&2i32.to_le_bytes());
        raw.push(1);
        raw.extend_from_slice(&[0x11u8; 32]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.push(0);
        raw.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        raw.push(1);
        raw.extend_from_slice(&5_000u64.to_le_bytes());
        raw.push(25);
        raw.extend_from_slice(&[0x76, 0xa9, 0x14]);
        raw.extend_from_slice(&[0x22u8; 20]);
        raw.extend_from_slice(&[0x88, 0xac]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        let valid_txid = compute_txid_hex(&raw);
        let valid_raw_hex = hex::encode(&raw);

        let mut hdr = [0u8; 80];
        hdr[68..72].copy_from_slice(&1_700_000_555u32.to_le_bytes());
        hdr[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let valid_hdr_hex = (0u32..1024)
            .find_map(|nonce| {
                hdr[76..80].copy_from_slice(&nonce.to_le_bytes());
                let h = hex::encode(hdr);
                decode_block_header_for_network(BchNetwork::Chipnet, 800_000, &h)
                    .ok()
                    .map(|_| h)
            })
            .unwrap();

        let mut raw_txs = HashMap::new();
        raw_txs.insert(valid_txid.clone(), valid_raw_hex.clone());
        // Mismatched txid entry to verify per-item hash verification!
        let bad_hash_txid = "ee".repeat(32);
        raw_txs.insert(bad_hash_txid.clone(), valid_raw_hex);

        let mut headers = HashMap::new();
        headers.insert(800_000, valid_hdr_hex);

        let mut dsproofs = HashMap::new();
        dsproofs.insert(
            valid_txid.clone(),
            json!({ "dspid": "aa".repeat(32), "txid": valid_txid }),
        );

        let transport = BatchCountingTransport {
            batch_sizes: Mutex::new(Vec::new()),
            call_count: Mutex::new(0),
            raw_txs,
            headers,
            dsproofs,
        };
        let client = FulcrumClient::new(&transport);

        // 30 txids -> chunked into [25, 5], zero single `call()` invocations.
        let mut txid_list: Vec<String> = (0..28).map(|i| format!("{i:064x}")).collect();
        txid_list.push(valid_txid.clone());
        txid_list.push(bad_hash_txid.clone());
        let tx_results = client.batch_get_raw_transactions(&txid_list).await.unwrap();
        assert_eq!(tx_results.len(), 30);
        assert!(tx_results[0].is_err(), "missing tx should be per-item Err");
        assert!(tx_results[28].is_ok(), "valid tx should succeed");
        assert!(
            matches!(tx_results[29], Err(BchError::InvalidTx(ref m)) if m.contains("hash mismatch")),
            "mismatched raw tx hash must fail per-item"
        );

        // 55 heights -> chunked into [50, 5].
        let heights: Vec<u64> = (800_000..800_055).collect();
        let hdr_results = client
            .batch_get_block_headers(BchNetwork::Chipnet, &heights)
            .await
            .unwrap();
        assert_eq!(hdr_results.len(), 55);
        assert_eq!(hdr_results[0].as_ref().unwrap().timestamp, 1_700_000_555);
        assert!(hdr_results[1].is_err());

        // 55 dsproof queries -> chunked into [50, 5].
        let mut dsp_ids: Vec<String> = (0..54).map(|i| format!("{i:064x}")).collect();
        dsp_ids.push(valid_txid.clone());
        let dsp_results = client.batch_get_dsproofs(&dsp_ids).await.unwrap();
        assert_eq!(dsp_results.len(), 55);
        assert!(dsp_results[0].as_ref().unwrap().is_none());
        assert_eq!(
            dsp_results[54].as_ref().unwrap().as_ref().unwrap().txid,
            valid_txid
        );

        assert_eq!(*transport.call_count.lock().unwrap(), 0);
        let sizes = transport.batch_sizes.lock().unwrap().clone();
        assert_eq!(
            sizes,
            vec![
                ("blockchain.transaction.get".to_string(), 25),
                ("blockchain.transaction.get".to_string(), 5),
                ("blockchain.block.header".to_string(), 50),
                ("blockchain.block.header".to_string(), 5),
                ("blockchain.transaction.dsproof.get".to_string(), 50),
                ("blockchain.transaction.dsproof.get".to_string(), 5),
            ]
        );
    }

    #[test]
    fn handshake_protocol_semver_gates_dsproof_and_scripthash_unsubscribe_at_1_4_2() {
        let mk = |proto: &str| {
            let (maj, min, patch) = parse_protocol_version_triplet(proto);
            FulcrumHandshake {
                server_software: "Fulcrum".into(),
                protocol_version: (maj, min),
                protocol_patch: patch,
                tip_height: 880_000,
                tip_hash: None,
                checkpoint_verified: true,
            }
        };

        assert!(!mk("1.4").supports_dsproof_subscriptions());
        assert!(!mk("1.4").supports_scripthash_unsubscribe());
        assert!(!mk("1.4.1").supports_dsproof_subscriptions());
        assert!(mk("1.4.2").supports_dsproof_subscriptions());
        assert!(mk("1.4.2").supports_scripthash_unsubscribe());
        assert!(mk("1.4.5").supports_dsproof_subscriptions());
        assert!(mk("1.5").supports_dsproof_subscriptions());
        assert!(mk("1.5.2").supports_dsproof_subscriptions());
        assert_eq!(mk("1.5.2").protocol_semver(), (1, 5, 2));
    }
}
