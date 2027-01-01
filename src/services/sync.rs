use crate::platform::{storage, timer, timestamp};
use crate::stores::settings_store;
use crate::stores::{
    auth_store, nostr_client, relay,
    ui::sync_store::{self, SyncPhase, SyncProgressState, SyncTarget},
};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostrblue_protocol::CompactSortExt;
use nostr_sdk::client::Client;
use nostr_sdk::prelude::{
    Event, Filter, Kind, PublicKey, RelayCapabilities, RelayUrl, Timestamp,
};
use nostr_sdk::relay::{
    Relay, RelayStatus as PoolRelayStatus, SyncDirection, SyncOptions, SyncProgress,
};
use serde::{Deserialize, Serialize};

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const FOLLOWING_SYNC_WINDOW_SECS: u64 = 86_400;
const EXTENDED_SYNC_WINDOW_SECS: u64 = 30 * 24 * 60 * 60;
const SYNC_IDLE_WATCHDOG: Duration = Duration::from_secs(60);
const SYNC_INITIAL_TIMEOUT: Duration = Duration::from_secs(5);
const USER_RELAY_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const USER_SYNC_DIRECTION_STORAGE_KEY: &str = "nostr_blue_user_sync_direction_v1";

static SYNC_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);
static MANUAL_SYNC_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Sync direction applied to user-authored NIP-77 targets (`RelayList`,
/// `OwnIdentity`, `OwnContent`). Third-party targets (`FollowingFeed`,
/// `FollowedProfiles`, `Notifications`) are always locked to `Down`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserSyncDirection {
    #[default]
    Down,
    Both,
    Up,
}

impl UserSyncDirection {
    pub fn to_sdk_direction(self) -> SyncDirection {
        match self {
            Self::Down => SyncDirection::Down,
            Self::Both => SyncDirection::Both,
            Self::Up => SyncDirection::Up,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Both => "both",
            Self::Up => "up",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "both" => Self::Both,
            "up" => Self::Up,
            _ => Self::Down,
        }
    }
}

fn load_user_sync_direction() -> UserSyncDirection {
    storage::get::<UserSyncDirection>(USER_SYNC_DIRECTION_STORAGE_KEY).unwrap_or_default()
}

/// Device-level preference for NIP-77 sync direction on user-authored targets.
pub static USER_SYNC_DIRECTION: GlobalSignal<UserSyncDirection> =
    Signal::global(load_user_sync_direction);

/// Update the persisted user-authored sync direction and notify the sync loop.
pub fn set_user_sync_direction(direction: UserSyncDirection) {
    *USER_SYNC_DIRECTION.write() = direction;
    let _ = storage::set(USER_SYNC_DIRECTION_STORAGE_KEY, &direction);
    SYNC_NOTIFY.notify_one();
}

/// Request an immediate background Negentropy sync cycle (used by Settings → Sync Now).
pub fn trigger_manual_sync() {
    MANUAL_SYNC_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
    SYNC_NOTIFY.notify_one();
}

/// RAII guard that temporarily grants `RelayCapabilities::GOSSIP` on pool relays
/// that need BOTH `can_read()` and `can_write()` for NIP-77 `Up`/`Both` sync
/// (for example `WRITE`-only NIP-65 outbox relays), restoring original
/// capabilities on drop without touching global `READ` broadcast routing.
struct SyncCapabilityGuard {
    granted_gossip: Vec<Relay>,
}

impl SyncCapabilityGuard {
    fn new(granted_gossip: Vec<Relay>) -> Self {
        Self { granted_gossip }
    }
}

impl Drop for SyncCapabilityGuard {
    fn drop(&mut self) {
        for relay in &self.granted_gossip {
            relay.capabilities().remove(RelayCapabilities::GOSSIP);
        }
    }
}

/// RAII guard that temporarily allowlists a validated loopback local relay in
/// `admission_policy`'s `LOCAL_RELAYS_MIRROR` so `NostrBlueAdmissionPolicy`
/// admits a user-initiated local relay sync even if the relay isn't permanently
/// saved in `LOCAL_RELAYS`.
struct TempLocalRelayAllowGuard {
    restore_needed: bool,
}

impl TempLocalRelayAllowGuard {
    fn allow_temporarily(url_str: &str) -> Self {
        if crate::services::admission_policy::is_configured_local_relay(url_str) {
            return Self {
                restore_needed: false,
            };
        }
        let mut relays = if dioxus::core::Runtime::try_current().is_some() {
            relay::LOCAL_RELAYS.peek().clone()
        } else {
            Vec::new()
        };
        relays.push(url_str.to_string());
        crate::services::admission_policy::set_local_relays_mirror(&relays);
        Self {
            restore_needed: true,
        }
    }
}

impl Drop for TempLocalRelayAllowGuard {
    fn drop(&mut self) {
        if !self.restore_needed {
            return;
        }
        let restored = if dioxus::core::Runtime::try_current().is_some() {
            relay::LOCAL_RELAYS.peek().clone()
        } else {
            Vec::new()
        };
        crate::services::admission_policy::set_local_relays_mirror(&restored);
    }
}

