//! Forward compact Bitcoin Cash SPV header chain (`BchHeaderChain`) with exact
//! `aserti3-2d` consensus difficulty validation, MTP-11 + future-time bounds, cumulative
//! `U256` PoW chainwork fork-choice, bounded reorg resolution, and O(log N) historical
//! `cp_height` Merkle header proof verification.
//!
//! Persists raw 80-byte headers in unencrypted 2,016-header binary chunks (`161,280` bytes
//! each, matching Fulcrum's `blockchain.block.headers` batch limit 1:1) via [`BchHeaderStorage`],
//! keeping RAM footprint `< 1 MiB` (128-header ring buffer + 4-chunk LRU cache) and keeping
//! public headers strictly decoupled from the encrypted `NBB1` wallet blob.

use std::collections::VecDeque;
use std::sync::Arc;

use bitcoin::hashes::{sha256d, Hash};
use nostrblue_protocol::bch_types::BchHeaderSyncStatus;
use serde::{Deserialize, Serialize};

use crate::asert::{next_bits_required, AsertParams};
use crate::error::{BchError, BchResult};
use crate::fulcrum::{
    decode_display_hash_to_le, max_plausible_chain_tip, BlockHeaderInfo, CheckpointHeaderProof,
    FulcrumClient, BCH_CHECKPOINT_HASH, BCH_CHECKPOINT_HEIGHT, BCH_CHECKPOINT_RAW_HEADER_HEX,
    MAX_MAINNET_TARGET_BITS,
};
use crate::hd::BchNetwork;
use crate::traits::{BchClock, BchFulcrumTransport, BchHeaderStorage};
use crate::u256::U256;

/// Number of raw 80-byte headers stored per binary chunk (matches Fulcrum's `max = 2016`).
pub const HEADER_CHUNK_LEN: u64 = 2_016;

/// Serialized Bitcoin Cash block header size in bytes.
pub const HEADER_BYTES: usize = 80;

/// Full binary chunk byte size (`2,016 * 80 = 161,280` bytes = `157.5 KiB`).
pub const HEADER_CHUNK_BYTES: usize = (HEADER_CHUNK_LEN as usize) * HEADER_BYTES;

/// Maximum automatic chain reorganization depth (BCH has 10-block rolling finality).
pub const MAX_REORG_DEPTH: u64 = 100;

/// Maximum permitted future timestamp drift above wall-clock time (`2` hours per consensus).
pub const MAX_FUTURE_BLOCK_TIME_SECS: u64 = 7_200;

const RECENT_RING_CAPACITY: usize = 128;
const CHUNK_CACHE_CAPACITY: usize = 4;
const HEADER_META_MAGIC: &str = "NBH1";
const HEADER_META_VERSION: u32 = 1;
const REORG_PROBE_WINDOW: u64 = 16;

/// Verified SPV sync anchor checkpoint (`height >= 792_772` on mainnet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchSyncCheckpoint {
    /// Confirmed block height of the checkpoint anchor.
    pub height: u64,
    /// Display-order 64-char lowercase hex SHA256d block hash at `height`.
    pub block_hash: String,
    /// Exact 80-byte raw block header hex at `height`.
    pub raw_header_hex: String,
    /// Optional verified display-order 64-hex Electrum 1.4 header-chain Merkle root of `0..=height`
    /// (corroborated across `>= 3` independent curated servers or explicitly supplied).
    #[serde(default)]
    pub header_merkle_root: Option<String>,
    /// Exact block header Unix timestamps for `[height - 10 ..= height]` (11 values)
    /// so strict Median-Time-Past (`MTP-11`) validates from the very first block `height + 1`.
    pub recent_11_timestamps: [u32; 11],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HeaderChainMeta {
    magic: String,
    version: u32,
    network: BchNetwork,
    checkpoint: BchSyncCheckpoint,
    tip_height: u64,
    /// Display-order 64-hex verified tip block hash.
    tip_hash: String,
    /// Big-endian 64-hex cumulative `U256` PoW chainwork above `checkpoint.height`.
    tip_chainwork_be_hex: String,
    /// Exact verified block timestamps for `[tip_height - 10 ..= tip_height]`.
    tail_11_timestamps: [u32; 11],
}

/// Outcome of applying a live `blockchain.headers.subscribe` header push to [`BchHeaderChain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderPushOutcome {
    /// Header passed all 6 consensus checks and extended the local tip in O(1).
    Appended { new_tip_height: u64 },
    /// Header matched the already-verified local tip hash.
    AlreadyKnown,
    /// Chain is not anchored yet or skipped >= 1 intermediate blocks; run `sync_headers_step`.
    NeedsCatchUp { pushed_height: u64, local_tip: u64 },
    /// Incoming header diverged from local tip hash or arrived at `<= tip`; run reorg check.
    NeedsReorgCheck { pushed_height: u64, local_tip: u64 },
}

/// Cross-platform forward compact Bitcoin Cash SPV header-chain verifier & chunked store.
pub struct BchHeaderChain<H: BchHeaderStorage> {
    network: BchNetwork,
    asert_params: AsertParams,
    storage: Arc<H>,
    meta: Option<HeaderChainMeta>,
    recent_headers: VecDeque<(u64, [u8; HEADER_BYTES])>,
    chunk_cache: VecDeque<(u64, Vec<u8>)>,
    target_height: u64,
    enforce_mainnet_pow_floor: bool,
}

impl<H: BchHeaderStorage> BchHeaderChain<H> {
    /// Open (or prepare) a header chain backed by unencrypted binary `storage`.
    ///
    /// If valid `NBH1` persisted metadata exists for `network`, hydrates the tail ring buffer
    /// immediately without network access. Otherwise starts unanchored until [`Self::sync_headers_step`]
    /// bootstraps the verified checkpoint.
    pub async fn open(network: BchNetwork, storage: Arc<H>) -> BchResult<Self> {
        let mut chain = Self {
            network,
            asert_params: AsertParams::for_network(network),
            storage,
            meta: None,
            recent_headers: VecDeque::with_capacity(RECENT_RING_CAPACITY),
            chunk_cache: VecDeque::with_capacity(CHUNK_CACHE_CAPACITY),
            target_height: 0,
            enforce_mainnet_pow_floor: network == BchNetwork::Mainnet,
        };
        chain.try_load_persisted_meta().await?;
        Ok(chain)
    }

    /// Initialize a header chain anchored at an explicit verified [`BchSyncCheckpoint`]
    /// (useful for deterministic unit tests, Chipnet, or pre-verified release checkpoints).
    pub async fn open_with_checkpoint(
        network: BchNetwork,
        asert_params: AsertParams,
        checkpoint: BchSyncCheckpoint,
        storage: Arc<H>,
        enforce_mainnet_pow_floor: bool,
    ) -> BchResult<Self> {
        let mut chain = Self {
            network,
            asert_params,
            storage,
            meta: None,
            recent_headers: VecDeque::with_capacity(RECENT_RING_CAPACITY),
            chunk_cache: VecDeque::with_capacity(CHUNK_CACHE_CAPACITY),
            target_height: checkpoint.height,
            enforce_mainnet_pow_floor,
        };
        chain.initialize_at_checkpoint(checkpoint).await?;
        Ok(chain)
    }

    pub fn network(&self) -> BchNetwork {
        self.network
    }

    pub fn is_initialized(&self) -> bool {
        self.meta.is_some()
    }

    pub fn checkpoint(&self) -> Option<&BchSyncCheckpoint> {
        self.meta.as_ref().map(|m| &m.checkpoint)
    }

    pub fn checkpoint_height(&self) -> u64 {
        self.meta.as_ref().map_or(0, |m| m.checkpoint.height)
    }

    pub fn tip_height(&self) -> u64 {
        self.meta.as_ref().map_or(0, |m| m.tip_height)
    }

    pub fn tip_hash(&self) -> Option<&str> {
        self.meta.as_ref().map(|m| m.tip_hash.as_str())
    }

    pub fn tip_chainwork(&self) -> U256 {
        self.meta
            .as_ref()
            .and_then(|m| decode_u256_be_hex(&m.tip_chainwork_be_hex).ok())
            .unwrap_or(U256::ZERO)
    }

    pub fn status(&self) -> BchHeaderSyncStatus {
        let cp = self.checkpoint_height();
        let tip = self.tip_height();
        let target = self.target_height.max(tip);
        let synced = self.meta.is_some() && target > 0 && tip >= target;
        BchHeaderSyncStatus {
            checkpoint_height: cp,
            verified_height: tip,
            target_height: target,
            synced,
            reorg_fork_height: None,
        }
    }

    /// Wipe all persisted header chunks and metadata for this network so the next sync
    /// re-anchors cleanly from scratch.
    pub async fn reset(&mut self) -> BchResult<()> {
        let prefix = self.storage_prefix();
        self.storage.clear_prefix(prefix).await?;
        self.meta = None;
        self.recent_headers.clear();
        self.chunk_cache.clear();
        self.target_height = 0;
        Ok(())
    }

    /// Run one bounded forward header-chain sync step (`<= max_batches` Fulcrum batches of
    /// up to 2,016 headers each). Pass `max_batches = Some(8)` from background Web Worker loops
    /// so every call completes well inside the 90s RPC timeout.
    pub async fn sync_headers_step<T: BchFulcrumTransport, C: BchClock>(
        &mut self,
        client: &FulcrumClient<'_, T>,
        clock: &C,
        max_batches: Option<u32>,
    ) -> BchResult<BchHeaderSyncStatus> {
        let handshake = client.ensure_handshake_with_fresh_tip(self.network).await?;
        let max_plausible = max_plausible_chain_tip(clock.now_secs(), self.network);
        let server_tip = handshake.tip_height.min(max_plausible);
        self.target_height = self.target_height.max(server_tip);

        if self.meta.is_none() {
            self.bootstrap_mainnet_checkpoint(client, server_tip).await?;
        }

        let batch_limit = max_batches.unwrap_or(u32::MAX);
        let mut batches_done = 0u32;
        let mut reorg_fork_height: Option<u64> = None;

        while batches_done < batch_limit {
            let local_tip = self.tip_height();

            // Check if server tip matches height with a conflicting hash (same-height reorg)
            // or is shorter than our verified local tip.
            if server_tip <= local_tip {
                if server_tip == local_tip
                    && let Some(ref srv_hash) = handshake.tip_hash
                    && self
                        .tip_hash()
                        .is_some_and(|local_h| !local_h.eq_ignore_ascii_case(srv_hash))
                    && let Some(fork_h) = self.reconcile_reorg(client, clock, server_tip).await?
                {
                    reorg_fork_height = Some(fork_h);
                }
                break;
            }

            let want = (server_tip - local_tip).min(HEADER_CHUNK_LEN);
            let chunk = client.get_block_headers(local_tip + 1, want).await?;
            if chunk.headers.is_empty() {
                break;
            }

            // Detect fork on first header's `prev_block_hash`.
            let local_tip_le = self.tip_hash_le()?;
            if chunk.headers[0][4..36] != local_tip_le {
                if let Some(fork_h) = self.reconcile_reorg(client, clock, server_tip).await? {
                    reorg_fork_height = Some(fork_h);
                    batches_done = batches_done.saturating_add(1);
                    continue;
                }
                break;
            }

            self.validate_and_append_batch(local_tip + 1, &chunk.headers, clock)
                .await?;
            batches_done = batches_done.saturating_add(1);

            if (chunk.headers.len() as u64) < want && (chunk.headers.len() as u64) < chunk.max {
                break;
            }
        }

        let mut st = self.status();
        st.target_height = server_tip.max(st.verified_height);
        st.synced = self.meta.is_some() && st.verified_height >= server_tip;
        st.reorg_fork_height = reorg_fork_height;
        Ok(st)
    }

