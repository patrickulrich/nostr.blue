use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

pub mod location_store;
pub mod weather_settings;
pub mod weather_store;

/// Cross-device syncable weather preferences (encrypted inside the main NIP-78
/// `UserPrefsBlob`). Live device GPS entries (`is_current_gps == true`) are
/// intentionally excluded so device coordinates never leak or clobber another
/// device's GPS slot.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WeatherPrefsData {
    #[serde(default)]
    pub saved_locations: Vec<location_store::SavedLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_location_id: Option<String>,
    #[serde(default)]
    pub settings: weather_settings::WeatherSettings,
}

static PREFS_CHANGE_HOOK: RwLock<Option<fn()>> = RwLock::new(None);
static APPLYING_REMOTE_PREFS: AtomicBool = AtomicBool::new(false);

/// Register a callback invoked whenever syncable weather locations or settings
/// change locally (used by the root app to enqueue encrypted NIP-78 saves).
pub fn register_prefs_change_hook(hook: fn()) {
    *PREFS_CHANGE_HOOK.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub(crate) fn notify_prefs_changed() {
    if APPLYING_REMOTE_PREFS.load(Ordering::SeqCst) {
        return;
    }
    let hook = *PREFS_CHANGE_HOOK.read().unwrap_or_else(|e| e.into_inner());
    if let Some(cb) = hook {
        cb();
    }
}

/// Snapshot syncable weather preferences (excluding device-local GPS entries).
pub fn snapshot_syncable_prefs() -> WeatherPrefsData {
    let locs = location_store::LOCATIONS.peek();
    let idx = *location_store::SELECTED_LOCATION_INDEX.peek();
    let selected_location_id = locs
        .get(idx)
        .filter(|loc| !loc.is_current_gps)
        .map(|loc| loc.id.clone());
    let saved_locations = locs
        .iter()
        .filter(|loc| !loc.is_current_gps)
        .cloned()
        .collect();
    let settings = weather_settings::WEATHER_SETTINGS.peek().clone();
    WeatherPrefsData {
        saved_locations,
        selected_location_id,
        settings,
    }
}

struct RemoteApplyGuard;
impl Drop for RemoteApplyGuard {
    fn drop(&mut self) {
        APPLYING_REMOTE_PREFS.store(false, Ordering::SeqCst);
    }
}

/// Apply synced weather preferences from NIP-78 while preserving any local GPS
/// slot at index 0 and suppressing re-entrant save notifications.
pub fn apply_synced_prefs(prefs: WeatherPrefsData) {
    APPLYING_REMOTE_PREFS.store(true, Ordering::SeqCst);
    let _guard = RemoteApplyGuard;

    location_store::apply_synced_locations(prefs.saved_locations, prefs.selected_location_id);
    weather_settings::apply_synced_settings(&prefs.settings);
}

/// Pure in-memory reset of all account-scoped weather signals on logout /
/// account switch (`D9`).
///
/// Always bumps runtime-free `WEATHER_FETCH_GEN` and `GPS_INIT_GEN` atomics
/// first so in-flight weather fetches and GPS geolocation callbacks cannot
/// repopulate state even if called outside a Dioxus runtime.
pub fn reset_account_state() {
    use weather_store::WeatherDataStoreStoreExt;
    weather_store::invalidate_in_flight_fetches();
    location_store::invalidate_gps_init();
    if dioxus::core::Runtime::try_current().is_some() {
        location_store::LOCATIONS.write().clear();
        *location_store::SELECTED_LOCATION_INDEX.write() = 0;
        *weather_settings::WEATHER_SETTINGS.write() = weather_settings::WeatherSettings::default();
        weather_store::WEATHER_DATA.resolve().entries().write().clear();
        *weather_store::WEATHER_ERROR.write() = None;
        *weather_store::WEATHER_LOADING.write() = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use location_store::SavedLocation;

    #[test]
    fn merge_preserves_local_gps_and_strips_remote_gps() {
        let local_gps = SavedLocation {
            id: "gps".to_string(),
            name: "Local GPS".to_string(),
            lat: 40.71,
            lon: -74.00,
            timezone: None,
            country: None,
            admin1: None,
            is_current_gps: true,
        };
        let remote_city = SavedLocation {
            id: "tokyo_35.68".to_string(),
            name: "Tokyo, Japan".to_string(),
            lat: 35.68,
            lon: 139.69,
            timezone: Some("Asia/Tokyo".to_string()),
            country: Some("Japan".to_string()),
            admin1: None,
            is_current_gps: false,
        };
        let bogus_remote_gps = SavedLocation {
            id: "gps_other".to_string(),
            name: "Other GPS".to_string(),
            lat: 51.50,
            lon: -0.12,
            timezone: None,
            country: None,
            admin1: None,
            is_current_gps: true,
        };
        let (merged, idx) = location_store::merge_synced_locations(
            std::slice::from_ref(&local_gps),
            0,
            vec![bogus_remote_gps, remote_city.clone()],
            Some("tokyo_35.68".to_string()),
        );
        assert_eq!(merged.len(), 2);
        assert!(merged[0].is_current_gps);
        assert_eq!(merged[1].id, "tokyo_35.68");
        assert_eq!(idx, 1);
    }

    #[test]
    fn reset_account_state_invalidates_weather_and_gps_generations_off_runtime() {
        assert!(dioxus::core::Runtime::try_current().is_none());
        let weather_gen_before = weather_store::current_fetch_gen();
        let gps_gen_before = location_store::current_gps_init_gen();
        assert!(location_store::is_gps_init_current(gps_gen_before));

        reset_account_state();

        let weather_gen_after = weather_store::current_fetch_gen();
        let gps_gen_after = location_store::current_gps_init_gen();
        assert!(
            weather_gen_after > weather_gen_before,
            "reset_account_state must bump WEATHER_FETCH_GEN even outside a Dioxus runtime"
        );
        assert!(
            !weather_store::should_apply_current_fetch(
                weather_gen_before,
                weather_gen_after,
                "gps",
                Some("gps"),
            ),
            "stale pre-reset fetch must be rejected even if the new account also selects 'gps'"
        );
        assert!(
            gps_gen_after > gps_gen_before,
            "reset_account_state must bump GPS_INIT_GEN even outside a Dioxus runtime"
        );
        assert!(
            !location_store::is_gps_init_current(gps_gen_before),
            "stale pre-reset GPS init must be rejected across await points"
        );
    }
}