pub fn use_sync_service() {
    // Event-driven wake: whenever any readiness, auth, connection, or settings
    // signal changes, poke SYNC_NOTIFY instead of waking every 1 second.
    use_effect(move || {
        let _ = *nostr_client::CLIENT_INITIALIZED.read();
        let _ = auth_store::AUTH_STATE.read().is_authenticated;
        let _ = *relay::RELAY_CONNECTED.read();
        let _ = *nostr_client::HAS_SIGNER.read();
        let _ = *relay::USER_RELAYS_APPLIED.read();
        let _ = *USER_SYNC_DIRECTION.read();
        {
            use crate::stores::settings_store::AppSettingsStoreExt;
            let _ = *settings_store::SETTINGS
                .resolve()
                .enable_negentropy_sync()
                .read();
            let _ = *settings_store::SETTINGS
                .resolve()
                .negentropy_sync_interval_minutes()
                .read();
        }
        SYNC_NOTIFY.notify_one();
    });

    use_future(move || async move {
        use futures::FutureExt;
        let mut last_connected = false;
        let mut startup_attempted_for_pubkey: Option<String> = None;
        let mut next_due_at: Option<u64> = None;

        loop {
            let now = timestamp::now_secs();
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.peek();
            let is_authenticated = auth_store::is_authenticated();
            let connected = *relay::RELAY_CONNECTED.peek();
            let current_pubkey = auth_store::get_pubkey();
            let settings = settings_store::SETTINGS.peek().clone();

            let trigger = if !client_initialized {
                startup_attempted_for_pubkey = None;
                next_due_at = None;
                set_waiting_state("Waiting for client initialization", None);
                None
            } else if !is_authenticated || current_pubkey.is_none() {
                startup_attempted_for_pubkey = None;
                next_due_at = None;
                set_waiting_state("Login required for sync", None);
                None
            } else if !settings.enable_negentropy_sync {
                next_due_at = None;
                set_waiting_state("Disabled in settings", None);
                None
            } else if crate::stores::ui::online_status::is_background_paused() {
                set_waiting_state("Paused in background", next_due_at);
                None
            } else if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
                // Signer + relay readiness gate: `is_authenticated` reads localStorage
                // and `RELAY_CONNECTED` flips on the first bootstrap relay before NIP-65 lands.
                set_waiting_state("Waiting for signer and user relays", next_due_at);
                None
            } else if !connected {
                set_waiting_state("Waiting for relay connection", next_due_at);
                None
            } else if MANUAL_SYNC_REQUESTED.swap(false, std::sync::atomic::Ordering::AcqRel) {
                Some("manual")
            } else if startup_attempted_for_pubkey.as_ref() != current_pubkey.as_ref() {
                startup_attempted_for_pubkey = current_pubkey.clone();
                Some("startup")
            } else if !last_connected && connected {
                Some("reconnect")
            } else if next_due_at.map(|due| now >= due).unwrap_or(true) {
                Some("interval")
            } else {
                let mut next = sync_store::SYNC_SERVICE_STATE.peek().clone();
                if apply_between_syncs_tick(&mut next, next_due_at) {
                    *sync_store::SYNC_SERVICE_STATE.write() = next;
                }
                None
            };

            if let Some(reason) = trigger {
                match run_sync_cycle(reason, settings.negentropy_sync_interval_minutes).await {
                    Ok(next_due) => next_due_at = Some(next_due),
                    Err(e) => {
                        log::warn!("Negentropy sync cycle failed: {}", e);
                        next_due_at = Some(
                            timestamp::now_secs()
                                + u64::from(settings.negentropy_sync_interval_minutes.max(1)) * 60,
                        );
                    }
                }
            }

            last_connected = connected;
            let wait_duration = match next_due_at {
                Some(due) => {
                    let remaining = due.saturating_sub(timestamp::now_secs()).max(1);
                    Duration::from_secs(remaining).min(SYNC_IDLE_WATCHDOG)
                }
                None => SYNC_IDLE_WATCHDOG,
            };
            let notified = SYNC_NOTIFY.notified().fuse();
            let sleep_fut = timer::sleep(wait_duration).fuse();
            futures::pin_mut!(notified, sleep_fut);
            futures::select! {
                _ = notified => {}
                _ = sleep_fut => {}
            }
        }
    });
}