    /// Attempt O(1) verification and append of a single live `blockchain.headers.subscribe`
    /// pushed header without issuing any extra Fulcrum RPCs.
    pub async fn try_append_pushed_header<C: BchClock>(
        &mut self,
        height: u64,
        header_hex: &str,
        clock: &C,
    ) -> BchResult<HeaderPushOutcome> {
        let raw_vec = hex::decode(header_hex.trim())
            .map_err(|e| BchError::InvalidTx(format!("invalid pushed header hex: {e}")))?;
        let raw: [u8; HEADER_BYTES] = raw_vec.try_into().map_err(|v: Vec<u8>| {
            BchError::InvalidTx(format!(
                "pushed header length {} != {HEADER_BYTES}",
                v.len()
            ))
        })?;

        let Some(ref meta) = self.meta else {
            self.target_height = self.target_height.max(height);
            return Ok(HeaderPushOutcome::NeedsCatchUp {
                pushed_height: height,
                local_tip: 0,
            });
        };

        let local_tip = meta.tip_height;
        self.target_height = self.target_height.max(height);

        if height <= local_tip {
            if height == local_tip {
                let pushed_hash = header_hash_display(&raw);
                if pushed_hash.eq_ignore_ascii_case(&meta.tip_hash) {
                    return Ok(HeaderPushOutcome::AlreadyKnown);
                }
            }
            return Ok(HeaderPushOutcome::NeedsReorgCheck {
                pushed_height: height,
                local_tip,
            });
        }

        if height > local_tip.saturating_add(1) {
            return Ok(HeaderPushOutcome::NeedsCatchUp {
                pushed_height: height,
                local_tip,
            });
        }

        // Exact `height == local_tip + 1`: check `prev_block_hash` first (mismatch => reorg).
        let local_tip_le = self.tip_hash_le()?;
        if raw[4..36] != local_tip_le {
            return Ok(HeaderPushOutcome::NeedsReorgCheck {
                pushed_height: height,
                local_tip,
            });
        }

        // Validate all 6 consensus rules and persist in O(1).
        self.validate_and_append_batch(height, &[raw], clock).await?;
        Ok(HeaderPushOutcome::Appended {
            new_tip_height: height,
        })
    }

    /// Retrieve a verified [`BlockHeaderInfo`] from the local header chain (`cp_height..=tip_height`).
    pub async fn get_verified_header(&mut self, height: u64) -> BchResult<BlockHeaderInfo> {
        let raw = self.get_raw_header(height).await?;
        Ok(raw_header_to_info(height, &raw))
    }

    /// Resolve a cryptographically verified block header at `height`:
    /// - If `cp_height <= height <= tip_height`: instant O(1) local lookup.
    /// - If `height > tip_height` and within `max_catchup_batches`: forward ASERT catch-up then lookup.
    /// - If `height < cp_height` and checkpoint carries a verified `header_merkle_root`:
    ///   1-RPC O(log N) Electrum 1.4 `blockchain.block.header(height, cp_height)` Merkle proof!
    pub async fn resolve_verified_header<T: BchFulcrumTransport, C: BchClock>(
        &mut self,
        client: &FulcrumClient<'_, T>,
        height: u64,
        clock: &C,
        max_catchup_batches: Option<u32>,
    ) -> BchResult<BlockHeaderInfo> {
        if self.meta.is_none() {
            let handshake = client.ensure_handshake(self.network).await?;
            let max_plausible = max_plausible_chain_tip(clock.now_secs(), self.network);
            self.bootstrap_mainnet_checkpoint(client, handshake.tip_height.min(max_plausible))
                .await?;
        }

        let cp_height = self.checkpoint_height();
        if height < cp_height {
            let cp_root = self
                .checkpoint()
                .and_then(|cp| cp.header_merkle_root.clone())
                .ok_or_else(|| {
                    BchError::InvalidTx(format!(
                        "historical block {height} predates checkpoint {cp_height} without a verified header Merkle root"
                    ))
                })?;
            let proof = client
                .get_block_header_with_checkpoint(height, cp_height)
                .await?;
            return verify_header_checkpoint_proof(
                &proof,
                &cp_root,
                self.network,
                self.enforce_mainnet_pow_floor,
            );
        }

        if height > self.tip_height() {
            let gap = height - self.tip_height();
            let needed_batches = gap.div_ceil(HEADER_CHUNK_LEN);
            if let Some(limit) = max_catchup_batches
                && needed_batches > u64::from(limit)
            {
                return Err(BchError::Transport(format!(
                    "header chain catching up ({} behind height {height})",
                    gap
                )));
            }
            self.sync_headers_step(client, clock, max_catchup_batches)
                .await?;
        }

        if height > self.tip_height() {
            return Err(BchError::Transport(format!(
                "verified header chain tip {} has not yet reached height {height}",
                self.tip_height()
            )));
        }

        self.get_verified_header(height).await
    }

    // ─── Internal bootstrap, validation, chunk persistence & reorg resolution ───

