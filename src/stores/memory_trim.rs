//! Coordinated non-destructive memory-pressure cache trimming (`A7`).
//!
//! Invoked on the Dioxus runtime thread in response to Android
//! `ComponentCallbacks2.onTrimMemory` (bridged via
//! [`crate::platform::memory_pressure`]) or extended background visibility
//! (`document.hidden` for >= 60s).
//!
//! Only trims **non-destructive** in-memory caches that lazily refill from the
//! local DB or relays (`NOTES`, `PROFILE_CACHE` / `PROFILE_REGISTRY`,
//! `SEARCH_RESULTS_CACHE`, interaction counts, and edit cache). Never touches
//! auth state, Cashu wallet state, unsent publish queue items, or MLS vault
//! state. Zero vertical feature-gated imports so lean-core and `playstore`
//! builds compile cleanly.

use crate::platform::memory_pressure::{TRIM_CRITICAL, TRIM_MODERATE};
use dioxus::prelude::*;

/// Monotonic generation bumped whenever [`trim_caches`] runs so active route
/// surfaces (such as Home) can drop unrendered buffers and trim offscreen
/// timeline tails when near the top of the feed.
pub static MEMORY_TRIM_GENERATION: GlobalSignal<u64> = Signal::global(|| 0);

/// Severity of memory pressure triggering cache eviction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimLevel {
    /// Backgrounded for >= 60s or Android `TRIM_MEMORY_RUNNING_LOW` /
    /// `TRIM_MEMORY_UI_HIDDEN` / `TRIM_MEMORY_BACKGROUND`.
    Moderate,
    /// Android `TRIM_MEMORY_RUNNING_CRITICAL` / `TRIM_MEMORY_MODERATE` /
    /// `TRIM_MEMORY_COMPLETE`.
    Critical,
}

impl TrimLevel {
    /// Map a platform pressure code from [`crate::platform::memory_pressure`]
    /// into a [`TrimLevel`].
    pub fn from_pressure_code(code: u8) -> Option<Self> {
        match code {
            TRIM_MODERATE => Some(Self::Moderate),
            TRIM_CRITICAL => Some(Self::Critical),
            _ => None,
        }
    }
}

/// Evict least-recently-used entries across non-destructive in-memory caches.
/// Safe to call from the Dioxus runtime thread.
pub fn trim_caches(level: TrimLevel) {
    crate::stores::map_store::clear();
    match level {
        TrimLevel::Moderate => {
            let notes_evicted = crate::stores::event_cache::trim_notes_cache(1_000);
            let profiles_evicted = crate::stores::profiles::trim_profiles_cache(1_500);
            crate::stores::ui::search_results_cache::invalidate_all();
            crate::stores::media::blossom_uri::trim_caches(500);
            #[cfg(feature = "places")]
            {
                crate::stores::places_store::trim_places_caches(1_000);
                crate::stores::deflock_store::trim_deflock_caches(2_500);
            }
            #[cfg(feature = "cashu")]
            crate::stores::cashu::nutzap_signals::trim_nutzap_info_cache(500);
            #[cfg(feature = "scruple")]
            crate::stores::scruple::trim_tip_config_cache(500);
            #[cfg(feature = "bch")]
            crate::stores::bch::trim_address_cache(500);
            log::info!(
                "Memory trim (Moderate): evicted {} cached notes, {} profiles, and cleared search cache",
                notes_evicted,
                profiles_evicted
            );
        }
        TrimLevel::Critical => {
            let notes_evicted = crate::stores::event_cache::trim_notes_cache(250);
            let profiles_evicted = crate::stores::profiles::trim_profiles_cache(500);
            crate::stores::ui::search_results_cache::invalidate_all();
            crate::services::aggregation::clear_interaction_counts_cache();
            crate::stores::edit_cache::clear_edit_cache();
            crate::stores::media::blossom_uri::clear_caches();
            #[cfg(feature = "places")]
            {
                crate::services::places_directory::clear_cache();
                crate::stores::places_store::trim_places_caches(250);
                crate::stores::deflock_store::trim_deflock_caches(500);
            }
            #[cfg(feature = "cashu")]
            crate::stores::cashu::nutzap_signals::trim_nutzap_info_cache(0);
            #[cfg(feature = "scruple")]
            crate::stores::scruple::trim_tip_config_cache(0);
            #[cfg(feature = "bch")]
            crate::stores::bch::trim_address_cache(0);
            log::info!(
                "Memory trim (Critical): evicted {} cached notes, {} profiles, and cleared transient caches",
                notes_evicted,
                profiles_evicted
            );
        }
    }
    if dioxus_core::Runtime::try_current().is_some() {
        let next = MEMORY_TRIM_GENERATION.peek().wrapping_add(1);
        *MEMORY_TRIM_GENERATION.write() = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::memory_pressure::TRIM_NONE;

    #[test]
    fn pressure_code_maps_expected_levels() {
        assert_eq!(TrimLevel::from_pressure_code(TRIM_NONE), None);
        assert_eq!(
            TrimLevel::from_pressure_code(TRIM_MODERATE),
            Some(TrimLevel::Moderate)
        );
        assert_eq!(
            TrimLevel::from_pressure_code(TRIM_CRITICAL),
            Some(TrimLevel::Critical)
        );
    }
}