async fn run_sync_cycle(trigger: &str, interval_minutes: u32) -> Result<u64, String> {
    let generation = crate::stores::auth_store::session_generation();
    let started_at = timestamp::now_secs();
    let user_direction = (*USER_SYNC_DIRECTION.peek()).to_sdk_direction();
    {
        let mut state = sync_store::SYNC_SERVICE_STATE.write();
        state.phase = SyncPhase::Running;
        state.active_target = None;
        state.progress = None;
        state.waiting_reason = Some(format!("Triggered by {}", trigger));
        state.last_started_at = Some(started_at);
        state.last_finished_at = None;
        state.last_error = None;
        state.next_scheduled_at = None;
    }

    let result: Result<(), String> = async {
        relay::wait_for_user_relays(USER_RELAY_WAIT_TIMEOUT, "negentropy sync").await;
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }
        // Re-read client AFTER waiting for user relays so a login/proxy rebuild
        // during the wait cannot leave us syncing on a shut-down client.
        let client = nostr_client::get_client().ok_or("Client not initialized")?;
        let read_relays = resolve_read_sync_relays(&client).await.unwrap_or_default();
        let (write_relays, _write_cap_guard) =
            if matches!(user_direction, SyncDirection::Up | SyncDirection::Both) {
                resolve_write_sync_relays(&client).await
            } else {
                (Vec::new(), SyncCapabilityGuard::new(Vec::new()))
            };

        if read_relays.is_empty() && write_relays.is_empty() {
            return Err("No connected NIP-77 capable relays available for sync".to_string());
        }
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }

        let mut errors: Vec<String> = Vec::new();
        let mut any_success = false;

        let authors = load_following_authors().await.unwrap_or_else(|e| {
            log::warn!("NIP-77 sync: failed to load following authors: {e}");
            Vec::new()
        });
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }
        if authors.is_empty() || read_relays.is_empty() {
            mark_target_skipped(SyncTarget::FollowingFeed);
        } else {
            // Third-party feed target is ALWAYS strictly `SyncDirection::Down`.
            const SYNC_AUTHOR_CHUNK_SIZE: usize = 150;
            let mut chunk_ok = false;
            let mut last_chunk_err: Option<String> = None;
            for chunk in authors.chunks(SYNC_AUTHOR_CHUNK_SIZE) {
                let filter = build_following_sync_filter(chunk.to_vec());
                match run_sync_target(
                    client.clone(),
                    &read_relays,
                    &[],
                    SyncTarget::FollowingFeed,
                    filter,
                    SyncDirection::Down,
                    None,
                    "following feed",
                    generation,
                )
                .await
                {
                    Ok(()) => chunk_ok = true,
                    Err(e) => {
                        log::warn!("NIP-77 sync following chunk failed: {e}");
                        last_chunk_err = Some(e);
                    }
                }
                if !crate::stores::auth_store::session_current(generation) {
                    return Err("Session changed during sync".to_string());
                }
            }
            if chunk_ok {
                any_success = true;
            } else if let Some(e) = last_chunk_err {
                errors.push(e);
            }
        }
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }

        let pubkey = current_pubkey()?;

        // User-authored targets run cross-platform (Web SQLite/IndexedDB + Native NDB)
        // honoring the user's chosen `user_direction` with strict author & NIP-70 guards.
        let relay_list_filter = Filter::new().author(pubkey).kind(Kind::RelayList);
        match run_sync_target(
            client.clone(),
            &read_relays,
            &write_relays,
            SyncTarget::RelayList,
            relay_list_filter,
            user_direction,
            Some(pubkey),
            "relay list",
            generation,
        )
        .await
        {
            Ok(()) => any_success = true,
            Err(e) => {
                log::warn!("NIP-77 sync target failed: {e}");
                errors.push(e);
            }
        }
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }

        let window_since =
            Timestamp::from_secs(timestamp::now_secs().saturating_sub(EXTENDED_SYNC_WINDOW_SECS));

        // Own identity & critical replaceable lists (excluding Kind::RelayList synced above).
        let identity_filter = Filter::new().author(pubkey).kinds(vec![
            Kind::Metadata,
            Kind::ContactList,
            Kind::MuteList,
            Kind::PinList,
            Kind::Bookmarks,
            Kind::InboxRelays,
            Kind::BlossomServerList,
            Kind::Reporting,
        ]);
        match run_sync_target(
            client.clone(),
            &read_relays,
            &write_relays,
            SyncTarget::OwnIdentity,
            identity_filter,
            user_direction,
            Some(pubkey),
            "own identity",
            generation,
        )
        .await
        {
            Ok(()) => any_success = true,
            Err(e) => {
                log::warn!("NIP-77 sync target failed: {e}");
                errors.push(e);
            }
        }
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }

        let own_content_filter = Filter::new()
            .author(pubkey)
            .kinds(vec![
                Kind::TextNote,
                Kind::Repost,
                Kind::GenericRepost,
                Kind::Reaction,
                Kind::Custom(20),
                Kind::LongFormTextNote,
                Kind::Custom(1010),
            ])
            .since(window_since);
        match run_sync_target(
            client.clone(),
            &read_relays,
            &write_relays,
            SyncTarget::OwnContent,
            own_content_filter,
            user_direction,
            Some(pubkey),
            "own content",
            generation,
        )
        .await
        {
            Ok(()) => any_success = true,
            Err(e) => {
                log::warn!("NIP-77 sync target failed: {e}");
                errors.push(e);
            }
        }
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Session changed during sync".to_string());
        }

        // Native-only broader third-party targets (always strictly `Down`).
        #[cfg(feature = "native")]
        {
            if !authors.is_empty() && !read_relays.is_empty() {
                const PROFILE_AUTHOR_CHUNK_SIZE: usize = 150;
                let mut prof_ok = false;
                let mut last_prof_err: Option<String> = None;
                for chunk in authors.chunks(PROFILE_AUTHOR_CHUNK_SIZE) {
                    let profile_filter = Filter::new()
                        .authors(chunk.to_vec())
                        .kind(Kind::Metadata);
                    match run_sync_target(
                        client.clone(),
                        &read_relays,
                        &[],
                        SyncTarget::FollowedProfiles,
                        profile_filter,
                        SyncDirection::Down,
                        None,
                        "followed profiles",
                        generation,
                    )
                    .await
                    {
                        Ok(()) => prof_ok = true,
                        Err(e) => {
                            log::warn!("NIP-77 sync profile chunk failed: {e}");
                            last_prof_err = Some(e);
                        }
                    }
                    if !crate::stores::auth_store::session_current(generation) {
                        return Err("Session changed during sync".to_string());
                    }
                }
                if prof_ok {
                    any_success = true;
                } else if let Some(e) = last_prof_err {
                    errors.push(e);
                }
            }

            if !read_relays.is_empty() {
                let notification_filter = Filter::new()
                    .pubkey(pubkey)
                    .kinds(vec![
                        Kind::TextNote,
                        Kind::Repost,
                        Kind::GenericRepost,
                        Kind::Reaction,
                        Kind::ZapReceipt,
                    ])
                    .since(window_since);
                match run_sync_target(
                    client.clone(),
                    &read_relays,
                    &[],
                    SyncTarget::Notifications,
                    notification_filter,
                    SyncDirection::Down,
                    None,
                    "notifications",
                    generation,
                )
                .await
                {
                    Ok(()) => any_success = true,
                    Err(e) => {
                        log::warn!("NIP-77 sync target failed: {e}");
                        errors.push(e);
                    }
                }
            }
        }

        if any_success {
            Ok(())
        } else if !errors.is_empty() {
            Err(errors.join("; "))
        } else {
            Err("No NIP-77 sync targets succeeded".to_string())
        }
    }
    .await;

    let finished_at = timestamp::now_secs();
    let next_due_at = finished_at + u64::from(interval_minutes.max(1)) * 60;

    if !crate::stores::auth_store::session_current(generation) {
        return Ok(next_due_at);
    }

    match result {
        Ok(()) => {
            let mut state = sync_store::SYNC_SERVICE_STATE.write();
            state.phase = SyncPhase::Succeeded;
            state.active_target = None;
            state.progress = None;
            state.waiting_reason = Some("Waiting for next scheduled sync".to_string());
            state.last_finished_at = Some(finished_at);
            state.last_success_at = Some(finished_at);
            state.next_scheduled_at = Some(next_due_at);
            Ok(next_due_at)
        }
        Err(error) => {
            let mut state = sync_store::SYNC_SERVICE_STATE.write();
            state.phase = SyncPhase::Failed;
            state.active_target = None;
            state.progress = None;
            state.waiting_reason = Some("Waiting for next scheduled sync".to_string());
            state.last_finished_at = Some(finished_at);
            state.last_error = Some(error.clone());
            state.next_scheduled_at = Some(next_due_at);
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_sync_target(
    client: Arc<Client>,
    read_relays: &[RelayUrl],
    write_relays: &[RelayUrl],
    target: SyncTarget,
    filter: Filter,
    direction: SyncDirection,
    upload_author_guard: Option<PublicKey>,
    label: &str,
    generation: u64,
) -> Result<(), String> {
    if !crate::stores::auth_store::session_current(generation) {
        return Err("Session changed before sync target".to_string());
    }
    let started_at = timestamp::now_secs();
    {
        let mut state = sync_store::SYNC_SERVICE_STATE.write();
        state.active_target = Some(target);
        state.progress = Some(SyncProgressState::default());
        state.waiting_reason = Some(format!("Syncing {}", label));
        let stats = state.target_stats_mut(target);
        stats.last_started_at = Some(started_at);
        stats.last_finished_at = None;
    }

    let (progress_tx, mut progress_rx) = SyncProgress::channel();
    spawn(async move {
        while progress_rx.changed().await.is_ok() {
            if !crate::stores::auth_store::session_current(generation) {
                break;
            }
            let progress = *progress_rx.borrow_and_update();
            let mut state = sync_store::SYNC_SERVICE_STATE.write();
            if state.phase != SyncPhase::Running || state.active_target != Some(target) {
                continue;
            }
            state.progress = Some(SyncProgressState {
                current: progress.current,
                total: progress.total,
            });
        }
    });

    let active_read: Vec<RelayUrl> = read_relays
        .iter()
        .filter(|u| !crate::stores::relay::nip11_info::is_nip77_unsupported(u.as_str()))
        .cloned()
        .collect();
    let active_write: Vec<RelayUrl> = write_relays
        .iter()
        .filter(|u| !crate::stores::relay::nip11_info::is_nip77_unsupported(u.as_str()))
        .cloned()
        .collect();

    let mut combined = nostr_client::DedupedSyncReport::default();

    // Split `Both` into Phase 1 `Down` (on read relays) + Phase 2 `Up` (on write relays
    // with strict author + NIP-70 guards). This respects disjoint NIP-65 read/write sets,
    // prevents uploading to READ-only relays, and avoids re-downloading NIP-70 events.
    let do_down = matches!(direction, SyncDirection::Down | SyncDirection::Both);
    let do_up = matches!(direction, SyncDirection::Up | SyncDirection::Both);

    if do_down && !active_read.is_empty() {
        let down_opts = SyncOptions::new()
            .direction(SyncDirection::Down)
            .initial_timeout(SYNC_INITIAL_TIMEOUT)
            .progress(progress_tx.clone());
        let down_report = nostr_client::sync_filter_with_relays_with_direction(
            &client,
            filter.clone(),
            active_read,
            SyncDirection::Down,
            None,
            down_opts,
            4,
        )
        .await
        .map_err(|e| format!("{} down-sync failed: {}", label, e))?;
        merge_sync_reports(&mut combined, down_report);
    }

    if !crate::stores::auth_store::session_current(generation) {
        return Err("Session changed during sync target".to_string());
    }

    if do_up && !active_write.is_empty() {
        let up_opts = SyncOptions::new()
            .direction(SyncDirection::Up)
            .initial_timeout(SYNC_INITIAL_TIMEOUT)
            .progress(progress_tx);
        let up_report = nostr_client::sync_filter_with_relays_with_direction(
            &client,
            filter,
            active_write,
            SyncDirection::Up,
            upload_author_guard,
            up_opts,
            4,
        )
        .await
        .map_err(|e| format!("{} up-sync failed: {}", label, e))?;
        merge_sync_reports(&mut combined, up_report);
    }

    if combined.succeeded == 0 && combined.failed.is_empty() {
        return Err(format!(
            "{} sync skipped: no NIP-77 capable relays available for direction",
            label
        ));
    }

    if !crate::stores::auth_store::session_current(generation) {
        return Err("Session changed during sync target".to_string());
    }

    // Negative-cache relays that explicitly rejected NIP-77 negentropy so
    // subsequent targets/cycles skip them until the TTL expires.
    for (failed_url, err_msg) in &combined.failed {
        if is_nip77_unsupported_error(err_msg) {
            crate::stores::relay::nip11_info::mark_nip77_unsupported(failed_url.as_str());
        }
    }

    if combined.succeeded == 0 {
        let detail = combined
            .failed
            .first()
            .map(|(u, e)| format!("{u}: {e}"))
            .unwrap_or_else(|| "all target relays failed".to_string());
        return Err(format!("{} sync failed on all relays ({})", label, detail));
    }

    if combined.received > 0 {
        crate::stores::event_cache::INGEST_NOTIFY.notify_one();
    }

    let finished_at = timestamp::now_secs();
    {
        let mut state = sync_store::SYNC_SERVICE_STATE.write();
        state.progress = None;
        let stats = state.target_stats_mut(target);
        stats.last_finished_at = Some(finished_at);
        stats.last_success_at = Some(finished_at);
        stats.local_count = combined.local;
        stats.remote_count = combined.remote;
        stats.sent_count = combined.sent;
        stats.received_count = combined.received;
        stats.send_failure_count = combined.send_failures;
    }

    Ok(())
}

fn merge_sync_reports(
    acc: &mut nostr_client::DedupedSyncReport,
    part: nostr_client::DedupedSyncReport,
) {
    acc.local = acc.local.max(part.local);
    acc.remote = acc.remote.max(part.remote);
    acc.received += part.received;
    acc.sent += part.sent;
    acc.send_failures += part.send_failures;
    acc.succeeded += part.succeeded;
    acc.failed.extend(part.failed);
}

fn is_nip77_unsupported_error(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("negentropy")
        || lower.contains("unsupported")
        || lower.contains("not supported")
        || lower.contains("neg-err")
        || lower.contains("unknown message")
}

/// Select connected READ-capable relays eligible for NIP-77 `Down` sync.
async fn resolve_read_sync_relays(client: &Arc<Client>) -> Result<Vec<RelayUrl>, String> {
    relay::ensure_relays_ready(client).await;
    let relays = client.relays().await;
    // Exclude DISCOVERY-only indexer relays which do not serve subscribe/sync.
    let connected_urls: Vec<RelayUrl> = relays
        .iter()
        .filter(|(url, relay)| {
            relay.status() == PoolRelayStatus::Connected
                && relay.capabilities().has_read()
                && !crate::stores::relay::nip11_info::is_nip77_unsupported(url.as_str())
                && crate::stores::relay::nip11_info::advertises_nip(url.as_str(), 77) != Some(false)
        })
        .filter_map(|(url, _)| RelayUrl::parse(url.as_str()).ok())
        .collect();

    if connected_urls.is_empty() {
        return Err("No connected READ relays available for negentropy sync".to_string());
    }

    let preferred_read_relays: HashSet<String> = relay::get_read_relays()
        .into_iter()
        .map(|u| crate::utils::relay::normalize_known_relay_url(&u))
        .collect();
    if preferred_read_relays.is_empty() {
        return Ok(connected_urls);
    }

    let preferred: Vec<RelayUrl> = connected_urls
        .iter()
        .filter(|url| {
            let norm = crate::utils::relay::normalize_known_relay_url(url.as_str());
            preferred_read_relays.contains(&norm)
        })
        .cloned()
        .collect();

    if preferred.is_empty() {
        Ok(connected_urls)
    } else {
        Ok(preferred)
    }
}

/// Select connected WRITE relays eligible for NIP-77 `Up` sync, granting
/// temporary `GOSSIP` capability on `WRITE`-only relays so `Relay::sync`'s
/// `can_read()` preflight and `upload_neg_events`'s `can_write()` both succeed
/// without ever uploading to `READ`-only relays.
async fn resolve_write_sync_relays(client: &Arc<Client>) -> (Vec<RelayUrl>, SyncCapabilityGuard) {
    let preferred_write_relays: HashSet<String> = relay::get_write_relays()
        .into_iter()
        .map(|u| crate::utils::relay::normalize_known_relay_url(&u))
        .collect();
    if preferred_write_relays.is_empty() {
        return (Vec::new(), SyncCapabilityGuard::new(Vec::new()));
    }

    let pool_relays = client.relays().all().await;
    let mut urls = Vec::new();
    let mut granted_gossip = Vec::new();

    for (url, relay_handle) in pool_relays {
        if relay_handle.status() != PoolRelayStatus::Connected {
            continue;
        }
        let norm = crate::utils::relay::normalize_known_relay_url(url.as_str());
        if !preferred_write_relays.contains(&norm) {
            continue;
        }
        let caps = relay_handle.capabilities();
        // Never upload to READ-only relays.
        if !caps.can_write() {
            continue;
        }
        if crate::stores::relay::nip11_info::is_nip77_unsupported(url.as_str())
            || crate::stores::relay::nip11_info::advertises_nip(url.as_str(), 77) == Some(false)
        {
            continue;
        }
        if !caps.can_read() && !caps.has_gossip() {
            caps.add(RelayCapabilities::GOSSIP);
            granted_gossip.push(relay_handle.clone());
        }
        urls.push(url);
    }

    (urls, SyncCapabilityGuard::new(granted_gossip))
}

// ─── Relay Move (A → B) ─────────────────────────────────────────────────────

/// Outcome of a user-initiated Relay Move (pull from Relay A → push to Relay B).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayMoveReport {
    pub source_url: String,
    pub dest_url: String,
    pub pulled_via_nip77: bool,
    pub pushed_via_nip77: bool,
    pub pulled_count: usize,
    pub total_local_eligible: usize,
    pub skipped_protected: usize,
    pub uploaded_count: usize,
    pub failed_count: usize,
    pub notes: Vec<String>,
}

/// Move all authored events for the signed-in user from `source_raw` (Relay A)
/// to `dest_raw` (Relay B):
/// - Phase 1: Pull from Relay A via NIP-77 `Down` (falling back to paginated
///   targeted `REQ` if Relay A lacks NIP-77).
/// - Phase 2: Push local authored events (strictly `!ev.is_protected()` and
///   `ev.pubkey == user_pk`) to Relay B via NIP-77 `Up` (falling back to
///   batched `send_presigned_events_to_pool_relay` if Relay B lacks NIP-77).
pub async fn move_events_between_relays(
    source_raw: &str,
    dest_raw: &str,
) -> Result<RelayMoveReport, String> {
    let pubkey = current_pubkey()?;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    let src_upgraded = crate::utils::relay::upgrade_to_secure_relay_url(source_raw.trim());
    let dst_upgraded = crate::utils::relay::upgrade_to_secure_relay_url(dest_raw.trim());
    if !relay::coverage::is_connectable_relay_url(&src_upgraded) {
        return Err(format!("Source relay URL is invalid or blocked: {source_raw}"));
    }
    if !relay::coverage::is_connectable_relay_url(&dst_upgraded) {
        return Err(format!(
            "Destination relay URL is invalid or blocked: {dest_raw}"
        ));
    }
    let src_url = RelayUrl::parse(&src_upgraded).map_err(|e| format!("Invalid source URL: {e}"))?;
    let dst_url =
        RelayUrl::parse(&dst_upgraded).map_err(|e| format!("Invalid destination URL: {e}"))?;
    if crate::utils::relay::normalize_known_relay_url(src_url.as_str())
        == crate::utils::relay::normalize_known_relay_url(dst_url.as_str())
    {
        return Err("Source and destination relays must be different".to_string());
    }

    let mut report = RelayMoveReport {
        source_url: src_url.to_string(),
        dest_url: dst_url.to_string(),
        ..Default::default()
    };

    let author_filter = Filter::new().author(pubkey);

    // ── Phase 1: Pull from Source Relay A ──
    let src_guard = relay::coverage::connect_ephemeral_relays_guarded(
        &client,
        &[src_url.to_string()],
    )
    .await;
    if src_guard.connected.is_empty() {
        src_guard.cleanup().await;
        return Err(format!("Could not connect to source relay {src_url}"));
    }

    let down_opts = SyncOptions::new()
        .direction(SyncDirection::Down)
        .initial_timeout(SYNC_INITIAL_TIMEOUT)
        .idle_timeout(Duration::from_secs(12));
    let down_res = nostr_client::sync_filter_with_relays_with_direction(
        &client,
        author_filter.clone(),
        vec![src_url.clone()],
        SyncDirection::Down,
        None,
        down_opts,
        1,
    )
    .await;

    match down_res {
        Ok(r) if r.succeeded > 0 => {
            report.pulled_via_nip77 = true;
            report.pulled_count = r.received;
        }
        _ => {
            // Paginated targeted REQ fallback when Relay A does not support NIP-77.
            report.notes.push(
                "Source relay did not support NIP-77; pulled via paginated REQ fallback."
                    .to_string(),
            );
            let mut cursor_until: Option<Timestamp> = None;
            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
            const MAX_PAGES: usize = 6;
            const PAGE_LIMIT: usize = 500;
            for _ in 0..MAX_PAGES {
                let mut page_filter = Filter::new().author(pubkey).limit(PAGE_LIMIT);
                if let Some(until) = cursor_until {
                    page_filter = page_filter.until(until);
                }
                let page_events = nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Targeted(vec![(src_url.clone(), vec![page_filter])]),
                    nostr_client::FetchProfile::Slow,
                )
                .await
                .unwrap_or_default();
                if page_events.is_empty() {
                    break;
                }
                let mut oldest: Option<Timestamp> = None;
                let mut new_in_page = 0usize;
                for ev in page_events {
                    if seen_ids.insert(ev.id) {
                        new_in_page += 1;
                    }
                    oldest = Some(match oldest {
                        Some(cur) => cur.min(ev.created_at),
                        None => ev.created_at,
                    });
                }
                if new_in_page == 0 {
                    break;
                }
                let Some(min_ts) = oldest else {
                    break;
                };
                if min_ts.as_secs() == 0 {
                    break;
                }
                cursor_until = Some(Timestamp::from(min_ts.as_secs().saturating_sub(1)));
            }
            report.pulled_count = seen_ids.len();
        }
    }
    src_guard.cleanup().await;

    // ── Phase 2: Push filtered authored events to Destination Relay B ──
    let local_events: Vec<Event> = client
        .database()
        .query(author_filter.clone())
        .await
        .map_err(|e| format!("Failed to read local database events: {e}"))?
        .into_iter()
        .filter(|ev| ev.pubkey == pubkey)
        .collect();

    let mut eligible_events = Vec::with_capacity(local_events.len());
    for ev in local_events {
        if ev.is_protected() {
            report.skipped_protected += 1;
        } else {
            eligible_events.push(ev);
        }
    }
    report.total_local_eligible = eligible_events.len();

    if eligible_events.is_empty() {
        report
            .notes
            .push("No eligible non-protected authored events found to upload.".to_string());
        return Ok(report);
    }

    let dst_guard = relay::coverage::connect_ephemeral_relays_for_write_guarded(
        &client,
        &[dst_url.to_string()],
    )
    .await;
    if dst_guard.connected.is_empty() {
        dst_guard.cleanup().await;
        return Err(format!("Could not connect to destination relay {dst_url}"));
    }

    // Ensure Destination B has both `can_read()` and `can_write()` (`GOSSIP`) for NIP-77 Up.
    let mut granted = Vec::new();
    if let Ok(Some(dst_relay)) = client.relay(&dst_url).await {
        let caps = dst_relay.capabilities();
        if (!caps.can_read() || !caps.can_write()) && !caps.has_gossip() {
            caps.add(RelayCapabilities::GOSSIP);
            granted.push(dst_relay);
        }
    }
    let _cap_guard = SyncCapabilityGuard::new(granted);

    let up_opts = SyncOptions::new()
        .direction(SyncDirection::Up)
        .initial_timeout(SYNC_INITIAL_TIMEOUT)
        .idle_timeout(Duration::from_secs(15));
    let up_res = nostr_client::sync_filter_with_relays_with_direction(
        &client,
        author_filter,
        vec![dst_url.clone()],
        SyncDirection::Up,
        Some(pubkey),
        up_opts,
        1,
    )
    .await;

    match up_res {
        Ok(r) if r.succeeded > 0 => {
            report.pushed_via_nip77 = true;
            report.uploaded_count = r.sent;
            report.failed_count = r.send_failures;
        }
        _ => {
            report.notes.push(
                "Destination relay did not support NIP-77; uploaded via confirmed EVENT batches."
                    .to_string(),
            );
            let (accepted, failed, extra_skipped) =
                nostr_client::send_presigned_events_to_pool_relay(
                    &client,
                    &dst_url,
                    eligible_events,
                    Some(pubkey),
                    Duration::from_secs(6),
                    4,
                )
                .await?;
            report.uploaded_count = accepted;
            report.failed_count = failed;
            report.skipped_protected += extra_skipped;
        }
    }

    drop(_cap_guard);
    dst_guard.cleanup().await;
    Ok(report)
}