    fn storage_prefix(&self) -> &'static str {
        match self.network {
            BchNetwork::Mainnet => "mainnet_",
            BchNetwork::Chipnet => "chipnet_",
        }
    }

    fn meta_key(&self) -> String {
        format!("{}meta", self.storage_prefix())
    }

    fn chunk_key(&self, chunk_idx: u64) -> String {
        format!("{}chunk_{chunk_idx:05}", self.storage_prefix())
    }

    fn tip_hash_le(&self) -> BchResult<[u8; 32]> {
        let meta = self
            .meta
            .as_ref()
            .ok_or_else(|| BchError::Storage("header chain not anchored".into()))?
            .clone();
        decode_display_hash_to_le(&meta.tip_hash)
    }

    async fn try_load_persisted_meta(&mut self) -> BchResult<()> {
        let Some(bytes) = self.storage.load_bytes(&self.meta_key()).await? else {
            return Ok(());
        };
        let Ok(meta) = serde_json::from_slice::<HeaderChainMeta>(&bytes) else {
            return Ok(());
        };
        if meta.magic != HEADER_META_MAGIC
            || meta.version != HEADER_META_VERSION
            || meta.network != self.network
            || meta.tip_height < meta.checkpoint.height
        {
            return Ok(());
        }
        if self.network == BchNetwork::Mainnet && meta.checkpoint.height < BCH_CHECKPOINT_HEIGHT {
            return Ok(());
        }
        if decode_u256_be_hex(&meta.tip_chainwork_be_hex).is_err()
            || decode_display_hash_to_le(&meta.tip_hash).is_err()
        {
            return Ok(());
        }

        self.target_height = meta.tip_height;
        self.meta = Some(meta);

        // Verify the tip header is readable from chunk storage and hydrate recent ring buffer.
        let tip = self.tip_height();
        let cp_h = self.checkpoint_height();
        let start = tip.saturating_sub((RECENT_RING_CAPACITY as u64).saturating_sub(1)).max(cp_h);
        let mut ring = VecDeque::with_capacity(RECENT_RING_CAPACITY);
        for h in start..=tip {
            match self.load_raw_header_from_chunks(h).await {
                Ok(raw) => ring.push_back((h, raw)),
                Err(_) => {
                    // Persisted chunk storage is inconsistent with metadata -> force clean re-anchor.
                    self.meta = None;
                    self.recent_headers.clear();
                    self.chunk_cache.clear();
                    return Ok(());
                }
            }
        }
        let mut consistent = ring.back().is_some_and(|(_, last_raw)| {
            self.tip_hash()
                .is_some_and(|exp| header_hash_display(last_raw).eq_ignore_ascii_case(exp))
        });
        if consistent {
            for pair in ring.iter().zip(ring.iter().skip(1)) {
                if pair.1.1[4..36] != header_hash_le(&pair.0.1) {
                    consistent = false;
                    break;
                }
            }
        }
        if consistent && start > cp_h {
            consistent = self
                .load_raw_header_from_chunks(cp_h)
                .await
                .ok()
                .zip(self.checkpoint().map(|cp| cp.block_hash.clone()))
                .is_some_and(|(raw, exp)| header_hash_display(&raw).eq_ignore_ascii_case(&exp));
        }
        if !consistent {
            self.meta = None;
            self.recent_headers.clear();
            self.chunk_cache.clear();
            return Ok(());
        }
        self.recent_headers = ring;
        Ok(())
    }

    async fn initialize_at_checkpoint(&mut self, checkpoint: BchSyncCheckpoint) -> BchResult<()> {
        let raw_vec = hex::decode(checkpoint.raw_header_hex.trim())
            .map_err(|e| BchError::InvalidArgument(format!("invalid checkpoint header hex: {e}")))?;
        let raw: [u8; HEADER_BYTES] = raw_vec.try_into().map_err(|_| {
            BchError::InvalidArgument("checkpoint raw header must be 80 bytes".into())
        })?;
        let actual_hash = header_hash_display(&raw);
        if !actual_hash.eq_ignore_ascii_case(&checkpoint.block_hash) {
            return Err(BchError::CheckpointMismatch(format!(
                "checkpoint raw header hash {actual_hash} != declared {}",
                checkpoint.block_hash
            )));
        }
        let hdr_ts = header_timestamp(&raw);
        if checkpoint.recent_11_timestamps[10] != hdr_ts {
            return Err(BchError::InvalidArgument(format!(
                "checkpoint recent_11_timestamps[10] ({}) != header timestamp ({hdr_ts})",
                checkpoint.recent_11_timestamps[10]
            )));
        }

        // Clear any stale chunks from a prior checkpoint before writing chunk 0.
        self.storage.clear_prefix(self.storage_prefix()).await?;
        self.chunk_cache.clear();
        self.recent_headers.clear();

        let chunk0_bytes = raw.to_vec();
        self.storage
            .save_bytes(&self.chunk_key(0), &chunk0_bytes)
            .await?;

        let meta = HeaderChainMeta {
            magic: HEADER_META_MAGIC.to_string(),
            version: HEADER_META_VERSION,
            network: self.network,
            tip_height: checkpoint.height,
            tip_hash: actual_hash,
            tip_chainwork_be_hex: hex::encode(U256::ZERO.to_be_bytes()),
            tail_11_timestamps: checkpoint.recent_11_timestamps,
            checkpoint,
        };
        if let Err(err) = self.save_meta(&meta).await {
            let _ = self.storage.delete_bytes(&self.chunk_key(0)).await;
            return Err(err);
        }
        self.put_chunk_cache(0, chunk0_bytes);
        self.recent_headers.push_back((meta.tip_height, raw));
        self.target_height = self.target_height.max(meta.tip_height);
        self.meta = Some(meta);
        Ok(())
    }

    /// Bootstrap a verified mainnet checkpoint:
    /// 1. When connected to the curated pool (`cross_check_checkpoint` corroborates across
    ///    `>= 2` distinct secondary servers = `>= 3` total independent servers), anchor at a
    ///    recent 2,016-aligned checkpoint `cp_height` proven to commit to hardcoded block
    ///    `792,772` AND verified over 11 consecutive ASERT blocks (`~320 KB` forward sync!).
    /// 2. For single custom / Tor servers (zero clearnet leakage!) or fallback, anchor strictly
    ///    at hardcoded block `792,772` (`BCH_CHECKPOINT_RAW_HEADER_HEX`), proving its 10
    ///    preceding MTP timestamps cryptographically via backward `prev_block_hash` linkage!
    async fn bootstrap_mainnet_checkpoint<T: BchFulcrumTransport>(
        &mut self,
        client: &FulcrumClient<'_, T>,
        server_tip: u64,
    ) -> BchResult<()> {
        if self.network != BchNetwork::Mainnet {
            return Err(BchError::InvalidArgument(
                "non-mainnet header chain requires explicit checkpoint via open_with_checkpoint"
                    .into(),
            ));
        }

        let anchor_792772_raw: [u8; HEADER_BYTES] = hex::decode(BCH_CHECKPOINT_RAW_HEADER_HEX)
            .expect("valid compiled checkpoint hex")
            .try_into()
            .expect("80-byte compiled checkpoint header");

        // Attempt fast 3-server cross-checked recent checkpoint if far enough past 792,772.
        if server_tip >= BCH_CHECKPOINT_HEIGHT.saturating_add(HEADER_CHUNK_LEN * 2) {
            let candidate_cp =
                ((server_tip.saturating_sub(HEADER_CHUNK_LEN)) / HEADER_CHUNK_LEN) * HEADER_CHUNK_LEN;
            if candidate_cp > BCH_CHECKPOINT_HEIGHT
                && let Ok(cp) = self
                    .try_bootstrap_recent_corroborated_checkpoint(
                        client,
                        candidate_cp,
                        &anchor_792772_raw,
                    )
                    .await
            {
                return self.initialize_at_checkpoint(cp).await;
            }
        }

        // Trustless fallback (used for custom / Tor single servers and offline fallback):
        // Anchor directly at hardcoded block 792,772 and prove [792,762..=792,772] via backward
        // cryptographic hash-chain linkage pinned by `BCH_CHECKPOINT_RAW_HEADER_HEX`!
        let mtp_chunk = client
            .get_block_headers(BCH_CHECKPOINT_HEIGHT - 10, 11)
            .await?;
        if mtp_chunk.headers.len() != 11 {
            return Err(BchError::CheckpointMismatch(format!(
                "expected 11 anchor MTP headers at {}, got {}",
                BCH_CHECKPOINT_HEIGHT - 10,
                mtp_chunk.headers.len()
            )));
        }
        if mtp_chunk.headers[10] != anchor_792772_raw {
            return Err(BchError::CheckpointMismatch(
                "server header at 792,772 does not match hardcoded BCH CashTokens anchor".into(),
            ));
        }
        let recent_11 = verify_11_header_window(
            BCH_CHECKPOINT_HEIGHT - 10,
            &mtp_chunk.headers,
            &self.asert_params,
            self.network,
            self.enforce_mainnet_pow_floor,
        )?;

        let cp = BchSyncCheckpoint {
            height: BCH_CHECKPOINT_HEIGHT,
            block_hash: BCH_CHECKPOINT_HASH.to_string(),
            raw_header_hex: BCH_CHECKPOINT_RAW_HEADER_HEX.to_string(),
            header_merkle_root: None,
            recent_11_timestamps: recent_11,
        };
        self.initialize_at_checkpoint(cp).await
    }

    async fn try_bootstrap_recent_corroborated_checkpoint<T: BchFulcrumTransport>(
        &self,
        client: &FulcrumClient<'_, T>,
        cp_height: u64,
        anchor_792772_raw: &[u8; HEADER_BYTES],
    ) -> BchResult<BchSyncCheckpoint> {
        let cp_proof = client
            .get_block_header_with_checkpoint(cp_height, cp_height)
            .await?;
        let anchor_proof = client
            .get_block_header_with_checkpoint(BCH_CHECKPOINT_HEIGHT, cp_height)
            .await?;

        if !cp_proof.root.eq_ignore_ascii_case(&anchor_proof.root) {
            return Err(BchError::CheckpointMismatch(
                "checkpoint Merkle root mismatch between cp_height and block 792,772".into(),
            ));
        }
        if anchor_proof.raw_header != *anchor_792772_raw {
            return Err(BchError::CheckpointMismatch(
                "checkpoint proof for block 792,772 does not match hardcoded BCH anchor".into(),
            ));
        }

        // Cryptographically verify BOTH block 792,772 AND cp_height are committed under `cp_proof.root`.
        let _anchor_info = verify_header_checkpoint_proof(
            &anchor_proof,
            &cp_proof.root,
            self.network,
            self.enforce_mainnet_pow_floor,
        )?;
        let cp_info = verify_header_checkpoint_proof(
            &cp_proof,
            &cp_proof.root,
            self.network,
            self.enforce_mainnet_pow_floor,
        )?;

        // Verify the 11-block window `[cp_height - 10 ..= cp_height]` with exact ASERT + PoW + linkage.
        let mtp_chunk = client.get_block_headers(cp_height - 10, 11).await?;
        if mtp_chunk.headers.len() != 11 || mtp_chunk.headers[10] != cp_proof.raw_header {
            return Err(BchError::CheckpointMismatch(format!(
                "invalid 11-header MTP window for candidate checkpoint {cp_height}"
            )));
        }
        let recent_11 = verify_11_header_window(
            cp_height - 10,
            &mtp_chunk.headers,
            &self.asert_params,
            self.network,
            self.enforce_mainnet_pow_floor,
        )?;

        // Require >= 2 distinct secondary curated Fulcrum servers (>= 3 total) to corroborate
        // BOTH `cp_info.block_hash` AND `cp_proof.root` (custom/Tor servers return Ok(false)).
        let corroborated = client
            .transport()
            .cross_check_checkpoint(cp_height, &cp_info.block_hash, &cp_proof.root)
            .await?;
        if !corroborated {
            return Err(BchError::Transport(
                "recent checkpoint not corroborated by >= 2 secondary curated servers".into(),
            ));
        }

        Ok(BchSyncCheckpoint {
            height: cp_height,
            block_hash: cp_info.block_hash,
            raw_header_hex: hex::encode(cp_proof.raw_header),
            header_merkle_root: Some(cp_proof.root),
            recent_11_timestamps: recent_11,
        })
    }

    /// Validate a contiguous sequence of forward headers starting at `start_height == tip + 1`
    /// against all 6 BCH consensus rules, then atomically commit to chunk storage & metadata.
    async fn validate_and_append_batch<C: BchClock>(
        &mut self,
        start_height: u64,
        headers: &[[u8; HEADER_BYTES]],
        clock: &C,
    ) -> BchResult<()> {
        if headers.is_empty() {
            return Ok(());
        }
        let meta = self
            .meta
            .as_ref()
            .ok_or_else(|| BchError::Storage("header chain not anchored".into()))?
            .clone();
        if start_height != meta.tip_height.saturating_add(1) {
            return Err(BchError::InvalidArgument(format!(
                "non-contiguous header batch start {start_height} (tip={})",
                meta.tip_height
            )));
        }

        let mut parent_hash_le = decode_display_hash_to_le(&meta.tip_hash)?;
        let mut prev_11 = meta.tail_11_timestamps;
        let mut chainwork = decode_u256_be_hex(&meta.tip_chainwork_be_hex)?;
        let now_secs = clock.now_secs();

        // Phase 1: Validate every header in memory before mutating any persisted state.
        for (offset, raw) in headers.iter().enumerate() {
            let h = start_height.saturating_add(offset as u64);
            let parent_time = u64::from(prev_11[10]);
            let (hash_le, work, block_time) = self.validate_next_header(
                h,
                raw,
                &parent_hash_le,
                parent_time,
                prev_11,
                now_secs,
            )?;
            parent_hash_le = hash_le;
            prev_11 = shift_timestamps_11(prev_11, block_time);
            chainwork = chainwork.saturating_add(work);
        }

        // Phase 2: Persist headers into 2,016-header binary chunks (deferring chunk_cache update
        // until `save_meta` succeeds so storage failure never splits chunk_cache from `self.meta`).
        let cp_height = meta.checkpoint.height;
        let staged_chunks = self
            .write_headers_to_chunks(cp_height, start_height, headers, false)
            .await?;

        // Phase 3: Persist updated metadata LAST (crash-safe commit boundary).
        let new_tip_height = start_height + (headers.len() as u64) - 1;
        let mut tip_hash_be = parent_hash_le;
        tip_hash_be.reverse();
        let mut new_meta = meta.clone();
        new_meta.tip_height = new_tip_height;
        new_meta.tip_hash = hex::encode(tip_hash_be);
        new_meta.tip_chainwork_be_hex = hex::encode(chainwork.to_be_bytes());
        new_meta.tail_11_timestamps = prev_11;
        if let Err(err) = self.save_meta(&new_meta).await {
            self.rollback_staged_chunks(&staged_chunks).await;
            return Err(err);
        }
        self.commit_staged_chunks(staged_chunks);
        self.meta = Some(new_meta);

        // Update bounded in-memory tail ring buffer.
        for (offset, raw) in headers.iter().enumerate() {
            let h = start_height + (offset as u64);
            if self.recent_headers.len() >= RECENT_RING_CAPACITY {
                self.recent_headers.pop_front();
            }
            self.recent_headers.push_back((h, *raw));
        }

        Ok(())
    }

    /// Resolve a chain reorganization up to [`MAX_REORG_DEPTH`] (100 blocks, never past
    /// `cp_height`). Requires strictly greater cumulative `U256` PoW chainwork before atomic commit;
    /// equal-work same-height competing tips keep our first-seen local tip non-fatally (`Ok(None)`).
    async fn reconcile_reorg<T: BchFulcrumTransport, C: BchClock>(
        &mut self,
        client: &FulcrumClient<'_, T>,
        clock: &C,
        server_tip: u64,
    ) -> BchResult<Option<u64>> {
        let meta = self
            .meta
            .as_ref()
            .ok_or_else(|| BchError::Storage("header chain not anchored".into()))?
            .clone();
        let cp_height = meta.checkpoint.height;
        let local_tip = meta.tip_height;
        let local_tip_chainwork = decode_u256_be_hex(&meta.tip_chainwork_be_hex)?;
        let min_fork_height = cp_height.max(local_tip.saturating_sub(MAX_REORG_DEPTH));
        if server_tip < min_fork_height {
            return Err(BchError::InvalidTx(format!(
                "server tip {server_tip} is below safe reorg floor {min_fork_height}"
            )));
        }

        // Step 1: Locate highest common ancestor `fork_h` in 16-block windows.
        let mut fork_height: Option<u64> = None;
        let mut probe_end = local_tip.min(server_tip);
        loop {
            let probe_start = probe_end
                .saturating_sub(REORG_PROBE_WINDOW - 1)
                .max(min_fork_height);
            let count = probe_end.saturating_sub(probe_start).saturating_add(1);
            let chunk = client.get_block_headers(probe_start, count).await?;
            for idx in (0..chunk.headers.len()).rev() {
                let h = probe_start + (idx as u64);
                let local_raw = self.get_raw_header(h).await?;
                if header_hash_le(&chunk.headers[idx]) == header_hash_le(&local_raw) {
                    fork_height = Some(h);
                    break;
                }
            }
            if fork_height.is_some() {
                break;
            }
            if probe_start <= min_fork_height {
                if min_fork_height == cp_height {
                    return Err(BchError::CheckpointMismatch(format!(
                        "server diverged at or before verified SPV checkpoint height {cp_height}"
                    )));
                }
                return Err(BchError::InvalidTx(format!(
                    "reorg exceeds safety depth {MAX_REORG_DEPTH} blocks (refusing automatic rollback)"
                )));
            }
            probe_end = probe_start.saturating_sub(1);
        }

        let fork_h = fork_height.expect("checked above");
        if server_tip <= fork_h {
            return Err(BchError::InvalidTx(
                "candidate fork does not extend past common ancestor (insufficient chainwork)"
                    .into(),
            ));
        }

        // Step 2: Compute base cumulative chainwork at `fork_h` by subtracting orphaned local work.
        let mut orphaned_work = U256::ZERO;
        for h in (fork_h + 1)..=local_tip {
            let raw = self.get_raw_header(h).await?;
            let w = U256::work_from_compact_bits(header_bits(&raw)).ok_or_else(|| {
                BchError::Storage(format!("corrupt local header nBits at height {h}"))
            })?;
            orphaned_work = orphaned_work.saturating_add(w);
        }
        let base_chainwork = local_tip_chainwork.saturating_sub(orphaned_work);

        // Step 3: Seed staging MTP-11 window `[fork_h - 10 ..= fork_h]`.
        let mut prev_11 = [0u32; 11];
        for (k, slot) in prev_11.iter_mut().enumerate() {
            let back = (10 - k) as u64;
            if fork_h >= cp_height.saturating_add(back) {
                let raw = self.get_raw_header(fork_h - back).await?;
                *slot = header_timestamp(&raw);
            } else {
                let below = back - (fork_h - cp_height);
                *slot = meta.checkpoint.recent_11_timestamps[10 - (below as usize)];
            }
        }
        let fork_raw = self.get_raw_header(fork_h).await?;
        let mut parent_hash_le = header_hash_le(&fork_raw);

        // Step 4: Download & validate candidate fork `fork_h + 1 ..= server_tip` strictly in RAM.
        let mut staged: Vec<[u8; HEADER_BYTES]> = Vec::new();
        let mut candidate_chainwork = base_chainwork;
        let now_secs = clock.now_secs();
        let mut cursor = fork_h + 1;
        while cursor <= server_tip {
            let want = (server_tip - cursor + 1).min(HEADER_CHUNK_LEN);
            let chunk = client.get_block_headers(cursor, want).await?;
            if chunk.headers.is_empty() {
                break;
            }
            for raw in &chunk.headers {
                let parent_time = u64::from(prev_11[10]);
                let (hash_le, work, block_time) = self.validate_next_header(
                    cursor,
                    raw,
                    &parent_hash_le,
                    parent_time,
                    prev_11,
                    now_secs,
                )?;
                parent_hash_le = hash_le;
                prev_11 = shift_timestamps_11(prev_11, block_time);
                candidate_chainwork = candidate_chainwork.saturating_add(work);
                staged.push(*raw);
                cursor += 1;
            }
            if (chunk.headers.len() as u64) < want && (chunk.headers.len() as u64) < chunk.max {
                break;
            }
        }

        // Step 5: Fork-choice gate — require STRICTLY GREATER cumulative PoW chainwork to reorg;
        // a valid equal-work same-height competing tip keeps the first-seen local tip non-fatally.
        if !staged.is_empty()
            && server_tip == local_tip
            && candidate_chainwork == local_tip_chainwork
        {
            return Ok(None);
        }
        if staged.is_empty() || candidate_chainwork <= local_tip_chainwork {
            return Err(BchError::InvalidTx(
                "rejected candidate fork: cumulative PoW chainwork is not strictly greater than local tip"
                    .into(),
            ));
        }

        // Step 6: Atomic commit of staged fork chunks, updated metadata, and tail cleanup.
        let old_last_chunk = (local_tip - cp_height) / HEADER_CHUNK_LEN;
        let new_tip_height = fork_h + (staged.len() as u64);
        let new_last_chunk = (new_tip_height - cp_height) / HEADER_CHUNK_LEN;

        let staged_chunks = self
            .write_headers_to_chunks(cp_height, fork_h + 1, &staged, true)
            .await?;

        let mut new_tip_be = parent_hash_le;
        new_tip_be.reverse();
        let mut new_meta = meta;
        new_meta.tip_height = new_tip_height;
        new_meta.tip_hash = hex::encode(new_tip_be);
        new_meta.tip_chainwork_be_hex = hex::encode(candidate_chainwork.to_be_bytes());
        new_meta.tail_11_timestamps = prev_11;
        if let Err(err) = self.save_meta(&new_meta).await {
            self.rollback_staged_chunks(&staged_chunks).await;
            return Err(err);
        }
        self.commit_staged_chunks(staged_chunks);
        self.meta = Some(new_meta);

        // Delete any orphaned trailing chunks beyond `new_last_chunk`.
        for orphan_idx in (new_last_chunk + 1)..=old_last_chunk {
            let _ = self.storage.delete_bytes(&self.chunk_key(orphan_idx)).await;
            self.chunk_cache.retain(|(idx, _)| *idx != orphan_idx);
        }

        // Rebuild recent_headers ring from the committed chain.
        let ring_start = new_tip_height
            .saturating_sub((RECENT_RING_CAPACITY as u64).saturating_sub(1))
            .max(cp_height);
        let mut new_ring = VecDeque::with_capacity(RECENT_RING_CAPACITY);
        for h in ring_start..=new_tip_height {
            let raw = self.load_raw_header_from_chunks(h).await?;
            new_ring.push_back((h, raw));
        }
        self.recent_headers = new_ring;

        Ok(Some(fork_h))
    }

    /// Enforce all 6 Bitcoin Cash consensus header rules on one candidate 80-byte header.
    fn validate_next_header(
        &self,
        height: u64,
        raw: &[u8; HEADER_BYTES],
        parent_hash_le: &[u8; 32],
        parent_time: u64,
        prev_11_timestamps: [u32; 11],
        now_secs: u64,
    ) -> BchResult<([u8; 32], U256, u32)> {
        // Rule 2: Exact `prev_block_hash` linkage.
        if &raw[4..36] != parent_hash_le.as_slice() {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} has mismatched prev_block_hash"
            )));
        }

        let block_time = header_timestamp(raw);
        let declared_bits = header_bits(raw);

        // Rule 5: Strict Median-Time-Past (`MTP-11`) lower bound.
        let mtp = median_11(prev_11_timestamps);
        if block_time <= mtp {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} violates MTP-11 (timestamp {block_time} <= mtp {mtp})"
            )));
        }

        // Rule 6: Future timestamp bound (`<= now + 7,200s`, strictly via `BchClock`).
        if u64::from(block_time) > now_secs.saturating_add(MAX_FUTURE_BLOCK_TIME_SECS) {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} timestamp {block_time} exceeds future limit ({})",
                now_secs.saturating_add(MAX_FUTURE_BLOCK_TIME_SECS)
            )));
        }

        // Rule 3: Exact `aserti3-2d` consensus `nBits`.
        let expected_bits = next_bits_required(
            &self.asert_params,
            height - 1,
            parent_time,
            u64::from(block_time),
        )?;
        if declared_bits != expected_bits {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} has invalid ASERT nBits 0x{declared_bits:08x} (expected 0x{expected_bits:08x})"
            )));
        }

        // Rule 4: Proof-of-Work target & mainnet difficulty floor.
        let target = U256::from_compact(expected_bits).ok_or_else(|| {
            BchError::InvalidTx(format!(
                "block header at height {height} has invalid compact nBits 0x{expected_bits:08x}"
            ))
        })?;
        if target > self.asert_params.pow_limit {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} target exceeds powLimit"
            )));
        }
        if self.enforce_mainnet_pow_floor && self.network == BchNetwork::Mainnet {
            let max_mainnet = U256::from_compact(MAX_MAINNET_TARGET_BITS)
                .expect("valid MAX_MAINNET_TARGET_BITS");
            if target > max_mainnet {
                return Err(BchError::InvalidTx(format!(
                    "block header at height {height} violates mainnet PoW floor (nBits 0x{expected_bits:08x})"
                )));
            }
        }

        let hash_le = header_hash_le(raw);
        let mut hash_be = hash_le;
        hash_be.reverse();
        let hash_u256 = U256::from_be_bytes(hash_be);
        if hash_u256 > target {
            return Err(BchError::InvalidTx(format!(
                "block header at height {height} fails Proof-of-Work target (nBits 0x{expected_bits:08x})"
            )));
        }

        let work = U256::work_from_target(target).ok_or_else(|| {
            BchError::InvalidTx(format!("failed computing chainwork at height {height}"))
        })?;

        Ok((hash_le, work, block_time))
    }

    async fn save_meta(&self, meta: &HeaderChainMeta) -> BchResult<()> {
        let bytes = serde_json::to_vec(meta)
            .map_err(|e| BchError::Storage(format!("serialize header meta failed: {e}")))?;
        self.storage.save_bytes(&self.meta_key(), &bytes).await
    }

    async fn get_raw_header(&mut self, height: u64) -> BchResult<[u8; HEADER_BYTES]> {
        let cp_height = self.checkpoint_height();
        let tip = self.tip_height();
        if self.meta.is_none() || height < cp_height || height > tip {
            return Err(BchError::InvalidTx(format!(
                "header height {height} outside verified range {cp_height}..={tip}"
            )));
        }
        if let Some((_, raw)) = self
            .recent_headers
            .iter()
            .rev()
            .find(|(h, _)| *h == height)
        {
            return Ok(*raw);
        }
        self.load_raw_header_from_chunks(height).await
    }

    async fn load_raw_header_from_chunks(&mut self, height: u64) -> BchResult<[u8; HEADER_BYTES]> {
        let cp_height = self.checkpoint_height();
        if height < cp_height {
            return Err(BchError::InvalidArgument(format!(
                "height {height} < checkpoint height {cp_height}"
            )));
        }
        let rel = height - cp_height;
        let chunk_idx = rel / HEADER_CHUNK_LEN;
        let slot = (rel % HEADER_CHUNK_LEN) as usize;
        let start = slot * HEADER_BYTES;
        let end = start + HEADER_BYTES;
        let bytes = self.load_chunk_bytes(chunk_idx).await?;
        let slice = bytes.get(start..end).ok_or_else(|| {
            BchError::Storage(format!(
                "missing header height {height} in chunk {chunk_idx} (len={})",
                bytes.len()
            ))
        })?;
        let mut arr = [0u8; HEADER_BYTES];
        arr.copy_from_slice(slice);
        Ok(arr)
    }

    async fn load_chunk_bytes(&mut self, chunk_idx: u64) -> BchResult<Vec<u8>> {
        if let Some(pos) = self
            .chunk_cache
            .iter()
            .position(|(idx, _)| *idx == chunk_idx)
            && let Some((idx, data)) = self.chunk_cache.remove(pos)
        {
            let cloned = data.clone();
            self.chunk_cache.push_back((idx, data));
            return Ok(cloned);
        }
        let data = self
            .storage
            .load_bytes(&self.chunk_key(chunk_idx))
            .await?
            .unwrap_or_default();
        self.put_chunk_cache(chunk_idx, data.clone());
        Ok(data)
    }

    fn put_chunk_cache(&mut self, chunk_idx: u64, data: Vec<u8>) {
        if let Some(pos) = self
            .chunk_cache
            .iter()
            .position(|(idx, _)| *idx == chunk_idx)
        {
            self.chunk_cache.remove(pos);
        }
        if self.chunk_cache.len() >= CHUNK_CACHE_CAPACITY {
            self.chunk_cache.pop_front();
        }
        self.chunk_cache.push_back((chunk_idx, data));
    }

    async fn write_headers_to_chunks(
        &mut self,
        cp_height: u64,
        start_height: u64,
        headers: &[[u8; HEADER_BYTES]],
        truncate_tail_chunk: bool,
    ) -> BchResult<Vec<StagedChunkWrite>> {
        let mut staged: Vec<StagedChunkWrite> = Vec::new();
        let mut idx = 0usize;
        while idx < headers.len() {
            let h = start_height + (idx as u64);
            let rel = h - cp_height;
            let chunk_idx = rel / HEADER_CHUNK_LEN;
            let slot = (rel % HEADER_CHUNK_LEN) as usize;
            let max_in_chunk = (HEADER_CHUNK_LEN as usize) - slot;
            let take = max_in_chunk.min(headers.len() - idx);
            let is_final_write = idx + take == headers.len();

            // Capture previous persisted chunk bytes without mutating `self.chunk_cache` before
            // `save_meta` succeeds so storage failure leaves cache + disk rollback-consistent.
            let previous_bytes = if let Some((_, cached)) = self
                .chunk_cache
                .iter()
                .find(|(c_idx, _)| *c_idx == chunk_idx)
            {
                Some(cached.clone())
            } else {
                self.storage.load_bytes(&self.chunk_key(chunk_idx)).await?
            };

            let mut chunk_bytes = if slot == 0 {
                Vec::with_capacity(take * HEADER_BYTES)
            } else {
                let mut existing = previous_bytes.clone().unwrap_or_default();
                let prefix_len = slot * HEADER_BYTES;
                if existing.len() < prefix_len {
                    self.rollback_staged_chunks(&staged).await;
                    return Err(BchError::Storage(format!(
                        "corrupt header chunk {chunk_idx}: len {} < expected prefix {prefix_len}",
                        existing.len()
                    )));
                }
                existing.truncate(prefix_len);
                existing
            };

            for raw in &headers[idx..idx + take] {
                chunk_bytes.extend_from_slice(raw);
            }
            if truncate_tail_chunk && is_final_write {
                chunk_bytes.truncate((slot + take) * HEADER_BYTES);
            }

            if let Err(err) = self
                .storage
                .save_bytes(&self.chunk_key(chunk_idx), &chunk_bytes)
                .await
            {
                self.rollback_staged_chunks(&staged).await;
                self.chunk_cache.retain(|(c_idx, _)| *c_idx != chunk_idx);
                return Err(err);
            }
            staged.push(StagedChunkWrite {
                chunk_idx,
                previous_bytes,
                new_bytes: chunk_bytes,
            });
            idx += take;
        }
        Ok(staged)
    }

    async fn rollback_staged_chunks(&mut self, staged: &[StagedChunkWrite]) {
        for entry in staged.iter().rev() {
            match &entry.previous_bytes {
                Some(prev) => {
                    let _ = self
                        .storage
                        .save_bytes(&self.chunk_key(entry.chunk_idx), prev)
                        .await;
                }
                None => {
                    let _ = self
                        .storage
                        .delete_bytes(&self.chunk_key(entry.chunk_idx))
                        .await;
                }
            }
            self.chunk_cache
                .retain(|(c_idx, _)| *c_idx != entry.chunk_idx);
        }
    }

    fn commit_staged_chunks(&mut self, staged: Vec<StagedChunkWrite>) {
        for entry in staged {
            self.put_chunk_cache(entry.chunk_idx, entry.new_bytes);
        }
    }
}

