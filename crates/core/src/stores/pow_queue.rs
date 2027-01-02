//! Fast non-blocking NIP-13 Proof-of-Work mining queue.
//!
//! Uses a zero-allocation hot loop over a pre-serialized NIP-01 canonical
//! preimage (`[0,"<pubkey>",<created_at>,<kind>,<tags_prefix>["nonce","` +
//! `<decimal_nonce>` + `","<difficulty>"]],<escaped_content>]`) with SHA-256
//! midstate cloning so each nonce iteration hashes only the decimal nonce and
//! short suffix.
//!
//! Execution model:
//! - **Native (`#[cfg(not(target_arch = "wasm32"))]`)**: Runs on background
//!   blocking worker thread(s) via `tokio::task::spawn_blocking`, never
//!   blocking the async executor or UI thread.
//! - **WASM (`#[cfg(target_arch = "wasm32")]`)**: Mines cooperatively in
//!   bounded ~15ms / 8,192-nonce chunks, yielding via
//!   `platform::timer::sleep_ms(0)` between chunks so the browser stays 60fps
//!   responsive.
//!
//! Supports instant **Cancel** and **"Send without PoW"** override (which
//! immediately signs and enqueues the unmined event with NO `nonce` tag).

use crate::platform::{spawn, timer, timestamp};
use crate::stores::media::imeta;
use crate::stores::nostr_client::publish_options::{
    dedupe_p_tags, extract_text_enrichment_tags, PublishOptions,
};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, nostr_client, publish_queue, signer};
use dioxus::prelude::*;
use nostr::event::{Event, EventBuilder, EventId, FinalizeUnsignedEvent, Tag, Tags, UnsignedEvent};
use nostr::key::PublicKey;
use nostr::nips::nip13::get_leading_zero_bits;
use nostr::types::Timestamp;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Reactive list of background PoW mining/publishing jobs for live UI progress bars.
///
/// NOTE: Register `pow_queue::reset()` in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT`).
pub static POW_QUEUE_JOBS: GlobalSignal<Vec<PowJobSnapshot>> = Signal::global(Vec::new);

/// Maximum kept completed/cancelled/failed job snapshots in [`POW_QUEUE_JOBS`].
const MAX_STORED_JOBS: usize = 16;
/// Refresh `created_at` every 5 seconds during long mining runs so timestamps stay fresh.
const TIMESTAMP_REFRESH_SECS: u64 = 5;
/// Nonces checked between atomic cancel/override checks on native threads.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_BATCH_SIZE: u64 = 8_192;
/// Max nonces per cooperative chunk on WASM before yielding to the browser event loop.
#[cfg(target_arch = "wasm32")]
const WASM_CHUNK_NONCES: u64 = 8_192;
/// Max wall-clock budget per cooperative chunk on WASM (~60fps frame budget).
#[cfg(target_arch = "wasm32")]
const WASM_CHUNK_BUDGET_MS: u64 = 15;

/// Internal registry of active job atomic controls (never stored in a `GlobalSignal`).
static JOB_CONTROLS: Mutex<Vec<(String, Arc<PowJobControl>)>> = Mutex::new(Vec::new());

/// Lifecycle status of a queued NIP-13 PoW job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PowJobStatus {
    Mining,
    Signing,
    Published { event_id: String },
    PublishedWithoutPow { event_id: String },
    Cancelled,
    Failed(String),
}

impl PowJobStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Mining | Self::Signing)
    }
}

/// Immutable UI snapshot of one PoW mining job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowJobSnapshot {
    pub id: String,
    pub label: String,
    pub target_difficulty: u8,
    pub status: PowJobStatus,
    pub hashes_computed: u64,
    pub hashes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub started_at_secs: u64,
    pub finished_at_secs: Option<u64>,
}

/// Lock-free cancellation and override flags shared between UI controls and a miner task.
#[derive(Debug, Default)]
pub struct PowJobControl {
    cancel: AtomicBool,
    send_without_pow: AtomicBool,
    hashes_done: AtomicU64,
}

impl PowJobControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn request_send_without_pow(&self) {
        self.send_without_pow.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn is_send_without_pow(&self) -> bool {
        self.send_without_pow.load(Ordering::Acquire)
    }

    pub fn hashes(&self) -> u64 {
        self.hashes_done.load(Ordering::Relaxed)
    }

    fn add_hashes(&self, delta: u64) {
        self.hashes_done.fetch_add(delta, Ordering::Relaxed);
    }
}

/// Successful mining outcome containing the mined [`UnsignedEvent`] with matching ID.
#[derive(Clone, Debug)]
pub struct PowMineOutcome {
    pub unsigned: UnsignedEvent,
    pub nonce: u128,
    pub hashes_computed: u64,
    pub achieved_bits: u8,
}

/// Resolution of a cooperative mining invocation.
#[derive(Clone, Debug)]
pub enum PowMineStop {
    Found(PowMineOutcome),
    Cancelled,
    SendWithoutPow,
}