// ─── Local Relay Sync ───────────────────────────────────────────────────────

/// Strictly validate a user-initiated loopback local relay URL
/// (`ws://127.0.0.1:...`, `ws://localhost:...`, `ws://[::1]:...`, or `wss://`
/// equivalents). Rejects non-loopback hosts and embedded credentials.
pub fn validate_local_relay_url(raw: &str) -> Result<RelayUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a local relay URL (e.g. ws://127.0.0.1:7777)".to_string());
    }
    let parsed_url = url::Url::parse(trimmed)
        .map_err(|e| format!("Invalid local relay URL: {e}"))?;
    if !matches!(parsed_url.scheme(), "ws" | "wss") {
        return Err("Local relay URL must start with ws:// or wss://".to_string());
    }
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return Err("Local relay URL must not contain embedded credentials".to_string());
    }
    let host = parsed_url
        .host_str()
        .ok_or("Local relay URL is missing a host")?
        .to_ascii_lowercase();
    let is_loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]");
    if !is_loopback {
        return Err(
            "Local Relay Sync only accepts loopback addresses (127.0.0.1, localhost, or [::1])"
                .to_string(),
        );
    }
    RelayUrl::parse(trimmed).map_err(|e| format!("Invalid Nostr relay URL: {e}"))
}

