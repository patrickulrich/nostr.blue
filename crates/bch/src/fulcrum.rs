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

/// Expected display-order SHA256d block hash at mainnet height `792,772`.
pub const BCH_CHECKPOINT_HASH: &str =
    "000000000000000002b678c471841c3e404ec7ae9ca9c32026fe27eb6e3a1ed1";

/// Curated public Bitcoin Cash mainnet Fulcrum WSS server pool (port 50004).
pub const CURATED_FULCRUM_MAINNET_SERVERS: &[&str] = &[
    "wss://bch.imaginary.cash:50004",
    "wss://blackie.c3-soft.com:50004",
    "wss://bch.cyberbits.eu:50004",
    "wss://cashnode.bch.ninja:50004",
    "wss://fulcrum.greyh.at:50004",
    "wss://bch.loping.net:50004",
];

const BATCH_CHUNK_SIZE: usize = 50;

/// Verified Fulcrum connection handshake metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FulcrumHandshake {
    pub server_software: String,
    pub protocol_version: (u32, u32),
    pub tip_height: u64,
    pub tip_hash: Option<String>,
    pub checkpoint_verified: bool,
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

/// Double-Spend Proof returned by `blockchain.transaction.dsproof.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchDsProof {
    pub dspid: String,
    pub txid: String,
    pub outpoint_txid: Option<String>,
    pub outpoint_vout: Option<u32>,
    #[serde(default)]
    pub descendants: Vec<String>,
}

/// SPV Merkle inclusion proof returned by `blockchain.transaction.get_merkle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchMerkleProof {
    pub block_height: u64,
    pub pos: u64,
    /// Display-order 64-char hex sibling hashes from leaf to root.
    pub merkle: Vec<String>,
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
        let protocol_version = parse_protocol_version(proto_str);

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
            let info = decode_block_header(BCH_CHECKPOINT_HEIGHT, &hdr_hex)?;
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
        let tip_hash = tip_val
            .get("hex")
            .and_then(|v| v.as_str())
            .and_then(|h| decode_block_header(tip_height, h).ok())
            .map(|info| info.block_hash);

        Ok(FulcrumHandshake {
            server_software,
            protocol_version,
            tip_height,
            tip_hash,
            checkpoint_verified,
        })
    }

    /// Fetch and decode an 80-byte block header at `height` (timestamp + SPV Merkle root).
    pub async fn get_block_header(&self, height: u64) -> BchResult<BlockHeaderInfo> {
        let val = self
            .transport
            .call("blockchain.block.header", vec![json!(height)])
            .await?;
        let hex_str = val.as_str().ok_or_else(|| BchError::Electrum {
            method: "blockchain.block.header".into(),
            code: None,
            message: "expected hex string header".into(),
        })?;
        decode_block_header(height, hex_str)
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
        let val = match self
            .transport
            .call("blockchain.transaction.dsproof.get", vec![json!(norm)])
            .await
        {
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
            .unwrap_or(&norm)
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

/// Decode an 80-byte Bitcoin Cash block header hex into hash, Merkle root (LE), and Unix timestamp,
/// verifying that the SHA256d block hash satisfies its declared `nBits` Proof-of-Work target.
pub fn decode_block_header(height: u64, header_hex: &str) -> BchResult<BlockHeaderInfo> {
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

fn decode_display_hash_to_le(display_hex: &str) -> BchResult<[u8; 32]> {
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

pub(crate) fn parse_protocol_version(s: &str) -> (u32, u32) {
    let mut parts = s.trim().split('.');
    let major = parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(1);
    let minor = parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(4);
    (major, minor)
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
        // Maximum easy compact target (`0x207fffff`) so the synthetic header satisfies PoW.
        header[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let info = decode_block_header(800_000, &hex::encode(header)).unwrap();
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
}
