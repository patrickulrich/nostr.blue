use crate::platform::{timer, timestamp};
use crate::stores::settings_store;
use crate::stores::{
    auth_store, nostr_client, relay,
    ui::sync_store::{self, SyncPhase, SyncProgressState, SyncTarget},
};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr_sdk::relay::{RelayStatus as PoolRelayStatus, SyncProgress};
use nostr_sdk::client::{Client};
use nostr_sdk::relay::{SyncDirection, SyncOptions};
use nostr_sdk::prelude::{Filter, Kind, PublicKey, RelayUrl, Timestamp};

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const FOLLOWING_SYNC_WINDOW_SECS: u64 = 86_400;
const SYNC_IDLE_WATCHDOG: Duration = Duration::from_secs(60);
const SYNC_INITIAL_TIMEOUT: Duration = Duration::from_secs(5);
const USER_RELAY_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

static SYNC_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);
static MANUAL_SYNC_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Request an immediate background Negentropy sync cycle (used by Settings → Sync Now).
pub fn trigger_manual_sync() {
    MANUAL_SYNC_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
    SYNC_NOTIFY.notify_one();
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
                // Signer + relay readiness gate (canonical pattern, ref
                // routes/dms.rs): `is_authenticated` reads localStorage (not a
                // readiness signal) and `RELAY_CONNECTED` flips on the first
                // DEFAULT relay, before the NIP-65 fetch lands. Syncing before
                // USER_RELAYS_APPLIED runs negentropy against default relays
                // instead of the user's NIP-65 set.
                set_waiting_state(
                    "Waiting for signer and user relays",
                    next_due_at,
                );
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
        let relay_urls = resolve_sync_relays(&client).await?;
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
        if authors.is_empty() {
            mark_target_skipped(SyncTarget::FollowingFeed);
        } else {
            // Chunk large follow lists (max 150 authors per NEG-OPEN) so relays
            // with strict filter author caps do not reject the reconciliation.
            const SYNC_AUTHOR_CHUNK_SIZE: usize = 150;
            let mut chunk_ok = false;
            let mut last_chunk_err: Option<String> = None;
            for chunk in authors.chunks(SYNC_AUTHOR_CHUNK_SIZE) {
                let filter = build_following_sync_filter(chunk.to_vec());
                match run_sync_target(
                    client.clone(),
                    relay_urls.clone(),
                    SyncTarget::FollowingFeed,
                    filter,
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

        if let Ok(pubkey) = current_pubkey() {
            // NIP-77 NEG-OPEN has no `limit`; never set `.limit()` on sync
            // filters or local DB truncation causes full-tail re-downloads.
            let relay_list_filter = Filter::new().author(pubkey).kind(Kind::RelayList);
            match run_sync_target(
                client.clone(),
                relay_urls.clone(),
                SyncTarget::RelayList,
                relay_list_filter,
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

            // Native-only extended sync: pre-populate nostrdb with more event types
            #[cfg(feature = "native")]
            {
                let pk = pubkey;
                const EXTENDED_SYNC_WINDOW_SECS: u64 = 30 * 24 * 60 * 60;
                let window_since = Timestamp::from_secs(
                    timestamp::now_secs().saturating_sub(EXTENDED_SYNC_WINDOW_SECS),
                );

                // Exclude Kind::RelayList here since SyncTarget::RelayList already synced it.
                let identity_filter = Filter::new().author(pk).kinds(vec![
                    Kind::Metadata,
                    Kind::ContactList,
                    Kind::MuteList,
                    Kind::PinList,
                    Kind::Reporting,
                ]);
                match run_sync_target(
                    client.clone(),
                    relay_urls.clone(),
                    SyncTarget::OwnIdentity,
                    identity_filter,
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
                    .author(pk)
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
                    relay_urls.clone(),
                    SyncTarget::OwnContent,
                    own_content_filter,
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

                if !authors.is_empty() {
                    const PROFILE_AUTHOR_CHUNK_SIZE: usize = 150;
                    let mut prof_ok = false;
                    let mut last_prof_err: Option<String> = None;
                    for chunk in authors.chunks(PROFILE_AUTHOR_CHUNK_SIZE) {
                        let profile_filter = Filter::new()
                            .authors(chunk.to_vec())
                            .kind(Kind::Metadata);
                        match run_sync_target(
                            client.clone(),
                            relay_urls.clone(),
                            SyncTarget::FollowedProfiles,
                            profile_filter,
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

                let notification_filter = Filter::new()
                    .pubkey(pk)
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
                    relay_urls.clone(),
                    SyncTarget::Notifications,
                    notification_filter,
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

            #[cfg(not(feature = "native"))]
            {
                let _ = (client, relay_urls, pubkey, authors);
            }
        } else {
            return Err("No current pubkey".to_string());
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

async fn run_sync_target(
    client: Arc<Client>,
    relay_urls: Vec<RelayUrl>,
    target: SyncTarget,
    filter: Filter,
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

    // Re-filter relays that an earlier target in the same cycle discovered to
    // reject NIP-77 negentropy so we stop hammering them across remaining targets.
    let active_relays: Vec<RelayUrl> = relay_urls
        .into_iter()
        .filter(|u| !crate::stores::relay::nip11_info::is_nip77_unsupported(u.as_str()))
        .collect();
    if active_relays.is_empty() {
        return Err(format!(
            "{} sync skipped: no NIP-77 capable relays available",
            label
        ));
    }

    let opts = SyncOptions::new()
        .direction(SyncDirection::Down)
        .initial_timeout(SYNC_INITIAL_TIMEOUT)
        .progress(progress_tx);

    let report = nostr_client::sync_filter_with_relays_deduped(
        &client,
        filter,
        active_relays,
        opts,
        4,
    )
    .await
    .map_err(|e| format!("{} sync failed: {}", label, e))?;

    if !crate::stores::auth_store::session_current(generation) {
        return Err("Session changed during sync target".to_string());
    }

    // Negative-cache relays that explicitly rejected NIP-77 negentropy so
    // subsequent targets/cycles skip them until the TTL expires.
    for (failed_url, err_msg) in &report.failed {
        let lower = err_msg.to_ascii_lowercase();
        if lower.contains("negentropy")
            || lower.contains("unsupported")
            || lower.contains("not supported")
            || lower.contains("neg-err")
            || lower.contains("unknown message")
        {
            crate::stores::relay::nip11_info::mark_nip77_unsupported(failed_url.as_str());
        }
    }

    if report.succeeded == 0 {
        let detail = report
            .failed
            .first()
            .map(|(u, e)| format!("{u}: {e}"))
            .unwrap_or_else(|| "all target relays failed".to_string());
        return Err(format!("{} sync failed on all relays ({})", label, detail));
    }

    if report.received > 0 {
        crate::stores::event_cache::INGEST_NOTIFY.notify_one();
    }

    let finished_at = timestamp::now_secs();

    {
        let mut state = sync_store::SYNC_SERVICE_STATE.write();
        state.progress = None;
        let stats = state.target_stats_mut(target);
        stats.last_finished_at = Some(finished_at);
        stats.last_success_at = Some(finished_at);
        stats.local_count = report.local;
        stats.remote_count = report.remote;
        stats.sent_count = report.sent;
        stats.received_count = report.received;
        stats.send_failure_count = report.send_failures;
    }

    Ok(())
}

async fn resolve_sync_relays(client: &Arc<Client>) -> Result<Vec<RelayUrl>, String> {
    relay::ensure_relays_ready(client).await;
    let relays = client.relays().await;
    // READ-flag filter (the quorum-EOSE fetches rely on the same rule):
    // DISCOVERY-only indexer
    // relays are connected pool members but never serve subscribe/sync —
    // including them sends negentropy traffic to relays that can't answer.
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
        return Err("No connected relays available for negentropy sync".to_string());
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
/// Returns whether anything changed — the poll lands here once a second,
/// and a signal write notifies every subscriber even for an identical
/// value, so the caller writes only on `true`. A finished cycle's
/// `Succeeded`/`Failed` phase is deliberately left as it is.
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

/// Fold one waiting tick into `state` and return whether anything changed
/// (same write-only-on-change contract as [`apply_between_syncs_tick`]):
/// the waiting branches of the poll re-assert the same reason every second.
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

    /// The tick that lands every second between two syncs is a no-op once
    /// the due time is published — the state must not be written (and the
    /// settings page re-rendered) for an unchanged value.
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
        // A finished cycle keeps its phase.
        assert_eq!(state.phase, SyncPhase::Succeeded);
    }

    /// A never-run service is moved to `Waiting` exactly once.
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

    /// Re-asserting the same waiting reason every second reports no change;
    /// only a new reason or due time does.
    #[test]
    fn waiting_state_reports_change_only_for_new_values() {
        let mut state = sync_store::SyncServiceState::default();
        assert!(apply_waiting_state(&mut state, "Waiting for relay connection", None));
        assert!(!apply_waiting_state(&mut state, "Waiting for relay connection", None));
        assert!(apply_waiting_state(&mut state, "Waiting for relay connection", Some(5)));
        assert!(apply_waiting_state(&mut state, "Disabled in settings", Some(5)));
        assert!(!apply_waiting_state(&mut state, "Disabled in settings", Some(5)));
        // A running cycle's target/progress are cleared by a waiting tick,
        // once.
        state.active_target = Some(SyncTarget::FollowingFeed);
        state.progress = Some(SyncProgressState { current: 1, total: 2 });
        assert!(apply_waiting_state(&mut state, "Disabled in settings", Some(5)));
        assert!(state.active_target.is_none() && state.progress.is_none());
        assert!(!apply_waiting_state(&mut state, "Disabled in settings", Some(5)));
    }
}