/// Summary of a user-initiated Local Relay Sync run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalRelaySyncReport {
    pub relay_url: String,
    pub used_nip77: bool,
    pub received: usize,
    pub sent: usize,
    pub skipped_protected: usize,
    pub failed: usize,
    pub note: Option<String>,
}

/// Synchronize the signed-in user's events with a loopback local relay
/// (`ws://127.0.0.1:...` / `ws://localhost:...`) using NIP-77 (with fallback
/// to direct targeted `REQ` / confirmed `EVENT` upload if the local relay does
/// not support NIP-77).
pub async fn sync_with_local_relay(
    local_raw: &str,
    direction: SyncDirection,
) -> Result<LocalRelaySyncReport, String> {
    let pubkey = current_pubkey()?;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let relay_url = validate_local_relay_url(local_raw)?;
    let url_str = relay_url.to_string();

    let _allow_guard = TempLocalRelayAllowGuard::allow_temporarily(&url_str);
    let existed_in_pool = client.relay(&relay_url).await.ok().flatten().is_some();

    if !existed_in_pool {
        client
            .add_relay(relay_url.clone())
            .capabilities(RelayCapabilities::GOSSIP)
            .await
            .map_err(|e| format!("Failed to add local relay {url_str}: {e}"))?;
    }

    let relay_handle = client
        .relay(&relay_url)
        .await
        .map_err(|e| format!("Failed to look up local relay {url_str}: {e}"))?
        .ok_or_else(|| format!("Local relay {url_str} was rejected by relay policy"))?;

    let mut granted = Vec::new();
    let caps = relay_handle.capabilities();
    if (!caps.can_read() || !caps.can_write()) && !caps.has_gossip() {
        caps.add(RelayCapabilities::GOSSIP);
        granted.push(relay_handle.clone());
    }
    let cap_guard = SyncCapabilityGuard::new(granted);

    if !relay_handle.status().is_connected()
        && let Err(e) = relay_handle
            .try_connect()
            .timeout(Duration::from_secs(5))
            .await
    {
        drop(cap_guard);
        if !existed_in_pool {
            let _ = client.remove_relay(relay_url.clone()).force().await;
        }
        return Err(format!("Could not connect to local relay {url_str}: {e}"));
    }

    let author_filter = Filter::new().author(pubkey);
    let opts = SyncOptions::new()
        .direction(direction)
        .initial_timeout(SYNC_INITIAL_TIMEOUT)
        .idle_timeout(Duration::from_secs(12));

    let mut report = LocalRelaySyncReport {
        relay_url: url_str.clone(),
        ..Default::default()
    };

    let sync_res = nostr_client::sync_filter_with_relays_with_direction(
        &client,
        author_filter.clone(),
        vec![relay_url.clone()],
        direction,
        Some(pubkey),
        opts,
        1,
    )
    .await;

    match sync_res {
        Ok(r) if r.succeeded > 0 => {
            report.used_nip77 = true;
            report.received = r.received;
            report.sent = r.sent;
            report.failed = r.send_failures;
            if report.received > 0 {
                crate::stores::event_cache::INGEST_NOTIFY.notify_one();
            }
        }
        _ => {
            report.note = Some(
                "Local relay did not support NIP-77; completed via direct REQ/EVENT fallback."
                    .to_string(),
            );
            if matches!(direction, SyncDirection::Down | SyncDirection::Both)
                && let Ok(events) = nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Targeted(vec![(
                        relay_url.clone(),
                        vec![Filter::new().author(pubkey).limit(1000)],
                    )]),
                    nostr_client::FetchProfile::Slow,
                )
                .await
            {
                report.received = events.len();
                if report.received > 0 {
                    crate::stores::event_cache::INGEST_NOTIFY.notify_one();
                }
            }
            if matches!(direction, SyncDirection::Up | SyncDirection::Both) {
                let local_events: Vec<Event> = client
                    .database()
                    .query(author_filter)
                    .await
                    .map_err(|e| format!("Failed to read local DB events: {e}"))?
                    .into_iter()
                    .collect();
                let (accepted, failed, skipped) =
                    nostr_client::send_presigned_events_to_pool_relay(
                        &client,
                        &relay_url,
                        local_events,
                        Some(pubkey),
                        Duration::from_secs(5),
                        4,
                    )
                    .await?;
                report.sent = accepted;
                report.failed = failed;
                report.skipped_protected = skipped;
            }
        }
    }

    drop(cap_guard);
    if !existed_in_pool {
        let _ = client.remove_relay(relay_url).force().await;
    }
    Ok(report)
}

