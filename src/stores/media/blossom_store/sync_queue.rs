//! App-level concurrent background Blossom sync queue for mirroring gaps,
//! expiring (`Sunset`) blobs, and HLS `.m3u8` video bundles without cancelling
//! sibling jobs.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use super::inventory::{is_fully_mirrored, BlobPresenceState, MEDIA_ITEMS};
use super::servers::get_servers;
use super::transfer::mirror_file_to_server;
use super::MediaItem;
use crate::stores::auth_store;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlossomSyncJobStatus {
    Queued,
    Running,
    Done,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlossomSyncJob {
    pub id: String,
    pub sha256: String,
    pub target_server: String,
    pub label: String,
    pub status: BlossomSyncJobStatus,
}

#[derive(Clone, Debug, Default, Store)]
pub struct BlossomSyncQueueStore {
    pub jobs: Vec<BlossomSyncJob>,
    pub running: bool,
    pub cancelled: bool,
}

/// Global reactive sync queue store (registered in `stores/account_reset.rs`).
pub static BLOSSOM_SYNC_QUEUE: dioxus_stores::GlobalStore<BlossomSyncQueueStore> =
    Global::new(BlossomSyncQueueStore::default);

pub(crate) fn reset_sync_queue() {
    let store = BLOSSOM_SYNC_QUEUE.resolve();
    *store.cancelled().write() = true;
    *store.running().write() = false;
    store.jobs().write().clear();
}

/// Cancel pending jobs in the sync queue.
pub fn cancel_sync_queue() {
    let store = BLOSSOM_SYNC_QUEUE.resolve();
    *store.cancelled().write() = true;
    store.jobs().write().retain(|j| {
        !matches!(j.status, BlossomSyncJobStatus::Queued)
    });
}

/// Clear completed/failed jobs from the floating progress pill.
pub fn clear_finished_sync_jobs() {
    let store = BLOSSOM_SYNC_QUEUE.resolve();
    store.jobs().write().retain(|j| {
        matches!(
            j.status,
            BlossomSyncJobStatus::Queued | BlossomSyncJobStatus::Running
        )
    });
}

/// Enqueue mirroring one blob to one specific missing server.
pub fn enqueue_mirror_blob(item: MediaItem, target_server: String) {
    if item.is_encrypted {
        return;
    }
    let trimmed = target_server.trim_end_matches('/').to_string();
    let job_id = format!("{}|{}", item.sha256, trimmed);
    let label = format!(
        "{} → {}",
        &item.sha256[..8.min(item.sha256.len())],
        trimmed.trim_start_matches("https://")
    );
    let store = BLOSSOM_SYNC_QUEUE.resolve();
    {
        let mut jobs_store = store.jobs();
        let mut jobs = jobs_store.write();
        if jobs.iter().any(|j| {
            j.id == job_id
                && matches!(
                    j.status,
                    BlossomSyncJobStatus::Queued | BlossomSyncJobStatus::Running
                )
        }) {
            return;
        }
        jobs.push(BlossomSyncJob {
            id: job_id,
            sha256: item.sha256,
            target_server: trimmed,
            label,
            status: BlossomSyncJobStatus::Queued,
        });
    }
    *store.cancelled().write() = false;
    kick_worker();
}

/// Enqueue mirroring for EVERY blob that is missing from one or more configured servers.
pub fn enqueue_sync_all_gaps() -> usize {
    let servers = get_servers();
    if servers.len() <= 1 {
        return 0;
    }
    let items = MEDIA_ITEMS.peek().clone();
    let mut queued = 0usize;
    for item in items {
        if item.is_encrypted || is_fully_mirrored(&item) {
            continue;
        }
        for srv in &servers {
            let trimmed = srv.trim_end_matches('/');
            let present = item.presence.iter().any(|p| {
                p.server.eq_ignore_ascii_case(trimmed)
                    && matches!(p.state, BlobPresenceState::Present { .. })
            });
            if !present {
                enqueue_mirror_blob(item.clone(), trimmed.to_string());
                queued += 1;
            }
        }
    }
    queued
}

/// Enqueue mirroring for every blob carrying a BUD-01 advisory `Sunset` header
/// to all other configured servers where it is not yet hosted.
pub fn enqueue_mirror_expiring() -> usize {
    let servers = get_servers();
    if servers.len() <= 1 {
        return 0;
    }
    let items = MEDIA_ITEMS.peek().clone();
    let mut queued = 0usize;
    for item in items {
        if item.is_encrypted || !item.has_sunset() {
            continue;
        }
        for srv in &servers {
            let trimmed = srv.trim_end_matches('/');
            let present = item.presence.iter().any(|p| {
                p.server.eq_ignore_ascii_case(trimmed)
                    && matches!(p.state, BlobPresenceState::Present { .. })
            });
            if !present {
                enqueue_mirror_blob(item.clone(), trimmed.to_string());
                queued += 1;
            }
        }
    }
    queued
}

/// Enqueue mirroring for an HLS `.m3u8` playlist AND every relative `<sha256>`
/// variant/segment referenced inside it that exists in the user's inventory.
pub fn enqueue_mirror_hls_bundle(playlist: &MediaItem, target_server: &str) -> usize {
    let mut queued = 0usize;
    let items = MEDIA_ITEMS.peek().clone();
    for seg_hash in &playlist.hls_segments {
        if let Some(seg) = items
            .iter()
            .find(|i| i.sha256.eq_ignore_ascii_case(seg_hash))
        {
            enqueue_mirror_blob(seg.clone(), target_server.to_string());
            queued += 1;
        }
    }
    enqueue_mirror_blob(playlist.clone(), target_server.to_string());
    queued + 1
}

fn kick_worker() {
    let store = BLOSSOM_SYNC_QUEUE.resolve();
    if *store.running().peek() {
        return;
    }
    *store.running().write() = true;
    let session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("blossom_sync_queue_worker", async move {
        loop {
            if !auth_store::session_current(session_gen) {
                break;
            }
            let store = BLOSSOM_SYNC_QUEUE.resolve();
            if *store.cancelled().peek() {
                break;
            }
            let next_job = {
                let mut jobs_store = store.jobs();
                let mut jobs = jobs_store.write();
                if let Some(job) = jobs
                    .iter_mut()
                    .find(|j| matches!(j.status, BlossomSyncJobStatus::Queued))
                {
                    job.status = BlossomSyncJobStatus::Running;
                    Some(job.clone())
                } else {
                    None
                }
            };
            let Some(job) = next_job else {
                break;
            };
            let item_opt = MEDIA_ITEMS
                .peek()
                .iter()
                .find(|i| i.sha256.eq_ignore_ascii_case(&job.sha256))
                .cloned();
            let outcome = match item_opt {
                Some(item) => mirror_file_to_server(&item, &job.target_server)
                    .await
                    .map(|_| ()),
                None => Err("Blob no longer in inventory".to_string()),
            };
            if !auth_store::session_current(session_gen) {
                break;
            }
            let mut jobs_store = store.jobs();
            let mut jobs = jobs_store.write();
            if let Some(slot) = jobs.iter_mut().find(|j| j.id == job.id) {
                slot.status = match outcome {
                    Ok(()) => BlossomSyncJobStatus::Done,
                    Err(e) => BlossomSyncJobStatus::Failed(e),
                };
            }
        }
        BLOSSOM_SYNC_QUEUE.resolve().running().set(false);
    });
}