struct StagedChunkWrite {
    chunk_idx: u64,
    previous_bytes: Option<Vec<u8>>,
    new_bytes: Vec<u8>,
}

/// Verify an Electrum 1.4 historical block header Merkle inclusion proof (`h <= cp_height`)
/// against a trusted `expected_root_display_hex` (`0..=cp_height` header Merkle root).
///
/// Enforces:
/// - Exact `proof.root == expected_root_display_hex`
/// - Exact Merkle branch depth `expected_merkle_tree_depth(proof.cp_height)` (`<= 32`)
/// - CVE-2012-2459 duplicate-left-sibling rejection & post-loop `index == 0`
/// - Valid Proof-of-Work (`hash <= target(nBits) <= powLimit` + mainnet floor for `h >= 792_772`)
pub fn verify_header_checkpoint_proof(
    proof: &CheckpointHeaderProof,
    expected_root_display_hex: &str,
    network: BchNetwork,
    enforce_mainnet_pow_floor: bool,
) -> BchResult<BlockHeaderInfo> {
    if proof.height > proof.cp_height {
        return Err(BchError::InvalidTx(format!(
            "checkpoint header proof height {} exceeds cp_height {}",
            proof.height, proof.cp_height
        )));
    }
    if !proof.root.eq_ignore_ascii_case(expected_root_display_hex) {
        return Err(BchError::CheckpointMismatch(format!(
            "checkpoint Merkle root {} != expected {}",
            proof.root, expected_root_display_hex
        )));
    }

    let expected_depth = expected_merkle_tree_depth(proof.cp_height);
    if expected_depth > 32 || proof.branch.len() != expected_depth {
        return Err(BchError::InvalidTx(format!(
            "invalid checkpoint Merkle branch depth {} (expected {expected_depth} for cp_height {})",
            proof.branch.len(),
            proof.cp_height
        )));
    }

    // Validate header PoW target.
    let bits = header_bits(&proof.raw_header);
    let target = U256::from_compact(bits).ok_or_else(|| {
        BchError::InvalidTx(format!(
            "historical block {} has invalid nBits 0x{bits:08x}",
            proof.height
        ))
    })?;
    let pow_limit = AsertParams::for_network(network).pow_limit;
    if target > pow_limit {
        return Err(BchError::InvalidTx(format!(
            "historical block {} target exceeds powLimit",
            proof.height
        )));
    }
    if enforce_mainnet_pow_floor
        && network == BchNetwork::Mainnet
        && proof.height >= BCH_CHECKPOINT_HEIGHT
    {
        let max_mainnet =
            U256::from_compact(MAX_MAINNET_TARGET_BITS).expect("valid MAX_MAINNET_TARGET_BITS");
        if target > max_mainnet {
            return Err(BchError::InvalidTx(format!(
                "historical block {} violates mainnet PoW floor (nBits 0x{bits:08x})",
                proof.height
            )));
        }
    }

    let leaf_le = header_hash_le(&proof.raw_header);
    let mut hash_be = leaf_le;
    hash_be.reverse();
    if U256::from_be_bytes(hash_be) > target {
        return Err(BchError::InvalidTx(format!(
            "historical block {} fails Proof-of-Work target (nBits 0x{bits:08x})",
            proof.height
        )));
    }

    // Binary SHA256d Merkle walk from `leaf_le` at index `proof.height` to `expected_root`.
    let expected_root_le = decode_display_hash_to_le(expected_root_display_hex)?;
    let mut current = leaf_le;
    let mut index = proof.height;
    for sibling_hex in &proof.branch {
        let sibling = decode_display_hash_to_le(sibling_hex)?;
        let mut concat = [0u8; 64];
        if (index & 1) == 0 {
            concat[..32].copy_from_slice(&current);
            concat[32..].copy_from_slice(&sibling);
        } else {
            // CVE-2012-2459: reject duplicate left sibling.
            if sibling == current {
                return Err(BchError::InvalidTx(
                    "checkpoint Merkle proof contains duplicate left sibling (CVE-2012-2459)"
                        .into(),
                ));
            }
            concat[..32].copy_from_slice(&sibling);
            concat[32..].copy_from_slice(&current);
        }
        current = *sha256d::Hash::hash(&concat).as_byte_array();
        index >>= 1;
    }

    if index != 0 || current != expected_root_le {
        return Err(BchError::CheckpointMismatch(format!(
            "header at height {} failed Merkle inclusion proof against checkpoint root",
            proof.height
        )));
    }

    Ok(raw_header_to_info(proof.height, &proof.raw_header))
}