// ─── JSONL Account Backup ───────────────────────────────────────────────────

/// Exported RFC-8259 newline-delimited JSONL archive of the user's authored events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountBackupExport {
    pub filename: String,
    pub event_count: usize,
    pub byte_len: usize,
    pub jsonl: String,
}

/// Format events deterministically as RFC-8259 newline-delimited JSON (`.jsonl`),
/// sorted by `(created_at, id)` ascending.
pub fn format_events_as_jsonl(events: &[Event]) -> Result<String, String> {
    let mut sorted: Vec<&Event> = events.iter().collect();
    sorted.sort_compact_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut out = String::new();
    for ev in sorted {
        let line = serde_json::to_string(ev)
            .map_err(|e| format!("Failed to serialize event {}: {e}", ev.id.to_hex()))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// Stream all locally cached events authored by the signed-in user from
/// `client.database()` into an RFC-8259 `.jsonl` backup ready for download via
/// `platform::download::save_file`.
pub async fn export_account_backup_jsonl() -> Result<AccountBackupExport, String> {
    let pubkey = current_pubkey()?;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let events: Vec<Event> = client
        .database()
        .query(Filter::new().author(pubkey))
        .await
        .map_err(|e| format!("Failed to query local database for backup: {e}"))?
        .into_iter()
        .filter(|ev| ev.pubkey == pubkey)
        .collect();
    let jsonl = format_events_as_jsonl(&events)?;
    let pk_hex = pubkey.to_hex();
    let prefix = &pk_hex[..8.min(pk_hex.len())];
    let filename = format!("nostr-blue-backup-{prefix}-{}.jsonl", timestamp::now_secs());
    let byte_len = jsonl.len();
    Ok(AccountBackupExport {
        filename,
        event_count: events.len(),
        byte_len,
        jsonl,
    })
}

async fn load_following_authors() -> Result<Vec<PublicKey>, String> {
    let pubkey = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let contacts = nostr_client::fetch_contacts(pubkey).await?;

    Ok(contacts
        .into_iter()
        .filter_map(|contact| PublicKey::parse(&contact).ok())
        .collect())
}

fn build_following_sync_filter(authors: Vec<PublicKey>) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::TextNote,
            Kind::Repost,
            Kind::GenericRepost,
            Kind::Comment,
        ])
        .authors(authors)
        .since(Timestamp::from_secs(
            timestamp::now_secs().saturating_sub(FOLLOWING_SYNC_WINDOW_SECS),
        ))
}