/// Pre-serialized NIP-01 canonical preimage with SHA-256 midstate cached after the
/// static prefix (`[0,"<pubkey>",<created_at>,<kind>,<tags_prefix>["nonce","`).
#[derive(Clone)]
pub struct PowMidstate {
    prefix_hasher: Sha256,
    suffix: Vec<u8>,
    difficulty: u8,
}

impl PowMidstate {
    /// Build a midstate for `unsigned` (excluding any existing `nonce` tag) and `difficulty`.
    pub fn from_unsigned(unsigned: &UnsignedEvent, difficulty: u8) -> Result<Self, String> {
        let base_tags: Vec<Tag> = unsigned
            .tags
            .iter()
            .filter(|t| t.kind() != "nonce")
            .cloned()
            .collect();
        let base_tags = Tags::from_list(base_tags);
        Self::from_parts(
            &unsigned.pubkey,
            &unsigned.created_at,
            &unsigned.kind,
            &base_tags,
            &unsigned.content,
            difficulty,
        )
    }

    /// Build a midstate from pre-cleaned NIP-01 fields.
    pub fn from_parts(
        pubkey: &PublicKey,
        created_at: &Timestamp,
        kind: &nostr::event::Kind,
        base_tags: &Tags,
        content: &str,
        difficulty: u8,
    ) -> Result<Self, String> {
        let pubkey_json =
            serde_json::to_vec(pubkey).map_err(|e| format!("Failed to serialize pubkey: {e}"))?;
        let created_json = serde_json::to_vec(created_at)
            .map_err(|e| format!("Failed to serialize created_at: {e}"))?;
        let kind_json =
            serde_json::to_vec(kind).map_err(|e| format!("Failed to serialize kind: {e}"))?;
        let tags_json =
            serde_json::to_vec(base_tags).map_err(|e| format!("Failed to serialize tags: {e}"))?;
        let content_json = serde_json::to_vec(content)
            .map_err(|e| format!("Failed to serialize content: {e}"))?;

        let mut prefix = Vec::with_capacity(
            3 + pubkey_json.len() + created_json.len() + kind_json.len() + tags_json.len() + 16,
        );
        prefix.extend_from_slice(b"[0,");
        prefix.extend_from_slice(&pubkey_json);
        prefix.push(b',');
        prefix.extend_from_slice(&created_json);
        prefix.push(b',');
        prefix.extend_from_slice(&kind_json);
        prefix.push(b',');
        if tags_json.len() == 2 {
            // `[]` -> `[`
            prefix.push(b'[');
        } else {
            // `[tag1,...]` -> `[tag1,...,`
            prefix.extend_from_slice(&tags_json[..tags_json.len() - 1]);
            prefix.push(b',');
        }
        prefix.extend_from_slice(b"[\"nonce\",\"");

        let diff_str = difficulty.to_string();
        let mut suffix = Vec::with_capacity(diff_str.len() + content_json.len() + 10);
        suffix.extend_from_slice(b"\",\"");
        suffix.extend_from_slice(diff_str.as_bytes());
        suffix.extend_from_slice(b"\"]],");
        suffix.extend_from_slice(&content_json);
        suffix.push(b']');

        let mut prefix_hasher = Sha256::new();
        prefix_hasher.update(&prefix);

        Ok(Self {
            prefix_hasher,
            suffix,
            difficulty,
        })
    }

    /// Hash one candidate decimal `nonce` without heap allocations, returning the
    /// 32-byte SHA-256 digest.
    #[inline]
    pub fn hash_nonce(&self, nonce: u128, buf: &mut [u8; 40]) -> [u8; 32] {
        let nonce_bytes = format_u128_decimal(nonce, buf);
        let mut hasher = self.prefix_hasher.clone();
        hasher.update(nonce_bytes);
        hasher.update(&self.suffix);
        hasher.finalize().into()
    }

    /// Test one candidate `nonce`, returning `Some((digest, leading_zero_bits))` on hit.
    #[inline]
    pub fn try_nonce(&self, nonce: u128, buf: &mut [u8; 40]) -> Option<([u8; 32], u8)> {
        let digest = self.hash_nonce(nonce, buf);
        let bits = get_leading_zero_bits(digest);
        if bits >= self.difficulty {
            Some((digest, bits))
        } else {
            None
        }
    }
}

