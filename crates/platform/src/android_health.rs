//! Android Health Connect bridge (JNI, mobile only).
//!
//! Reads finished workouts from Android Health Connect — the single
//! aggregator every Android health source funnels into (Samsung
//! Health/Galaxy Watch, Google Fit, Fitbit, Garmin Connect, Strava, …) —
//! via static methods on `dev.dioxus.main.MainActivity` that delegate to
//! the Kotlin `HealthConnectBridge`. Read-only; the caller decides when
//! to prompt for permission.
use nostrblue_protocol::nips::nip101e::ExerciseType;
use nostrblue_protocol::workout_merger::DetectedWorkout;
use serde::Deserialize;
use crate::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg, main_activity_class,
    with_attached_env,
};

/// How far back the composer carousel looks for workouts to offer.
pub const LOOKBACK_DAYS: u64 = 7;

#[derive(Deserialize)]
struct RawWorkout {
    id: String,
    /// Exercise code already mapped by the Kotlin side (e.g. "running");
    /// sessions with unmapped types are skipped there.
    exercise: String,
    title: Option<String>,
    start: u64,
    end: u64,
    distance: Option<f64>,
    #[serde(rename = "activeCalories")]
    active_calories: Option<f64>,
    #[serde(rename = "totalCalories")]
    total_calories: Option<f64>,
    #[serde(rename = "avgHr")]
    avg_hr: Option<f64>,
    #[serde(rename = "maxHr")]
    max_hr: Option<f64>,
    steps: Option<f64>,
    elevation: Option<f64>,
    source: String,
}

/// Call a `static String m(Context)` method on `MainActivity`. `None` when
/// the call failed or Java returned null; the failure is logged.
fn call_static_string(method_name: &str) -> Option<String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        call_static_string_method(env, &class, method_name)
    })
    .map_err(|e| log::error!("Health Connect {}: {}", method_name, e))
    .ok()
}

/// Call a `static String m(Context, String)` method on `MainActivity`. `None`
/// when the call failed or Java returned null; the failure is logged.
fn call_static_string_with_arg(method_name: &str, arg: &str) -> Option<String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        call_static_string_method_with_string_arg(env, &class, method_name, arg)
    })
    .map_err(|e| log::error!("Health Connect {}: {}", method_name, e))
    .ok()
}

/// True when a Health Connect provider exists on the device.
pub fn is_health_connect_available() -> bool {
    call_static_string("isHealthConnectAvailable").as_deref() == Some("true")
}

/// Health Connect permission grant level on Android.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthPermissionStatus {
    /// Required `ExerciseSessionRecord` permission has not been granted.
    None,
    /// `ExerciseSessionRecord` is granted, with one or more optional metric
    /// permissions (e.g. heart rate, steps, elevation) declined.
    Partial,
    /// Every requested Health Connect read permission is granted.
    Full,
}

/// Query detailed Health Connect permission grant level (`None`, `Partial`, `Full`).
pub fn health_permission_status() -> HealthPermissionStatus {
    match call_static_string("getHealthConnectPermissionStatus").as_deref() {
        Some("full") => HealthPermissionStatus::Full,
        Some("partial") => HealthPermissionStatus::Partial,
        _ => HealthPermissionStatus::None,
    }
}

/// True when at least the minimum read permission (`ExerciseSessionRecord`) is granted.
/// Also returns false on OEM service-bind failures (some builds report the SDK as
/// available yet fail to bind).
pub fn has_all_health_permissions() -> bool {
    call_static_string("hasHealthConnectPermissions").as_deref() == Some("true")
}

/// Fire the Health Connect permission activity. Result delivery is
/// polled afterwards via [has_all_health_permissions].
pub fn request_health_permissions() -> bool {
    call_static_string("requestHealthConnectPermissions").is_some_and(|r| r == "ok")
}

/// Read finished workouts that ended within `since_epoch_seconds..now`,
/// already merged into suggestions. Never panics; errors degrade to an
/// empty list.
pub fn read_health_workouts(since_epoch_seconds: u64) -> Vec<DetectedWorkout> {
    let json = match call_static_string_with_arg(
        "readHealthConnectWorkouts",
        &since_epoch_seconds.to_string(),
    ) {
        Some(j) => j,
        None => return Vec::new(),
    };
    if let Some(err) = json.strip_prefix("error:") {
        log::warn!("Health Connect read failed: {}", err);
        return Vec::new();
    }
    let raw: Vec<RawWorkout> = match serde_json::from_str(&json) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("Health Connect JSON parse failed: {}", e);
            return Vec::new();
        }
    };
    let workouts: Vec<DetectedWorkout> = raw
        .into_iter()
        .filter_map(|r| {
            let exercise = ExerciseType::parse(&r.exercise)?;
            if r.end <= r.start {
                return None;
            }
            Some(DetectedWorkout {
                id: r.id,
                exercise,
                title: r.title.filter(|t| !t.trim().is_empty()),
                start_time_epoch_seconds: r.start,
                duration_seconds: r.end - r.start,
                distance_meters: r.distance,
                // Active calories match what the canonical wire format
                // publishes; total
                // includes basal burn and over-reports the workout.
                calories: r
                    .active_calories
                    .or(r.total_calories)
                    .map(|kcal| kcal.round() as u32),
                avg_heart_rate: r.avg_hr.map(|bpm| bpm.round() as u32),
                max_heart_rate: r.max_hr.map(|bpm| bpm.round() as u32),
                steps: r.steps.map(|s| s.round() as u32),
                elevation_gain_meters: r.elevation,
                source: r.source,
                session_count: 1,
            })
        })
        .collect();
    nostrblue_protocol::workout_merger::merge_close_workouts_default(workouts)
}