fn current_pubkey() -> Result<PublicKey, String> {
    let pubkey = auth_store::get_pubkey().ok_or("No current pubkey")?;
    PublicKey::parse(&pubkey).map_err(|e| format!("Invalid pubkey: {}", e))
}

fn mark_target_skipped(target: SyncTarget) {
    let now = timestamp::now_secs();
    let mut state = sync_store::SYNC_SERVICE_STATE.write();
    let stats = state.target_stats_mut(target);
    stats.last_started_at = Some(now);
    stats.last_finished_at = Some(now);
    stats.last_success_at = Some(now);
    stats.local_count = 0;
    stats.remote_count = 0;
    stats.sent_count = 0;
    stats.received_count = 0;
    stats.send_failure_count = 0;
}

/// Fold one "between syncs" poll tick into `state`: publish the next due
/// time, and move a service that has never run (`Idle`) to `Waiting`.
fn apply_between_syncs_tick(
    state: &mut sync_store::SyncServiceState,
    next_due_at: Option<u64>,
) -> bool {
    let mut changed = false;
    if state.next_scheduled_at != next_due_at {
        state.next_scheduled_at = next_due_at;
        changed = true;
    }
    if matches!(state.phase, SyncPhase::Idle) {
        state.phase = SyncPhase::Waiting;
        state.waiting_reason = Some("Waiting for next scheduled sync".to_string());
        changed = true;
    }
    changed
}

