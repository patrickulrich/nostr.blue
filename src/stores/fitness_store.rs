//! Personal Fitness History & Encrypted Goals Store.
//!
//! - Stores the user's weekly `FitnessGoals` (encrypted in NIP-78 `UserPrefsBlob`)
//! - Fetches 26 weeks of the signed-in user's NIP-101e `kind:1301` workout history
//!   (gated on `CLIENT_INITIALIZED` + `HAS_SIGNER` + `USER_RELAYS_APPLIED`)
//! - On Android (`#[cfg(feature = "mobile_platform")]`), merges local Health Connect
//!   workouts via `dedup_training_entries` so unposted sessions count toward personal
//!   insights immediately.

use crate::platform::timestamp::now_secs;
use crate::stores::nostr_client::{fetch_events_db_merge, CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::utils::nips::nip101e::{self, KIND_WORKOUT};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind, PublicKey, Timestamp};
use nostrblue_protocol::fitness_insights::{
    dedup_training_entries, FitnessGoals, TrainingEntry,
};
use std::time::Duration;

const HISTORY_LOOKBACK_SECS: u64 = 182 * 24 * 60 * 60; // 26 weeks

/// Account-scoped weekly fitness goals (synced encrypted in `UserPrefsBlob`).
pub static FITNESS_GOALS: GlobalSignal<FitnessGoals> = GlobalSignal::new(FitnessGoals::default);

/// Account-scoped 26-week unified personal training history (Nostr + Health Connect).
pub static PERSONAL_WORKOUTS: GlobalSignal<Vec<TrainingEntry>> = GlobalSignal::new(Vec::new);

/// Whether the personal workout history has been hydrated for the current account.
pub static PERSONAL_WORKOUTS_LOADED: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Non-account-scoped in-flight loading flag.
pub static PERSONAL_WORKOUTS_LOADING: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Reset account-scoped fitness signals on logout (called from `account_reset.rs`).
pub fn reset_account_state() {
    if dioxus::core::Runtime::try_current().is_some() {
        *FITNESS_GOALS.write() = FitnessGoals::default();
        PERSONAL_WORKOUTS.write().clear();
        *PERSONAL_WORKOUTS_LOADED.write() = false;
    }
}

// ─── UserPrefsBlob Sync Helpers ─────────────────────────────────────────────

pub fn snapshot_fitness_goals() -> Option<FitnessGoals> {
    dioxus::core::Runtime::try_current()?;
    let cur = FITNESS_GOALS.peek().clone();
    if cur == FitnessGoals::default() {
        None
    } else {
        Some(cur)
    }
}

pub fn apply_fitness_goals(goals: &FitnessGoals) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    if *FITNESS_GOALS.peek() != *goals {
        *FITNESS_GOALS.write() = goals.clone();
    }
}

/// Persist updated weekly fitness goals and schedule encrypted NIP-78 sync.
pub fn update_fitness_goals(goals: FitnessGoals) {
    *FITNESS_GOALS.write() = goals;
    crate::platform::spawn::spawn_forever_catch_unwind("save_fitness_goals", async {
        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    });
}

// ─── 26-Week Personal History Fetch (+ Android Health Connect Merge) ────────

struct PersonalWorkoutsLoadingGuard;

impl Drop for PersonalWorkoutsLoadingGuard {
    fn drop(&mut self) {
        if dioxus::core::Runtime::try_current().is_some() {
            *PERSONAL_WORKOUTS_LOADING.write() = false;
        }
    }
}