/// Exact Electrum 1.4 header-chain Merkle tree depth (`ceil(log2(cp_height + 1))`).
pub(crate) fn expected_merkle_tree_depth(cp_height: u64) -> usize {
    if cp_height == 0 {
        0
    } else {
        (64 - cp_height.leading_zeros()) as usize
    }
}

/// Verify an 11-block window `[start_height ..= start_height + 10]` for exact hash linkage,
/// PoW targets, and `aserti3-2d` transitions, returning the 11 timestamps.
fn verify_11_header_window(
    start_height: u64,
    headers: &[[u8; HEADER_BYTES]],
    asert_params: &AsertParams,
    network: BchNetwork,
    enforce_mainnet_pow_floor: bool,
) -> BchResult<[u32; 11]> {
    if headers.len() != 11 {
        return Err(BchError::InvalidArgument(
            "MTP-11 anchor window must contain exactly 11 headers".into(),
        ));
    }
    let max_mainnet =
        U256::from_compact(MAX_MAINNET_TARGET_BITS).expect("valid MAX_MAINNET_TARGET_BITS");
    let mut timestamps = [0u32; 11];

    for (i, raw) in headers.iter().enumerate() {
        let h = start_height + (i as u64);
        let bits = header_bits(raw);
        let ts = header_timestamp(raw);
        timestamps[i] = ts;

        let target = U256::from_compact(bits).ok_or_else(|| {
            BchError::CheckpointMismatch(format!("anchor window header {h} has invalid nBits"))
        })?;
        if target > asert_params.pow_limit {
            return Err(BchError::CheckpointMismatch(format!(
                "anchor window header {h} exceeds powLimit"
            )));
        }
        if enforce_mainnet_pow_floor && network == BchNetwork::Mainnet && target > max_mainnet {
            return Err(BchError::CheckpointMismatch(format!(
                "anchor window header {h} violates mainnet PoW floor"
            )));
        }
        let hash_le = header_hash_le(raw);
        let mut hash_be = hash_le;
        hash_be.reverse();
        if U256::from_be_bytes(hash_be) > target {
            return Err(BchError::CheckpointMismatch(format!(
                "anchor window header {h} fails PoW target"
            )));
        }

        if i > 0 {
            let prev_le = header_hash_le(&headers[i - 1]);
            if raw[4..36] != prev_le {
                return Err(BchError::CheckpointMismatch(format!(
                    "anchor window header {h} breaks prev_block_hash linkage"
                )));
            }
            if h > asert_params.anchor_height {
                let expected_bits = next_bits_required(
                    asert_params,
                    h - 1,
                    u64::from(timestamps[i - 1]),
                    u64::from(ts),
                )?;
                if bits != expected_bits {
                    return Err(BchError::CheckpointMismatch(format!(
                        "anchor window header {h} has invalid ASERT nBits 0x{bits:08x} != 0x{expected_bits:08x}"
                    )));
                }
            }
        }
    }

    Ok(timestamps)
}