/// Fold one waiting tick into `state` and return whether anything changed.
fn apply_waiting_state(
    state: &mut sync_store::SyncServiceState,
    reason: &str,
    next_due_at: Option<u64>,
) -> bool {
    let mut changed = false;
    if state.phase != SyncPhase::Waiting {
        state.phase = SyncPhase::Waiting;
        changed = true;
    }
    if state.active_target.is_some() {
        state.active_target = None;
        changed = true;
    }
    if state.progress.is_some() {
        state.progress = None;
        changed = true;
    }
    if state.waiting_reason.as_deref() != Some(reason) {
        state.waiting_reason = Some(reason.to_string());
        changed = true;
    }
    if state.next_scheduled_at != next_due_at {
        state.next_scheduled_at = next_due_at;
        changed = true;
    }
    changed
}

fn set_waiting_state(reason: &str, next_due_at: Option<u64>) {
    let mut next = sync_store::SYNC_SERVICE_STATE.peek().clone();
    if apply_waiting_state(&mut next, reason, next_due_at) {
        *sync_store::SYNC_SERVICE_STATE.write() = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[test]
    fn between_syncs_tick_reports_no_change_once_published() {
        let mut state = sync_store::SyncServiceState {
            phase: SyncPhase::Succeeded,
            ..Default::default()
        };
        assert!(
            apply_between_syncs_tick(&mut state, Some(1_000)),
            "the first tick publishes the due time"
        );
        assert_eq!(state.next_scheduled_at, Some(1_000));
        assert!(
            !apply_between_syncs_tick(&mut state, Some(1_000)),
            "a repeated tick with the same due time writes nothing"
        );
        assert_eq!(state.phase, SyncPhase::Succeeded);
    }

    #[test]
    fn between_syncs_tick_moves_idle_to_waiting_once() {
        let mut state = sync_store::SyncServiceState::default();
        assert_eq!(state.phase, SyncPhase::Idle);
        assert!(apply_between_syncs_tick(&mut state, None));
        assert_eq!(state.phase, SyncPhase::Waiting);
        assert_eq!(
            state.waiting_reason.as_deref(),
            Some("Waiting for next scheduled sync")
        );
        assert!(!apply_between_syncs_tick(&mut state, None));
    }

    #[test]
    fn waiting_state_reports_change_only_for_new_values() {
        let mut state = sync_store::SyncServiceState::default();
        assert!(apply_waiting_state(
            &mut state,
            "Waiting for relay connection",
            None
        ));
        assert!(!apply_waiting_state(
            &mut state,
            "Waiting for relay connection",
            None
        ));
        assert!(apply_waiting_state(
            &mut state,
            "Waiting for relay connection",
            Some(5)
        ));
        assert!(apply_waiting_state(
            &mut state,
            "Disabled in settings",
            Some(5)
        ));
        assert!(!apply_waiting_state(
            &mut state,
            "Disabled in settings",
            Some(5)
        ));
        state.active_target = Some(SyncTarget::FollowingFeed);
        state.progress = Some(SyncProgressState {
            current: 1,
            total: 2,
        });
        assert!(apply_waiting_state(
            &mut state,
            "Disabled in settings",
            Some(5)
        ));
        assert!(state.active_target.is_none() && state.progress.is_none());
        assert!(!apply_waiting_state(
            &mut state,
            "Disabled in settings",
            Some(5)
        ));
    }

    #[test]
    fn validate_local_relay_url_allows_only_loopback_ws_without_credentials() {
        assert!(validate_local_relay_url("ws://127.0.0.1:7777").is_ok());
        assert!(validate_local_relay_url("ws://localhost:4869").is_ok());
        assert!(validate_local_relay_url("wss://localhost:8443").is_ok());
        assert!(validate_local_relay_url("ws://[::1]:7777").is_ok());

        assert!(validate_local_relay_url("wss://relay.damus.io").is_err());
        assert!(validate_local_relay_url("ws://192.168.1.50:7777").is_err());
        assert!(validate_local_relay_url("http://127.0.0.1:7777").is_err());
        assert!(validate_local_relay_url("ws://user:pass@127.0.0.1:7777").is_err());
        assert!(validate_local_relay_url("").is_err());
    }

    #[test]
    fn format_events_as_jsonl_produces_deterministic_rfc8259_lines() {
        let keys = Keys::generate();
        let e2 = EventBuilder::new(Kind::TextNote, "second\nwith newline")
            .custom_created_at(Timestamp::from(1_700_000_200))
            .finalize(&keys)
            .unwrap();
        let e1 = EventBuilder::new(Kind::TextNote, "first")
            .custom_created_at(Timestamp::from(1_700_000_100))
            .finalize(&keys)
            .unwrap();

        let jsonl = format_events_as_jsonl(&[e2.clone(), e1.clone()]).expect("format jsonl");
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 2);

        let parsed0: Event = serde_json::from_str(lines[0]).expect("valid json line 0");
        let parsed1: Event = serde_json::from_str(lines[1]).expect("valid json line 1");
        assert_eq!(parsed0.id, e1.id);
        assert_eq!(parsed1.id, e2.id);
        assert_eq!(parsed1.content, "second\nwith newline");
    }

    #[test]
    fn user_sync_direction_round_trips() {
        assert_eq!(UserSyncDirection::from_str_lossy("down"), UserSyncDirection::Down);
        assert_eq!(UserSyncDirection::from_str_lossy("both"), UserSyncDirection::Both);
        assert_eq!(UserSyncDirection::from_str_lossy("up"), UserSyncDirection::Up);
        assert_eq!(UserSyncDirection::Both.to_sdk_direction(), SyncDirection::Both);
        assert_eq!(UserSyncDirection::Up.to_sdk_direction(), SyncDirection::Up);
    }
}