/// Fetch 26 weeks of the signed-in user's personal `kind:1301` workout history
/// and (on Android `mobile_platform`) merge unposted Health Connect sessions.
pub async fn fetch_personal_workout_history(force: bool) -> Result<(), String> {
    if !*CLIENT_INITIALIZED.peek() || !*HAS_SIGNER.peek() || !*USER_RELAYS_APPLIED.peek() {
        return Ok(());
    }
    if !force && *PERSONAL_WORKOUTS_LOADED.peek() {
        return Ok(());
    }
    let generation = crate::stores::auth_store::session_generation();
    let Some(pk_hex) = crate::stores::auth_store::get_pubkey() else {
        return Ok(());
    };
    let pk = PublicKey::parse(&pk_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    *PERSONAL_WORKOUTS_LOADING.write() = true;
    let _loading_guard = PersonalWorkoutsLoadingGuard;
    let since_ts = now_secs().saturating_sub(HISTORY_LOOKBACK_SECS);
    let filter = Filter::new()
        .kind(Kind::from(KIND_WORKOUT))
        .author(pk)
        .since(Timestamp::from(since_ts))
        .limit(400);

    let nostr_entries: Vec<TrainingEntry> =
        match fetch_events_db_merge(filter, Duration::from_secs(12)).await {
            Ok(events) => events
                .iter()
                .filter_map(|ev| nip101e::parse_workout(ev).ok())
                .map(|rec| TrainingEntry::from_workout_record(&rec))
                .collect(),
            Err(e) => {
                return Err(e);
            }
        };
    if !crate::stores::auth_store::session_current(generation) {
        return Ok(());
    }

    #[cfg(feature = "mobile_platform")]
    let hc_entries: Vec<TrainingEntry> = {
        let hc_since = since_ts;
        tokio::task::spawn_blocking(move || {
            if crate::platform::android_health::is_health_connect_available()
                && matches!(
                    crate::platform::android_health::health_permission_status(),
                    crate::platform::android_health::HealthPermissionStatus::Partial
                        | crate::platform::android_health::HealthPermissionStatus::Full
                )
            {
                crate::platform::android_health::read_health_workouts(hc_since)
                    .iter()
                    .map(TrainingEntry::from_detected_workout)
                    .collect()
            } else {
                Vec::new()
            }
        })
        .await
        .unwrap_or_default()
    };
    #[cfg(not(feature = "mobile_platform"))]
    let hc_entries: Vec<TrainingEntry> = Vec::new();
    if !crate::stores::auth_store::session_current(generation) {
        return Ok(());
    }

    let merged = dedup_training_entries(nostr_entries, hc_entries);
    *PERSONAL_WORKOUTS.write() = merged;
    *PERSONAL_WORKOUTS_LOADED.write() = true;
    Ok(())
}

/// Return the local timezone offset in seconds (Web via `Date().getTimezoneOffset()`;
/// native via `chrono::Local` offset).
pub fn local_tz_offset_secs() -> i64 {
    #[cfg(feature = "web")]
    {
        // JS getTimezoneOffset() returns (UTC - local) in minutes (e.g. +300 for UTC-5).
        let mins = js_sys::Date::new_0().get_timezone_offset();
        (-(mins * 60.0)) as i64
    }
    #[cfg(not(feature = "web"))]
    {
        use chrono::TimeZone;
        let now_i64 = now_secs() as i64;
        chrono::Local
            .timestamp_opt(now_i64, 0)
            .single()
            .map(|dt| i64::from(dt.offset().local_minus_utc()))
            .unwrap_or(0)
    }
}

#[cfg(test)]
pub(crate) mod account_reset_test_hooks {
    use super::*;

    pub(crate) fn seed() {
        *FITNESS_GOALS.write() = FitnessGoals {
            weekly_active_minutes: 240,
            weekly_workouts: 5,
            weekly_active_days: 5,
            distance_goal: None,
            week_starts_monday: false,
        };
        PERSONAL_WORKOUTS.write().push(TrainingEntry {
            id: "w-seed".to_string(),
            timestamp_secs: 1_780_000_000,
            exercise: None,
            title: Some("Seed Run".to_string()),
            duration_seconds: 1800,
            distance_meters: None,
            elevation_gain_meters: None,
            calories: None,
            avg_heart_rate: None,
            steps: None,
            total_volume_kg: None,
            source: nostrblue_protocol::fitness_insights::TrainingSource::Nostr {
                event_id: "w-seed".to_string(),
            },
        });
        *PERSONAL_WORKOUTS_LOADED.write() = true;
    }

    pub(crate) fn is_cleared() -> bool {
        *FITNESS_GOALS.peek() == FitnessGoals::default()
            && PERSONAL_WORKOUTS.peek().is_empty()
            && !*PERSONAL_WORKOUTS_LOADED.peek()
    }
}