pub(crate) fn header_hash_le(raw: &[u8; HEADER_BYTES]) -> [u8; 32] {
    *sha256d::Hash::hash(raw).as_byte_array()
}

pub(crate) fn header_hash_display(raw: &[u8; HEADER_BYTES]) -> String {
    let mut hash = header_hash_le(raw);
    hash.reverse();
    hex::encode(hash)
}

pub(crate) fn header_timestamp(raw: &[u8; HEADER_BYTES]) -> u32 {
    u32::from_le_bytes(raw[68..72].try_into().expect("4 bytes"))
}

pub(crate) fn header_bits(raw: &[u8; HEADER_BYTES]) -> u32 {
    u32::from_le_bytes(raw[72..76].try_into().expect("4 bytes"))
}

fn raw_header_to_info(height: u64, raw: &[u8; HEADER_BYTES]) -> BlockHeaderInfo {
    BlockHeaderInfo {
        height,
        block_hash: header_hash_display(raw),
        merkle_root_le_hex: hex::encode(&raw[36..68]),
        timestamp: u64::from(header_timestamp(raw)),
    }
}

fn median_11(mut ts: [u32; 11]) -> u32 {
    ts.sort_unstable();
    ts[5]
}

fn shift_timestamps_11(prev: [u32; 11], next_ts: u32) -> [u32; 11] {
    let mut out = [0u32; 11];
    out[..10].copy_from_slice(&prev[1..11]);
    out[10] = next_ts;
    out
}