/// Write decimal representation of `n` into a stack buffer with zero heap allocation.
#[inline]
fn format_u128_decimal(mut n: u128, buf: &mut [u8; 40]) -> &[u8] {
    if n == 0 {
        buf[39] = b'0';
        return &buf[39..];
    }
    let mut idx = 40usize;
    while n > 0 {
        idx -= 1;
        buf[idx] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[idx..]
}

/// Strip any pre-existing `nonce` tags so re-mining never duplicates tags.
fn strip_nonce_tags(tags: &Tags) -> Tags {
    let cleaned: Vec<Tag> = tags
        .iter()
        .filter(|t| t.kind() != "nonce")
        .cloned()
        .collect();
    Tags::from_list(cleaned)
}

/// Finalize a mined [`UnsignedEvent`] with `Tag::pow(nonce, difficulty)` and its exact `EventId`.
fn attach_pow_solution(
    mut unsigned: UnsignedEvent,
    created_at: Timestamp,
    nonce: u128,
    difficulty: u8,
    digest: [u8; 32],
) -> UnsignedEvent {
    let mut tags: Vec<Tag> = unsigned
        .tags
        .iter()
        .filter(|t| t.kind() != "nonce")
        .cloned()
        .collect();
    tags.push(Tag::pow(nonce, difficulty));
    unsigned.created_at = created_at;
    unsigned.tags = Tags::from_list(tags);
    let event_id = EventId::from_byte_array(digest);
    debug_assert_eq!(
        unsigned.compute_id(),
        event_id,
        "midstate SHA-256 preimage must match UnsignedEvent::compute_id()"
    );
    unsigned.id = Some(event_id);
    unsigned
}

/// Estimate expected remaining seconds for `target_difficulty` leading zero bits at `hashes_per_sec`.
pub fn estimate_eta_secs(target_difficulty: u8, hashes_per_sec: u64) -> Option<u64> {
    if target_difficulty == 0 || hashes_per_sec == 0 {
        return None;
    }
    let expected_hashes = 1u128 << target_difficulty.min(40);
    let secs = expected_hashes.div_ceil(u128::from(hashes_per_sec));
    Some(secs.min(u64::MAX as u128) as u64)
}

/// Human-friendly hash-rate string (e.g. `"482 kH/s"`, `"1.4 MH/s"`).
pub fn format_hash_rate(hps: u64) -> String {
    if hps >= 1_000_000 {
        format!("{:.1} MH/s", hps as f64 / 1_000_000.0)
    } else if hps >= 1_000 {
        format!("{:.1} kH/s", hps as f64 / 1_000.0)
    } else {
        format!("{hps} H/s")
    }
}

/// Human-friendly ETA label (e.g. `"~3s"`, `"~2m 15s"`, `"estimating…"`).
pub fn format_eta(eta_secs: Option<u64>) -> String {
    match eta_secs {
        None => "estimating…".to_string(),
        Some(0) => "<1s".to_string(),
        Some(s) if s < 60 => format!("~{s}s"),
        Some(s) if s < 3600 => format!("~{}m {}s", s / 60, s % 60),
        Some(s) => format!("~{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

/// Synchronously mine NIP-13 Proof-of-Work on `unsigned` using the fast SHA-256 midstate loop.
///
/// Primarily intended for unit tests and direct synchronous callers; UI paths
/// should always use [`mine_unsigned_event_cooperative`] or [`enqueue_pow_note`].
pub fn mine_unsigned_event_sync(
    unsigned: UnsignedEvent,
    difficulty: u8,
) -> Result<PowMineOutcome, String> {
    let clamped = nostrblue_protocol::nip13_policy::clamp_difficulty(difficulty, unsigned.kind);
    if clamped == 0 {
        let mut out = unsigned;
        let id = out.compute_id();
        out.id = Some(id);
        let bits = get_leading_zero_bits(id.as_bytes());
        return Ok(PowMineOutcome {
            unsigned: out,
            nonce: 0,
            hashes_computed: 0,
            achieved_bits: bits,
        });
    }

    let base_tags = strip_nonce_tags(&unsigned.tags);
    let created_at = unsigned.created_at;
    let midstate = PowMidstate::from_parts(
        &unsigned.pubkey,
        &created_at,
        &unsigned.kind,
        &base_tags,
        &unsigned.content,
        clamped,
    )?;

    let mut nonce_buf = [0u8; 40];
    let mut nonce: u128 = 0;
    let mut hashes: u64 = 0;
    loop {
        hashes = hashes.saturating_add(1);
        if let Some((digest, bits)) = midstate.try_nonce(nonce, &mut nonce_buf) {
            let mined = attach_pow_solution(unsigned, created_at, nonce, clamped, digest);
            return Ok(PowMineOutcome {
                unsigned: mined,
                nonce,
                hashes_computed: hashes,
                achieved_bits: bits,
            });
        }
        nonce = nonce.wrapping_add(1);
    }
}

/// Non-blocking, cancellable NIP-13 PoW miner with live hash-rate & ETA progress callbacks.
///
/// - On native targets: spawns background worker thread(s) via `tokio::task::spawn_blocking`.
/// - On WASM: yields cooperatively via `platform::timer::sleep_ms(0)` every ~15ms / 8,192 nonces.
pub async fn mine_unsigned_event_cooperative<F>(
    unsigned: UnsignedEvent,
    difficulty: u8,
    control: Arc<PowJobControl>,
    on_progress: F,
) -> Result<PowMineStop, String>
where
    F: Fn(u64, u64, Option<u64>) + Send + Sync + 'static,
{
    let clamped = nostrblue_protocol::nip13_policy::clamp_difficulty(difficulty, unsigned.kind);
    if clamped == 0 {
        let mut out = unsigned;
        let id = out.compute_id();
        out.id = Some(id);
        let bits = get_leading_zero_bits(id.as_bytes());
        return Ok(PowMineStop::Found(PowMineOutcome {
            unsigned: out,
            nonce: 0,
            hashes_computed: 0,
            achieved_bits: bits,
        }));
    }

    if control.is_cancelled() {
        return Ok(PowMineStop::Cancelled);
    }
    if control.is_send_without_pow() {
        return Ok(PowMineStop::SendWithoutPow);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let on_progress = Arc::new(on_progress);
        let control_worker = Arc::clone(&control);
        let control_ticker = Arc::clone(&control);
        let progress_ticker = Arc::clone(&on_progress);
        let started = universal_time::Instant::now();

        let mining_handle = tokio::task::spawn_blocking(move || -> Result<PowMineStop, String> {
            let base_tags = strip_nonce_tags(&unsigned.tags);
            let num_workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(1, 4))
                .unwrap_or(1);

            type PowSolution = (Timestamp, u128, [u8; 32], u8);
            let found_flag = Arc::new(AtomicBool::new(false));
            let solution: Mutex<Option<PowSolution>> = Mutex::new(None);
            let first_err: Mutex<Option<String>> = Mutex::new(None);

            std::thread::scope(|scope| {
                for worker_id in 0..num_workers {
                    let control_ref = &control_worker;
                    let found_ref = &found_flag;
                    let sol_ref = &solution;
                    let err_ref = &first_err;
                    let pubkey = unsigned.pubkey;
                    let kind = unsigned.kind;
                    let base_tags_ref = &base_tags;
                    let content_ref = unsigned.content.as_str();
                    let initial_created = unsigned.created_at;

                    scope.spawn(move || {
                        let mut current_ts = initial_created;
                        let mut last_refresh = universal_time::Instant::now();
                        let mut midstate = match PowMidstate::from_parts(
                            &pubkey,
                            &current_ts,
                            &kind,
                            base_tags_ref,
                            content_ref,
                            clamped,
                        ) {
                            Ok(m) => m,
                            Err(e) => {
                                if let Ok(mut guard) = err_ref.lock()
                                    && guard.is_none()
                                {
                                    *guard = Some(e);
                                }
                                found_ref.store(true, Ordering::Release);
                                return;
                            }
                        };

                        let stride = num_workers as u128;
                        let mut nonce: u128 = worker_id as u128;
                        let mut nonce_buf = [0u8; 40];

                        loop {
                            if found_ref.load(Ordering::Acquire)
                                || control_ref.is_cancelled()
                                || control_ref.is_send_without_pow()
                            {
                                return;
                            }

                            let mut batch_count = 0u64;
                            while batch_count < NATIVE_BATCH_SIZE {
                                batch_count += 1;
                                if let Some((digest, bits)) = midstate.try_nonce(nonce, &mut nonce_buf)
                                {
                                    control_ref.add_hashes(batch_count);
                                    if !found_ref.swap(true, Ordering::AcqRel)
                                        && let Ok(mut guard) = sol_ref.lock()
                                    {
                                        *guard = Some((current_ts, nonce, digest, bits));
                                    }
                                    return;
                                }
                                nonce = nonce.wrapping_add(stride);
                            }
                            control_ref.add_hashes(batch_count);

                            if last_refresh.elapsed() >= Duration::from_secs(TIMESTAMP_REFRESH_SECS)
                            {
                                let refreshed_ts = Timestamp::from(timestamp::now_secs());
                                if refreshed_ts != current_ts {
                                    current_ts = refreshed_ts;
                                    if let Ok(next_mid) = PowMidstate::from_parts(
                                        &pubkey,
                                        &current_ts,
                                        &kind,
                                        base_tags_ref,
                                        content_ref,
                                        clamped,
                                    ) {
                                        midstate = next_mid;
                                    }
                                }
                                last_refresh = universal_time::Instant::now();
                            }
                        }
                    });
                }
            });

            if let Ok(mut err_guard) = first_err.lock()
                && let Some(err) = err_guard.take()
            {
                return Err(err);
            }
            if control_worker.is_cancelled() {
                return Ok(PowMineStop::Cancelled);
            }
            if control_worker.is_send_without_pow() {
                return Ok(PowMineStop::SendWithoutPow);
            }
            let maybe_sol = solution.lock().ok().and_then(|mut g| g.take());
            match maybe_sol {
                Some((ts, nonce, digest, bits)) => {
                    let total_hashes = control_worker.hashes();
                    let mined = attach_pow_solution(unsigned, ts, nonce, clamped, digest);
                    Ok(PowMineStop::Found(PowMineOutcome {
                        unsigned: mined,
                        nonce,
                        hashes_computed: total_hashes,
                        achieved_bits: bits,
                    }))
                }
                None => Ok(PowMineStop::Cancelled),
            }
        });

        let result = loop {
            if mining_handle.is_finished() {
                break mining_handle
                    .await
                    .map_err(|e| format!("PoW worker join failed: {e}"))?;
            }
            let hashes = control_ticker.hashes();
            let elapsed_secs = started.elapsed().as_secs_f64();
            let hps = if elapsed_secs > 0.05 {
                (hashes as f64 / elapsed_secs) as u64
            } else {
                0
            };
            progress_ticker(hashes, hps, estimate_eta_secs(clamped, hps));
            timer::sleep_ms(150).await;
        };
        let hashes = control.hashes();
        let elapsed_secs = started.elapsed().as_secs_f64();
        let hps = if elapsed_secs > 0.01 {
            (hashes as f64 / elapsed_secs) as u64
        } else {
            0
        };
        on_progress(hashes, hps, estimate_eta_secs(clamped, hps));
        result
    }

    #[cfg(target_arch = "wasm32")]
    {
        let base_tags = strip_nonce_tags(&unsigned.tags);
        let mut current_ts = unsigned.created_at;
        let mut midstate = PowMidstate::from_parts(
            &unsigned.pubkey,
            &current_ts,
            &unsigned.kind,
            &base_tags,
            &unsigned.content,
            clamped,
        )?;
        let started = universal_time::Instant::now();
        let mut last_refresh = started;
        let mut nonce: u128 = 0;
        let mut nonce_buf = [0u8; 40];

        loop {
            if control.is_cancelled() {
                return Ok(PowMineStop::Cancelled);
            }
            if control.is_send_without_pow() {
                return Ok(PowMineStop::SendWithoutPow);
            }

            let chunk_start = universal_time::Instant::now();
            let mut chunk_hashes = 0u64;
            while chunk_hashes < WASM_CHUNK_NONCES {
                // Check wall-clock budget every 1,024 hashes to keep UI smooth at 60fps.
                if chunk_hashes > 0
                    && chunk_hashes.is_multiple_of(1024)
                    && chunk_start.elapsed() >= Duration::from_millis(WASM_CHUNK_BUDGET_MS)
                {
                    break;
                }
                chunk_hashes += 1;
                if let Some((digest, bits)) = midstate.try_nonce(nonce, &mut nonce_buf) {
                    control.add_hashes(chunk_hashes);
                    let total = control.hashes();
                    let elapsed_secs = started.elapsed().as_secs_f64();
                    let hps = if elapsed_secs > 0.01 {
                        (total as f64 / elapsed_secs) as u64
                    } else {
                        0
                    };
                    on_progress(total, hps, Some(0));
                    let mined = attach_pow_solution(unsigned, current_ts, nonce, clamped, digest);
                    return Ok(PowMineStop::Found(PowMineOutcome {
                        unsigned: mined,
                        nonce,
                        hashes_computed: total,
                        achieved_bits: bits,
                    }));
                }
                nonce = nonce.wrapping_add(1);
            }
            control.add_hashes(chunk_hashes);

            let total = control.hashes();
            let elapsed_secs = started.elapsed().as_secs_f64();
            let hps = if elapsed_secs > 0.05 {
                (total as f64 / elapsed_secs) as u64
            } else {
                0
            };
            on_progress(total, hps, estimate_eta_secs(clamped, hps));

            if last_refresh.elapsed() >= Duration::from_secs(TIMESTAMP_REFRESH_SECS) {
                let refreshed_ts = Timestamp::from(timestamp::now_secs());
                if refreshed_ts != current_ts {
                    current_ts = refreshed_ts;
                    if let Ok(next_mid) = PowMidstate::from_parts(
                        &unsigned.pubkey,
                        &current_ts,
                        &unsigned.kind,
                        &base_tags,
                        &unsigned.content,
                        clamped,
                    ) {
                        midstate = next_mid;
                    }
                }
                last_refresh = universal_time::Instant::now();
            }

            // Cooperative yield back to the browser event loop.
            timer::sleep_ms(0).await;
        }
    }
}

fn register_control(job_id: &str, control: Arc<PowJobControl>) {
    if let Ok(mut list) = JOB_CONTROLS.lock() {
        list.push((job_id.to_string(), control));
    }
}

fn unregister_control(job_id: &str) {
    if let Ok(mut list) = JOB_CONTROLS.lock() {
        list.retain(|(id, _)| id != job_id);
    }
}

fn push_job_snapshot(snapshot: PowJobSnapshot) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut jobs = POW_QUEUE_JOBS.write();
    jobs.insert(0, snapshot);
    // Keep all active jobs plus bounded history of finished ones.
    if jobs.len() > MAX_STORED_JOBS {
        let mut kept_finished = 0usize;
        jobs.retain(|j| {
            if j.status.is_active() {
                true
            } else {
                kept_finished += 1;
                kept_finished <= MAX_STORED_JOBS
            }
        });
    }
}

fn update_job_snapshot(job_id: &str, mutate: impl FnOnce(&mut PowJobSnapshot)) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut jobs = POW_QUEUE_JOBS.write();
    if let Some(slot) = jobs.iter_mut().find(|j| j.id == job_id) {
        mutate(slot);
    }
}

/// Immediately cancel an active PoW mining job.
pub fn cancel_job(job_id: &str) {
    if let Ok(list) = JOB_CONTROLS.lock()
        && let Some((_, ctrl)) = list.iter().find(|(id, _)| id == job_id)
    {
        ctrl.cancel();
    }
    let now = timestamp::now_secs();
    update_job_snapshot(job_id, |slot| {
        if slot.status.is_active() {
            slot.status = PowJobStatus::Cancelled;
            slot.eta_secs = None;
            slot.finished_at_secs = Some(now);
        }
    });
}

/// Immediately abort PoW mining for `job_id` and publish the event without a `nonce` tag.
pub fn send_without_pow(job_id: &str) {
    if let Ok(list) = JOB_CONTROLS.lock()
        && let Some((_, ctrl)) = list.iter().find(|(id, _)| id == job_id)
    {
        ctrl.request_send_without_pow();
    }
}

/// Remove a completed, cancelled, or failed job from [`POW_QUEUE_JOBS`].
pub fn dismiss_job(job_id: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    POW_QUEUE_JOBS
        .write()
        .retain(|j| j.id != job_id || j.status.is_active());
}

/// Cancel all active PoW mining jobs and clear [`POW_QUEUE_JOBS`] (called at logout).
pub fn reset() {
    if let Ok(mut list) = JOB_CONTROLS.lock() {
        for (_, ctrl) in list.iter() {
            ctrl.cancel();
        }
        list.clear();
    }
    if dioxus::core::Runtime::try_current().is_some() {
        POW_QUEUE_JOBS.write().clear();
    }
}

/// Queue any [`EventBuilder`] for background non-blocking NIP-13 PoW mining,
/// signing, and relay publication via [`publish_queue::enqueue`].
///
/// Returns the job ID immediately so the caller's composer stays unblocked.
pub fn enqueue_pow_event(
    builder: EventBuilder,
    difficulty: u8,
    event_type: QueueEventType,
    label: String,
    on_published: Option<Arc<dyn Fn(Event) + Send + Sync>>,
) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let active_signer = signer::get_signer().ok_or_else(|| "No signer available".to_string())?;
    let session_gen = auth_store::session_generation();
    let expected_pubkey = auth_store::get_pubkey().and_then(|pk| PublicKey::parse(&pk).ok());

    let builder = crate::utils::nips::nip89::tag_event_builder(builder);
    let effective_difficulty =
        nostrblue_protocol::nip13_policy::clamp_difficulty(difficulty, builder.kind);

    let job_id = uuid::Uuid::new_v4().to_string();
    let control = PowJobControl::new();
    register_control(&job_id, Arc::clone(&control));

    let started_at = timestamp::now_secs();
    push_job_snapshot(PowJobSnapshot {
        id: job_id.clone(),
        label,
        target_difficulty: effective_difficulty,
        status: if effective_difficulty > 0 {
            PowJobStatus::Mining
        } else {
            PowJobStatus::Signing
        },
        hashes_computed: 0,
        hashes_per_sec: 0,
        eta_secs: None,
        started_at_secs: started_at,
        finished_at_secs: None,
    });

    let job_id_task = job_id.clone();
    spawn::spawn_forever_catch_unwind("pow_queue_worker", async move {
        let result: Result<(Event, bool), String> = async {
            if !auth_store::session_current(session_gen) {
                return Err("Session changed before mining started".to_string());
            }
            let blue_signer = active_signer.as_nostr_signer();
            let pubkey = blue_signer.get_public_key().await?;
            if let Some(expected) = expected_pubkey
                && pubkey != expected
            {
                return Err("Active signer pubkey mismatch".to_string());
            }

            let unmined = builder.finalize_unsigned(pubkey);
            let unmined_clean = UnsignedEvent {
                id: None,
                pubkey: unmined.pubkey,
                created_at: unmined.created_at,
                kind: unmined.kind,
                tags: strip_nonce_tags(&unmined.tags),
                content: unmined.content.clone(),
            };

            let (to_sign, without_pow) = if effective_difficulty > 0 {
                let progress_id = job_id_task.clone();
                let stop = mine_unsigned_event_cooperative(
                    unmined_clean.clone(),
                    effective_difficulty,
                    Arc::clone(&control),
                    move |hashes, hps, eta| {
                        update_job_snapshot(&progress_id, |slot| {
                            if slot.status == PowJobStatus::Mining {
                                slot.hashes_computed = hashes;
                                slot.hashes_per_sec = hps;
                                slot.eta_secs = eta;
                            }
                        });
                    },
                )
                .await?;

                match stop {
                    PowMineStop::Found(outcome) => (outcome.unsigned, false),
                    PowMineStop::SendWithoutPow => {
                        let mut fresh = unmined_clean;
                        fresh.created_at = Timestamp::from(timestamp::now_secs());
                        fresh.id = None;
                        (fresh, true)
                    }
                    PowMineStop::Cancelled => {
                        let now = timestamp::now_secs();
                        update_job_snapshot(&job_id_task, |slot| {
                            slot.status = PowJobStatus::Cancelled;
                            slot.eta_secs = None;
                            slot.finished_at_secs = Some(now);
                        });
                        unregister_control(&job_id_task);
                        return Err(String::new());
                    }
                }
            } else {
                (unmined_clean, true)
            };

            if control.is_cancelled() {
                let now = timestamp::now_secs();
                update_job_snapshot(&job_id_task, |slot| {
                    slot.status = PowJobStatus::Cancelled;
                    slot.eta_secs = None;
                    slot.finished_at_secs = Some(now);
                });
                unregister_control(&job_id_task);
                return Err(String::new());
            }

            if !auth_store::session_current(session_gen) {
                return Err("Session changed before signing event".to_string());
            }

            update_job_snapshot(&job_id_task, |slot| {
                slot.status = PowJobStatus::Signing;
                slot.eta_secs = Some(0);
            });

            let signed = blue_signer.sign_event(to_sign).await?;
            if control.is_cancelled() {
                if auth_store::session_current(session_gen) {
                    let now = timestamp::now_secs();
                    update_job_snapshot(&job_id_task, |slot| {
                        slot.status = PowJobStatus::Cancelled;
                        slot.eta_secs = None;
                        slot.finished_at_secs = Some(now);
                    });
                }
                unregister_control(&job_id_task);
                return Err(String::new());
            }
            if !auth_store::session_current(session_gen) {
                return Err("Session changed while signing event".to_string());
            }
            if signed.pubkey != pubkey || signed.verify().is_err() {
                return Err("Signed event failed pubkey or signature verification".to_string());
            }
            let _queue_id =
                publish_queue::enqueue(signed.clone(), event_type, None, HashMap::new()).await;
            Ok((signed, without_pow))
        }
        .await;

        unregister_control(&job_id_task);

        if !auth_store::session_current(session_gen) {
            return;
        }

        match result {
            Ok((event, without_pow)) => {
                let event_id = event.id.to_hex();
                let now = timestamp::now_secs();
                update_job_snapshot(&job_id_task, |slot| {
                    slot.status = if without_pow {
                        PowJobStatus::PublishedWithoutPow {
                            event_id: event_id.clone(),
                        }
                    } else {
                        PowJobStatus::Published {
                            event_id: event_id.clone(),
                        }
                    };
                    slot.eta_secs = Some(0);
                    slot.finished_at_secs = Some(now);
                });
                if let Some(cb) = on_published {
                    cb(event);
                }
            }
            Err(err) if err.is_empty() => {
                // Already transitioned to Cancelled above.
            }
            Err(err) => {
                log::error!("PoW queue job {job_id_task} failed: {err}");
                let now = timestamp::now_secs();
                update_job_snapshot(&job_id_task, |slot| {
                    slot.status = PowJobStatus::Failed(err);
                    slot.eta_secs = None;
                    slot.finished_at_secs = Some(now);
                });
            }
        }
    });

    Ok(job_id)
}