fn decode_u256_be_hex(hex_str: &str) -> BchResult<U256> {
    let raw = hex::decode(hex_str.trim())
        .map_err(|e| BchError::Storage(format!("invalid U256 hex: {e}")))?;
    let arr: [u8; 32] = raw
        .try_into()
        .map_err(|_| BchError::Storage("U256 hex must be 32 bytes".into()))?;
    Ok(U256::from_be_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use serde_json::{json, Value};

    #[derive(Default)]
    struct MemHeaderStorage {
        map: Mutex<BTreeMap<String, Vec<u8>>>,
    }

    #[async_trait::async_trait(?Send)]
    impl BchHeaderStorage for MemHeaderStorage {
        async fn load_bytes(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
            Ok(self.map.lock().unwrap().get(key).cloned())
        }

        async fn save_bytes(&self, key: &str, data: &[u8]) -> BchResult<()> {
            self.map
                .lock()
                .unwrap()
                .insert(key.to_string(), data.to_vec());
            Ok(())
        }

        async fn delete_bytes(&self, key: &str) -> BchResult<()> {
            self.map.lock().unwrap().remove(key);
            Ok(())
        }

        async fn clear_prefix(&self, prefix: &str) -> BchResult<()> {
            self.map
                .lock()
                .unwrap()
                .retain(|k, _| !k.starts_with(prefix));
            Ok(())
        }
    }

    struct FixedClock(u64);
    impl BchClock for FixedClock {
        fn now_secs(&self) -> u64 {
            self.0
        }
    }

    /// Synthetic easy-PoW ASERT parameters (`pow_limit = 0x207fffff`, anchor at height `1_000`)
    /// so tests mine genuine SHA256d PoW headers in microseconds while exercising 100% of the
    /// real `aserti3-2d`, MTP-11, future-time, cumulative `U256` chainwork, and reorg paths.
    fn synthetic_asert_params() -> AsertParams {
        let pow_limit = U256::from_compact(0x207f_ffff).unwrap();
        AsertParams {
            anchor_height: 1_000,
            anchor_bits: 0x203f_ffff,
            anchor_parent_time: 1_700_000_000,
            half_life_secs: 172_800,
            target_spacing_secs: 600,
            pow_limit,
            pow_limit_bits: 0x207f_ffff,
            allow_min_difficulty_blocks: false,
        }
    }

    fn mine_header(
        prev_hash_le: [u8; 32],
        merkle_root_le: [u8; 32],
        timestamp: u32,
        bits: u32,
    ) -> [u8; HEADER_BYTES] {
        let target = U256::from_compact(bits).expect("valid synthetic bits");
        let mut raw = [0u8; HEADER_BYTES];
        raw[0..4].copy_from_slice(&0x2000_0000u32.to_le_bytes());
        raw[4..36].copy_from_slice(&prev_hash_le);
        raw[36..68].copy_from_slice(&merkle_root_le);
        raw[68..72].copy_from_slice(&timestamp.to_le_bytes());
        raw[72..76].copy_from_slice(&bits.to_le_bytes());
        for nonce in 0u32..100_000 {
            raw[76..80].copy_from_slice(&nonce.to_le_bytes());
            let mut h_be = header_hash_le(&raw);
            h_be.reverse();
            if U256::from_be_bytes(h_be) <= target {
                return raw;
            }
        }
        panic!("failed mining synthetic test header for bits 0x{bits:08x}");
    }

    fn build_checkpoint_and_chain(
        params: &AsertParams,
        count_after_cp: usize,
        merkle_tag: u8,
        spacing_override: impl Fn(usize) -> u32,
    ) -> (BchSyncCheckpoint, Vec<[u8; HEADER_BYTES]>) {
        let cp_ts = (params.anchor_parent_time + 600) as u32;
        let recent_11: [u32; 11] = std::array::from_fn(|i| cp_ts - ((10 - i) as u32) * 600);
        let cp_raw = mine_header([0x01; 32], [merkle_tag; 32], cp_ts, params.anchor_bits);
        let cp = BchSyncCheckpoint {
            height: params.anchor_height,
            block_hash: header_hash_display(&cp_raw),
            raw_header_hex: hex::encode(cp_raw),
            header_merkle_root: None,
            recent_11_timestamps: recent_11,
        };

        let mut headers = Vec::with_capacity(count_after_cp);
        let mut prev_hash = header_hash_le(&cp_raw);
        let mut prev_ts = cp_ts;
        for i in 0..count_after_cp {
            let h = params.anchor_height + 1 + (i as u64);
            let next_ts = prev_ts + spacing_override(i);
            let bits = next_bits_required(params, h - 1, u64::from(prev_ts), u64::from(next_ts))
                .unwrap();
            let raw = mine_header(prev_hash, [merkle_tag.wrapping_add(i as u8 + 1); 32], next_ts, bits);
            prev_hash = header_hash_le(&raw);
            prev_ts = next_ts;
            headers.push(raw);
        }
        (cp, headers)
    }

    struct MockHeaderTransport {
        cp_height: u64,
        /// Headers starting at `cp_height` (`chain[0]` is `cp_height`, `chain[k]` is `cp_height + k`).
        chain: Mutex<Vec<[u8; HEADER_BYTES]>>,
    }

    impl MockHeaderTransport {
        fn new(cp_raw: [u8; HEADER_BYTES], cp_height: u64, forward: Vec<[u8; HEADER_BYTES]>) -> Self {
            let mut all = Vec::with_capacity(1 + forward.len());
            all.push(cp_raw);
            all.extend(forward);
            Self {
                cp_height,
                chain: Mutex::new(all),
            }
        }

        fn replace_chain(&self, cp_raw: [u8; HEADER_BYTES], forward: Vec<[u8; HEADER_BYTES]>) {
            let mut all = Vec::with_capacity(1 + forward.len());
            all.push(cp_raw);
            all.extend(forward);
            *self.chain.lock().unwrap() = all;
        }
    }

    #[async_trait::async_trait(?Send)]
    impl BchFulcrumTransport for MockHeaderTransport {
        async fn call(&self, method: &str, params: Vec<Value>) -> BchResult<Value> {
            match method {
                "server.version" => Ok(json!(["MockFulcrum", "1.5.2"])),
                "blockchain.headers.subscribe" => {
                    let chain = self.chain.lock().unwrap();
                    let tip_h = self.cp_height + (chain.len() as u64) - 1;
                    let tip_hex = hex::encode(chain.last().unwrap());
                    Ok(json!({ "height": tip_h, "hex": tip_hex }))
                }
                "blockchain.block.headers" => {
                    let start = params[0].as_u64().unwrap();
                    let count = params[1].as_u64().unwrap() as usize;
                    let chain = self.chain.lock().unwrap();
                    if start < self.cp_height {
                        return Ok(json!({ "count": 0, "max": 2016, "hex": "" }));
                    }
                    let offset = (start - self.cp_height) as usize;
                    let slice = chain
                        .get(offset..)
                        .map(|s| &s[..s.len().min(count)])
                        .unwrap_or(&[]);
                    let mut hex_out = String::with_capacity(slice.len() * 160);
                    for raw in slice {
                        hex_out.push_str(&hex::encode(raw));
                    }
                    Ok(json!({
                        "count": slice.len(),
                        "max": 2016,
                        "hex": hex_out
                    }))
                }
                _ => Err(BchError::Electrum {
                    method: method.into(),
                    code: Some(-32601),
                    message: "unknown method".into(),
                }),
            }
        }

        fn server_url(&self) -> &str {
            "wss://mock.headers:50004"
        }
    }

    #[tokio::test]
    async fn forward_header_chain_verifies_valid_asert_headers_and_rejects_bad_nbits_and_mtp11() {
        let params = synthetic_asert_params();
        let (cp, headers) = build_checkpoint_and_chain(&params, 6, 0x10, |_| 600);
        let cp_raw: [u8; HEADER_BYTES] = hex::decode(&cp.raw_header_hex).unwrap().try_into().unwrap();
        let storage = Arc::new(MemHeaderStorage::default());
        let clock = FixedClock(1_700_050_000);

        let mut chain = BchHeaderChain::open_with_checkpoint(
            BchNetwork::Chipnet,
            params,
            cp.clone(),
            storage.clone(),
            false,
        )
        .await
        .unwrap();

        let transport = MockHeaderTransport::new(cp_raw, cp.height, headers.clone());
        let client = FulcrumClient::new(&transport);
        let status = chain.sync_headers_step(&client, &clock, None).await.unwrap();
        assert!(status.synced);
        assert_eq!(status.verified_height, cp.height + 6);
        assert!(chain.tip_chainwork() > U256::ZERO);

        // Verify persisted header lookup matches mined header.
        let hdr5 = chain.get_verified_header(cp.height + 5).await.unwrap();
        assert_eq!(hdr5.block_hash, header_hash_display(&headers[4]));

        // Live O(1) push of next valid block `cp.height + 7` succeeds without extra RPCs.
        let parent_h = cp.height + 6;
        let parent_ts = header_timestamp(&headers[5]);
        let next_ts = parent_ts + 600;
        let expected_bits =
            next_bits_required(&params, parent_h, u64::from(parent_ts), u64::from(next_ts)).unwrap();
        let good_next = mine_header(header_hash_le(&headers[5]), [0x77; 32], next_ts, expected_bits);
        let outcome = chain
            .try_append_pushed_header(parent_h + 1, &hex::encode(good_next), &clock)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            HeaderPushOutcome::Appended {
                new_tip_height: parent_h + 1
            }
        );

        // Reject invalid ASERT `nBits` (forged easy `0x207fffff` instead of exact `expected_bits`).
        let tip_raw = good_next;
        let tip_h = parent_h + 1;
        let tip_ts = header_timestamp(&tip_raw);
        let forged_easy = mine_header(header_hash_le(&tip_raw), [0x88; 32], tip_ts + 600, 0x207f_ffff);
        let bad_bits_err = chain
            .try_append_pushed_header(tip_h + 1, &hex::encode(forged_easy), &clock)
            .await
            .expect_err("forged easy nBits MUST be rejected");
        assert!(matches!(bad_bits_err, BchError::InvalidTx(ref m) if m.contains("invalid ASERT nBits")));
        assert_eq!(chain.tip_height(), tip_h, "tip must not advance on bad nBits");

        // Reject invalid MTP-11 timestamp (`block_time <= median(prev_11)`).
        let stale_ts = tip_ts - 4_000;
        let stale_bits =
            next_bits_required(&params, tip_h, u64::from(tip_ts), u64::from(stale_ts)).unwrap();
        let bad_mtp = mine_header(header_hash_le(&tip_raw), [0x99; 32], stale_ts, stale_bits);
        let mtp_err = chain
            .try_append_pushed_header(tip_h + 1, &hex::encode(bad_mtp), &clock)
            .await
            .expect_err("block violating MTP-11 MUST be rejected");
        assert!(matches!(mtp_err, BchError::InvalidTx(ref m) if m.contains("MTP-11")));

        // Reject future timestamp (> now + 7,200s).
        let far_future_ts = (clock.now_secs() + MAX_FUTURE_BLOCK_TIME_SECS + 10) as u32;
        let fut_bits =
            next_bits_required(&params, tip_h, u64::from(tip_ts), u64::from(far_future_ts)).unwrap();
        let bad_future = mine_header(header_hash_le(&tip_raw), [0xaa; 32], far_future_ts, fut_bits);
        let fut_err = chain
            .try_append_pushed_header(tip_h + 1, &hex::encode(bad_future), &clock)
            .await
            .expect_err("far-future block timestamp MUST be rejected");
        assert!(matches!(fut_err, BchError::InvalidTx(ref m) if m.contains("future limit")));
    }

    #[tokio::test]
    async fn reorg_accepts_strictly_higher_chainwork_and_rejects_equal_or_lower_work() {
        let params = synthetic_asert_params();
        // Original chain: 5 blocks after checkpoint (heights 1001..=1005).
        let (cp, orig_headers) = build_checkpoint_and_chain(&params, 5, 0x10, |_| 600);
        let cp_raw: [u8; HEADER_BYTES] = hex::decode(&cp.raw_header_hex).unwrap().try_into().unwrap();
        let storage = Arc::new(MemHeaderStorage::default());
        let clock = FixedClock(1_700_050_000);

        let mut chain = BchHeaderChain::open_with_checkpoint(
            BchNetwork::Chipnet,
            params,
            cp.clone(),
            storage,
            false,
        )
        .await
        .unwrap();

        let transport = MockHeaderTransport::new(cp_raw, cp.height, orig_headers.clone());
        let client = FulcrumClient::new(&transport);
        chain.sync_headers_step(&client, &clock, None).await.unwrap();
        let orig_tip_hash = chain.tip_hash().unwrap().to_string();
        let orig_work = chain.tip_chainwork();

        // Build a 3-block competing fork from `fork_h = 1002` (heights 1003, 1004, 1005) with
        // EQUAL length & LOWER/EQUAL work (slower timestamps => easier targets => strictly LESS work!).
        let fork_h = cp.height + 2; // 1002
        let mut weaker_fork = orig_headers[..2].to_vec(); // keep 1001, 1002
        let mut prev_h = header_hash_le(&orig_headers[1]);
        let mut prev_ts = header_timestamp(&orig_headers[1]);
        for i in 0..3u64 {
            let h = fork_h + 1 + i;
            let next_ts = prev_ts + 3_600; // slower -> easier target -> strictly less PoW work!
            let bits = next_bits_required(&params, h - 1, u64::from(prev_ts), u64::from(next_ts))
                .unwrap();
            let raw = mine_header(prev_h, [0xc0 + (i as u8); 32], next_ts, bits);
            prev_h = header_hash_le(&raw);
            prev_ts = next_ts;
            weaker_fork.push(raw);
        }

        // Replace server chain with weaker fork -> reorg MUST be REJECTED and local tip preserved!
        transport.replace_chain(cp_raw, weaker_fork);
        let weak_err = chain
            .sync_headers_step(&client, &clock, None)
            .await
            .expect_err("lower-chainwork competing fork MUST be rejected");
        assert!(matches!(weak_err, BchError::InvalidTx(ref m) if m.contains("strictly greater")));
        assert_eq!(chain.tip_hash().unwrap(), orig_tip_hash);
        assert_eq!(chain.tip_chainwork(), orig_work);

        // Now build a 4-block competing fork from `fork_h = 1002` (heights 1003..=1006) with
        // normal 600s spacing -> STRICTLY GREATER cumulative work -> reorg MUST SUCCEED!
        let mut stronger_fork = orig_headers[..2].to_vec();
        let mut prev_h = header_hash_le(&orig_headers[1]);
        let mut prev_ts = header_timestamp(&orig_headers[1]);
        for i in 0..4u64 {
            let h = fork_h + 1 + i;
            let next_ts = prev_ts + 600;
            let bits = next_bits_required(&params, h - 1, u64::from(prev_ts), u64::from(next_ts))
                .unwrap();
            let raw = mine_header(prev_h, [0xd0 + (i as u8); 32], next_ts, bits);
            prev_h = header_hash_le(&raw);
            prev_ts = next_ts;
            stronger_fork.push(raw);
        }
        let expected_new_tip_hash = header_hash_display(stronger_fork.last().unwrap());

        transport.replace_chain(cp_raw, stronger_fork.clone());
        let st = chain.sync_headers_step(&client, &clock, None).await.unwrap();
        assert!(st.synced);
        assert_eq!(st.reorg_fork_height, Some(fork_h));
        assert_eq!(st.verified_height, cp.height + 6);
        assert_eq!(chain.tip_hash().unwrap(), expected_new_tip_hash);
        assert!(chain.tip_chainwork() > orig_work);
        assert_eq!(
            chain.get_verified_header(fork_h + 1).await.unwrap().block_hash,
            header_hash_display(&stronger_fork[2])
        );
    }

    #[test]
    fn historical_checkpoint_merkle_proof_verifies_valid_and_rejects_forged_and_cve_2012_2459() {
        // Use genuine BCH mainnet block 792,772 raw header (`nBits = 0x1805842c`, passes real
        // mainnet PoW + powLimit + MAX_MAINNET_TARGET_BITS) as the proven leaf at index 2 inside
        // a 5-leaf Electrum 1.4 header Merkle tree (`cp_height = 4`, depth = 3).
        let genuine_header: [u8; HEADER_BYTES] = hex::decode(BCH_CHECKPOINT_RAW_HEADER_HEX)
            .unwrap()
            .try_into()
            .unwrap();
        let genuine_leaf_le = header_hash_le(&genuine_header);
        let leaves: Vec<[u8; 32]> = vec![
            *sha256d::Hash::hash(b"leaf-0").as_byte_array(),
            *sha256d::Hash::hash(b"leaf-1").as_byte_array(),
            genuine_leaf_le,
            *sha256d::Hash::hash(b"leaf-3").as_byte_array(),
            *sha256d::Hash::hash(b"leaf-4").as_byte_array(),
        ];

        // Compute branch & root for height = 2 (`cp_height = 4`, depth = 3).
        let mut level = leaves.clone();
        let mut branch_display = Vec::new();
        let mut idx = 2usize;
        while level.len() > 1 {
            if level.len() & 1 == 1 {
                level.push(*level.last().unwrap());
            }
            let mut sib = level[idx ^ 1];
            sib.reverse();
            branch_display.push(hex::encode(sib));
            let mut next = Vec::with_capacity(level.len() / 2);
            for pair in level.chunks_exact(2) {
                let mut cat = [0u8; 64];
                cat[..32].copy_from_slice(&pair[0]);
                cat[32..].copy_from_slice(&pair[1]);
                next.push(*sha256d::Hash::hash(&cat).as_byte_array());
            }
            level = next;
            idx >>= 1;
        }
        let mut root_be = level[0];
        root_be.reverse();
        let root_hex = hex::encode(root_be);

        let valid_proof = CheckpointHeaderProof {
            height: 2,
            cp_height: 4,
            raw_header: genuine_header,
            root: root_hex.clone(),
            branch: branch_display,
        };
        let info = verify_header_checkpoint_proof(
            &valid_proof,
            &root_hex,
            BchNetwork::Mainnet,
            true,
        )
        .unwrap();
        assert_eq!(info.height, 2);
        assert_eq!(info.block_hash, BCH_CHECKPOINT_HASH);

        // Wrong expected root must fail closed with CheckpointMismatch.
        let wrong_root = "aa".repeat(32);
        assert!(matches!(
            verify_header_checkpoint_proof(&valid_proof, &wrong_root, BchNetwork::Mainnet, true),
            Err(BchError::CheckpointMismatch(_))
        ));

        // Wrong branch depth must fail closed.
        let mut short_branch = valid_proof.clone();
        short_branch.branch.pop();
        assert!(
            verify_header_checkpoint_proof(&short_branch, &root_hex, BchNetwork::Mainnet, true)
                .is_err()
        );

        // CVE-2012-2459 duplicate left sibling at odd index (`height = 1`, `cp_height = 1`,
        // sibling == leaf) must be explicitly rejected even if root matches `SHA256d(leaf || leaf)`.
        let mut dup_cat = [0u8; 64];
        dup_cat[..32].copy_from_slice(&genuine_leaf_le);
        dup_cat[32..].copy_from_slice(&genuine_leaf_le);
        let mut dup_root = *sha256d::Hash::hash(&dup_cat).as_byte_array();
        dup_root.reverse();
        let dup_root_hex = hex::encode(dup_root);
        let mut leaf_disp = genuine_leaf_le;
        leaf_disp.reverse();
        let cve_proof = CheckpointHeaderProof {
            height: 1,
            cp_height: 1,
            raw_header: genuine_header,
            root: dup_root_hex.clone(),
            branch: vec![hex::encode(leaf_disp)],
        };
        let cve_err = verify_header_checkpoint_proof(
            &cve_proof,
            &dup_root_hex,
            BchNetwork::Mainnet,
            true,
        )
        .expect_err("duplicate left sibling MUST be rejected");
        assert!(matches!(cve_err, BchError::InvalidTx(ref m) if m.contains("CVE-2012-2459")));
    }

    #[tokio::test]
    async fn equal_work_same_height_competing_tip_keeps_local_tip_non_fatally() {
        let params = synthetic_asert_params();
        let (cp, orig_headers) = build_checkpoint_and_chain(&params, 5, 0x20, |_| 600);
        let cp_raw: [u8; HEADER_BYTES] = hex::decode(&cp.raw_header_hex).unwrap().try_into().unwrap();
        let storage = Arc::new(MemHeaderStorage::default());
        let clock = FixedClock(1_700_050_000);

        let mut chain = BchHeaderChain::open_with_checkpoint(
            BchNetwork::Chipnet,
            params,
            cp.clone(),
            storage,
            false,
        )
        .await
        .unwrap();

        let transport = MockHeaderTransport::new(cp_raw, cp.height, orig_headers.clone());
        let client = FulcrumClient::new(&transport);
        chain.sync_headers_step(&client, &clock, None).await.unwrap();
        let orig_tip_hash = chain.tip_hash().unwrap().to_string();
        let orig_work = chain.tip_chainwork();

        // Build a valid competing block at the EXACT same height (`cp.height + 5`) with identical
        // parent (`orig_headers[3]`) and identical ASERT `nBits` -> equal cumulative chainwork!
        let parent_raw = orig_headers[3];
        let parent_h = cp.height + 4;
        let parent_ts = header_timestamp(&parent_raw);
        let rival_ts = parent_ts + 600;
        let rival_bits = next_bits_required(
            &params,
            parent_h,
            u64::from(parent_ts),
            u64::from(rival_ts),
        )
        .unwrap();
        let rival_tip = mine_header(header_hash_le(&parent_raw), [0xee; 32], rival_ts, rival_bits);
        assert_ne!(header_hash_display(&rival_tip), orig_tip_hash);

        let mut rival_chain = orig_headers[..4].to_vec();
        rival_chain.push(rival_tip);
        transport.replace_chain(cp_raw, rival_chain);

        // Equal-work same-height tie MUST return Ok keeping our first-seen local tip (no fatal abort).
        let st = chain.sync_headers_step(&client, &clock, None).await.unwrap();
        assert!(st.synced);
        assert_eq!(st.reorg_fork_height, None);
        assert_eq!(st.verified_height, cp.height + 5);
        assert_eq!(chain.tip_hash().unwrap(), orig_tip_hash);
        assert_eq!(chain.tip_chainwork(), orig_work);
    }

    #[tokio::test]
    async fn save_meta_failure_rolls_back_chunks_and_leaves_cache_uncorrupted() {
        struct FailMetaHeaderStorage {
            inner: MemHeaderStorage,
            fail_meta_writes: std::sync::atomic::AtomicBool,
        }

        #[async_trait::async_trait(?Send)]
        impl BchHeaderStorage for FailMetaHeaderStorage {
            async fn load_bytes(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
                self.inner.load_bytes(key).await
            }
            async fn save_bytes(&self, key: &str, data: &[u8]) -> BchResult<()> {
                if key.ends_with("meta")
                    && self
                        .fail_meta_writes
                        .load(std::sync::atomic::Ordering::SeqCst)
                {
                    return Err(BchError::Storage("simulated meta write failure".into()));
                }
                self.inner.save_bytes(key, data).await
            }
            async fn delete_bytes(&self, key: &str) -> BchResult<()> {
                self.inner.delete_bytes(key).await
            }
            async fn clear_prefix(&self, prefix: &str) -> BchResult<()> {
                self.inner.clear_prefix(prefix).await
            }
        }

        let params = synthetic_asert_params();
        let (cp, orig_headers) = build_checkpoint_and_chain(&params, 4, 0x30, |_| 600);
        let cp_raw: [u8; HEADER_BYTES] = hex::decode(&cp.raw_header_hex).unwrap().try_into().unwrap();
        let storage = Arc::new(FailMetaHeaderStorage {
            inner: MemHeaderStorage::default(),
            fail_meta_writes: std::sync::atomic::AtomicBool::new(false),
        });
        let clock = FixedClock(1_700_050_000);

        let mut chain = BchHeaderChain::open_with_checkpoint(
            BchNetwork::Chipnet,
            params,
            cp.clone(),
            storage.clone(),
            false,
        )
        .await
        .unwrap();

        let transport = MockHeaderTransport::new(cp_raw, cp.height, orig_headers.clone());
        let client = FulcrumClient::new(&transport);
        chain.sync_headers_step(&client, &clock, None).await.unwrap();
        let orig_tip_hash = chain.tip_hash().unwrap().to_string();
        let orig_h3_hash = header_hash_display(&orig_headers[2]);

        // Build a heavier competing fork from height `cp.height + 2`, then fail `save_meta`.
        let fork_h = cp.height + 2;
        let mut heavier = orig_headers[..2].to_vec();
        let mut prev_h = header_hash_le(&orig_headers[1]);
        let mut prev_ts = header_timestamp(&orig_headers[1]);
        for i in 0..4u64 {
            let h = fork_h + 1 + i;
            let next_ts = prev_ts + 600;
            let bits = next_bits_required(&params, h - 1, u64::from(prev_ts), u64::from(next_ts))
                .unwrap();
            let raw = mine_header(prev_h, [0xf0 + (i as u8); 32], next_ts, bits);
            prev_h = header_hash_le(&raw);
            prev_ts = next_ts;
            heavier.push(raw);
        }
        transport.replace_chain(cp_raw, heavier);

        storage
            .fail_meta_writes
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = chain
            .sync_headers_step(&client, &clock, None)
            .await
            .expect_err("simulated save_meta failure must fail reorg");
        assert!(matches!(err, BchError::Storage(_)));

        // Both in-memory `meta`/cache AND persisted chunks must remain intact at the original chain!
        assert_eq!(chain.tip_height(), cp.height + 4);
        assert_eq!(chain.tip_hash().unwrap(), orig_tip_hash);
        let h3_from_chunks = chain.load_raw_header_from_chunks(cp.height + 3).await.unwrap();
        assert_eq!(header_hash_display(&h3_from_chunks), orig_h3_hash);

        // Cold re-open from persisted storage must also hydrate cleanly at the original tip.
        storage
            .fail_meta_writes
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let reopened = BchHeaderChain::open(BchNetwork::Chipnet, storage)
            .await
            .unwrap();
        assert_eq!(reopened.tip_height(), cp.height + 4);
        assert_eq!(reopened.tip_hash().unwrap(), orig_tip_hash);
    }
}