/// Build a full Kind 1 note (with mentions, quotes, custom emojis, NIP-92 `imeta`,
/// NIP-36 CW, NIP-70 protected, plus caller `extra_tags`) and enqueue it in the
/// non-blocking PoW queue.
pub fn enqueue_pow_note(
    content: String,
    extra_tags: Vec<Vec<String>>,
    content_warning: Option<String>,
    is_protected: bool,
    difficulty: u8,
    on_published: Option<Arc<dyn Fn(Event) + Send + Sync>>,
) -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }

    let mut tags = extract_text_enrichment_tags(&content);
    let opts = PublishOptions {
        content_warning,
        is_protected,
        extra_tags,
        ..Default::default()
    };
    tags.extend(opts.to_nostr_tags());

    let imeta_raw = imeta::take_imeta_tags_for(&content);
    if !imeta_raw.is_empty() {
        tags.extend(imeta::to_nostr_tags(imeta_raw));
    }
    dedupe_p_tags(&mut tags);

    let preview: String = content.trim().chars().take(48).collect();
    let label = if preview.is_empty() {
        "Note".to_string()
    } else {
        preview
    };

    let builder = EventBuilder::new(nostr::event::Kind::TextNote, &content).tags(tags);
    enqueue_pow_event(builder, difficulty, QueueEventType::Note, label, on_published)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{FinalizeEvent, Kind};
    use nostr::key::Keys;

    #[test]
    fn midstate_hash_matches_canonical_event_id_across_tag_and_content_shapes() {
        let keys = Keys::generate();
        let cases: Vec<(Vec<Tag>, &str)> = vec![
            (vec![], "plain hello"),
            (
                vec![
                    Tag::custom("subject", ["Math & PoW"]),
                    Tag::expiration(Timestamp::from(1_900_000_000)),
                    Tag::custom("g", ["u4pru"]),
                ],
                "Line 1\n\"quoted\" \\ backslash & emoji 🚀 $E = mc^2$",
            ),
            (
                vec![Tag::pow(999, 8), Tag::hashtag("nostr")],
                "stale nonce tag is stripped cleanly",
            ),
        ];

        for (tags, content) in cases {
            let unsigned = EventBuilder::new(Kind::TextNote, content)
                .tags(tags)
                .custom_created_at(Timestamp::from(1_750_000_000))
                .finalize_unsigned(keys.public_key());

            let difficulty = 8u8;
            let nonce = 42_424_242u128;
            let midstate = PowMidstate::from_unsigned(&unsigned, difficulty).unwrap();
            let mut buf = [0u8; 40];
            let digest = midstate.hash_nonce(nonce, &mut buf);

            let with_pow =
                attach_pow_solution(unsigned, Timestamp::from(1_750_000_000), nonce, difficulty, digest);
            assert_eq!(with_pow.id, Some(with_pow.compute_id()));
            assert_eq!(with_pow.id.unwrap().as_bytes(), &digest);
        }
    }

    #[test]
    fn sync_miner_satisfies_target_difficulty_and_verifies_nip13() {
        let keys = Keys::generate();
        let unsigned = EventBuilder::new(Kind::TextNote, "Fast midstate PoW note")
            .tags([
                Tag::custom("subject", ["Proof of Work"]),
                Tag::custom("g", ["dr5ru"]),
            ])
            .custom_created_at(Timestamp::from(1_750_000_123))
            .finalize_unsigned(keys.public_key());

        let target = 10u8;
        let outcome = mine_unsigned_event_sync(unsigned, target).expect("mine pow");
        let id = outcome.unsigned.id.expect("mined id set");
        assert_eq!(id, outcome.unsigned.compute_id());
        assert!(
            get_leading_zero_bits(id.as_bytes()) >= target,
            "expected >= {target} leading zero bits, got {}",
            get_leading_zero_bits(id.as_bytes())
        );
        assert!(outcome.achieved_bits >= target);
        assert!(outcome.hashes_computed > 0);

        let signed = outcome.unsigned.finalize(&keys).expect("sign mined event");
        let verified = nostrblue_protocol::nip13_policy::verified_pow_difficulty(&signed);
        assert_eq!(verified, Some(target));
    }

    #[tokio::test]
    async fn cooperative_miner_honors_cancel_and_send_without_pow() {
        let keys = Keys::generate();
        let unsigned = EventBuilder::new(Kind::TextNote, "Interruptible PoW")
            .custom_created_at(Timestamp::from(1_750_000_456))
            .finalize_unsigned(keys.public_key());

        let cancel_ctrl = PowJobControl::new();
        cancel_ctrl.cancel();
        let stop_cancel = mine_unsigned_event_cooperative(
            unsigned.clone(),
            20,
            cancel_ctrl,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert!(matches!(stop_cancel, PowMineStop::Cancelled));

        let bypass_ctrl = PowJobControl::new();
        bypass_ctrl.request_send_without_pow();
        let stop_bypass = mine_unsigned_event_cooperative(
            unsigned.clone(),
            20,
            bypass_ctrl,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert!(matches!(stop_bypass, PowMineStop::SendWithoutPow));

        // Normal low-difficulty cooperative mine succeeds cleanly.
        let run_ctrl = PowJobControl::new();
        let stop_ok = mine_unsigned_event_cooperative(unsigned, 8, run_ctrl, |_, _, _| {})
            .await
            .unwrap();
        match stop_ok {
            PowMineStop::Found(outcome) => {
                let id = outcome.unsigned.id.expect("id");
                assert_eq!(id, outcome.unsigned.compute_id());
                assert!(get_leading_zero_bits(id.as_bytes()) >= 8);
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn eta_and_rate_formatters_behave_sensibly() {
        assert_eq!(estimate_eta_secs(0, 100_000), None);
        assert_eq!(estimate_eta_secs(16, 0), None);
        assert_eq!(estimate_eta_secs(16, 65_536), Some(1));
        assert_eq!(format_hash_rate(500), "500 H/s");
        assert_eq!(format_hash_rate(25_000), "25.0 kH/s");
        assert_eq!(format_hash_rate(2_500_000), "2.5 MH/s");
        assert_eq!(format_eta(None), "estimating…");
        assert_eq!(format_eta(Some(0)), "<1s");
        assert_eq!(format_eta(Some(12)), "~12s");
        assert_eq!(format_eta(Some(125)), "~2m 5s");
    }
}
