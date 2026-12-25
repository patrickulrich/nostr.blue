//! Effective Brainstorm Web-of-Trust observer resolver.
//!
//! `wss://search.brainstorm.world/` silently returns 0 events + `EOSE` when
//! queried with `observer:<hex>` for a pubkey that has no provisioned NIP-85
//! kind-10040 trust provider list on Brainstorm. This module resolves and caches
//! the effective observer per account:
//!
//! - Signed-in user verified provisioned → [`ObserverMode::Personalized`]
//! - Logged-out user OR signed-in unprovisioned user → [`ObserverMode::HouseDefault`]
//!   using Brainstorm's House Observer pubkey (discovered from NIP-11 `pubkey`,
//!   ORE `/search/pubkeys` `observer`, or the compile-time fallback).
//!
//! Cleared on logout / account switch in `stores::account_reset`.

use crate::services::brainstorm::{
    self, normalize_hex64, DEFAULT_SEARCH_RELAY, HOUSE_OBSERVER_FALLBACK_HEX,
};
use crate::stores::relay::nip11_info;
use dioxus::prelude::ReadableExt;
use universal_time::Instant;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::PublicKey;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// How long a positive or negative POV provisioning verdict stays cached.
const POV_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

/// Resolved Web-of-Trust observer lens for Brainstorm NIP-50 / ORE / Search MCP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObserverMode {
    /// Active signed-in user's own provisioned Brainstorm perspective.
    Personalized { pubkey_hex: String },
    /// Global Brainstorm House Observer perspective.
    HouseDefault {
        pubkey_hex: String,
        /// `true` when the user is signed in but their pubkey has not been
        /// provisioned on Brainstorm yet (used to surface an unobtrusive hint).
        user_unprovisioned: bool,
    },
}

impl ObserverMode {
    /// The 64-char hex pubkey to pass in `observer:<hex>` on `wss://search.brainstorm.world/`.
    pub fn observer_hex(&self) -> &str {
        match self {
            Self::Personalized { pubkey_hex } | Self::HouseDefault { pubkey_hex, .. } => pubkey_hex,
        }
    }

    /// The `npub1...` encoding of [`Self::observer_hex`] (for `/mcp/<npub>`).
    #[allow(dead_code)]
    pub fn observer_npub(&self) -> Option<String> {
        PublicKey::from_hex(self.observer_hex())
            .ok()
            .and_then(|pk| pk.to_bech32().ok())
    }

    /// Optional personalized `pov` hex to pass to ORE `*-pov` algorithms.
    /// Returns `None` when using the House Observer global default.
    pub fn ore_pov(&self) -> Option<&str> {
        match self {
            Self::Personalized { pubkey_hex } => Some(pubkey_hex.as_str()),
            Self::HouseDefault { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn is_personalized(&self) -> bool {
        matches!(self, Self::Personalized { .. })
    }

    #[cfg(test)]
    pub fn is_user_unprovisioned(&self) -> bool {
        matches!(
            self,
            Self::HouseDefault {
                user_unprovisioned: true,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct CachedPov {
    provisioned: bool,
    checked_at: Instant,
}

static POV_CACHE: LazyLock<Mutex<HashMap<String, CachedPov>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Return the best-known Brainstorm House Observer hex pubkey.
///
/// Order of preference:
/// 1. Cached NIP-11 `pubkey` for `wss://search.brainstorm.world`
/// 2. Last `observer` reported by `api.brainstorm.world/search/pubkeys`
/// 3. Compile-time fallback [`HOUSE_OBSERVER_FALLBACK_HEX`]
pub fn house_observer_hex() -> String {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(pk) = nip11_info::cached_relay_pubkey(DEFAULT_SEARCH_RELAY)
    {
        return pk.to_hex();
    }
    if let Some(pk) = brainstorm::last_known_house_observer() {
        return pk;
    }
    HOUSE_OBSERVER_FALLBACK_HEX.to_string()
}

/// Whether Brainstorm Web-of-Trust enrichment is enabled in app settings.
pub fn is_brainstorm_wot_enabled() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return true;
    }
    crate::stores::settings_store::SETTINGS
        .read()
        .enable_brainstorm_wot
}

/// Record that `pubkey_hex` was confirmed unprovisioned (e.g. after a 422
/// fallback from any ORE endpoint) so subsequent searches avoid extra 422s.
pub fn mark_pov_unprovisioned(pubkey_hex: &str) {
    if let Some(hex) = normalize_hex64(pubkey_hex) {
        POV_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(
            hex,
            CachedPov {
                provisioned: false,
                checked_at: Instant::now(),
            },
        );
    }
}

/// Record that `pubkey_hex` was confirmed provisioned.
pub fn mark_pov_provisioned(pubkey_hex: &str) {
    if let Some(hex) = normalize_hex64(pubkey_hex) {
        POV_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(
            hex,
            CachedPov {
                provisioned: true,
                checked_at: Instant::now(),
            },
        );
    }
}

/// Invalidate cached provisioning status for `pubkey_hex` (e.g. when the user
/// clicks "Refresh" after activating on `brainstorm.world/setup/activate`).
pub fn invalidate_pov_status(pubkey_hex: &str) {
    if let Some(hex) = normalize_hex64(pubkey_hex) {
        POV_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&hex);
    }
}

/// Clear all cached observer/POV state (called on logout / account switch).
pub fn clear_observer_cache() {
    POV_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn cached_pov_status(pubkey_hex: &str) -> Option<bool> {
    let guard = POV_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard.get(pubkey_hex).and_then(|entry| {
        if entry.checked_at.elapsed() < POV_CACHE_TTL {
            Some(entry.provisioned)
        } else {
            None
        }
    })
}

/// Pure cache-only lookup for the current account's observer mode (no network).
pub fn current_observer_cached() -> ObserverMode {
    let house = house_observer_hex();
    let Some(user_hex) = crate::stores::auth_store::get_pubkey().and_then(|s| normalize_hex64(&s))
    else {
        return ObserverMode::HouseDefault {
            pubkey_hex: house,
            user_unprovisioned: false,
        };
    };

    match cached_pov_status(&user_hex) {
        Some(true) => ObserverMode::Personalized {
            pubkey_hex: user_hex,
        },
        Some(false) => ObserverMode::HouseDefault {
            pubkey_hex: house,
            user_unprovisioned: true,
        },
        None => ObserverMode::HouseDefault {
            pubkey_hex: house,
            user_unprovisioned: false,
        },
    }
}

/// Resolve the effective Brainstorm observer for the current session.
///
/// Performs at most one cached lightweight HTTP check per account per 30 min
/// when signed in. On transient network/proxy errors, falls back safely to the
/// House Observer without falsely marking the user as unprovisioned.
pub async fn resolve_effective_observer(user_initiated: bool) -> ObserverMode {
    let house = house_observer_hex();
    if !is_brainstorm_wot_enabled() {
        return ObserverMode::HouseDefault {
            pubkey_hex: house,
            user_unprovisioned: false,
        };
    }

    let Some(user_hex) = crate::stores::auth_store::get_pubkey().and_then(|s| normalize_hex64(&s))
    else {
        return ObserverMode::HouseDefault {
            pubkey_hex: house,
            user_unprovisioned: false,
        };
    };

    if let Some(provisioned) = cached_pov_status(&user_hex) {
        return if provisioned {
            ObserverMode::Personalized {
                pubkey_hex: user_hex,
            }
        } else {
            ObserverMode::HouseDefault {
                pubkey_hex: house,
                user_unprovisioned: true,
            }
        };
    }

    match brainstorm::probe_pov_provisioned(&user_hex, user_initiated).await {
        Ok(true) => {
            mark_pov_provisioned(&user_hex);
            ObserverMode::Personalized {
                pubkey_hex: user_hex,
            }
        }
        Ok(false) => {
            mark_pov_unprovisioned(&user_hex);
            ObserverMode::HouseDefault {
                pubkey_hex: house,
                user_unprovisioned: true,
            }
        }
        Err(e) => {
            log::debug!("Brainstorm POV check deferred ({e}); using House Observer");
            ObserverMode::HouseDefault {
                pubkey_hex: house,
                user_unprovisioned: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_mode_accessors_and_npub() {
        let house = ObserverMode::HouseDefault {
            pubkey_hex: HOUSE_OBSERVER_FALLBACK_HEX.to_string(),
            user_unprovisioned: true,
        };
        assert_eq!(house.observer_hex(), HOUSE_OBSERVER_FALLBACK_HEX);
        assert_eq!(house.ore_pov(), None);
        assert!(!house.is_personalized());
        assert!(house.is_user_unprovisioned());
        let npub = house.observer_npub().expect("valid house npub");
        assert!(npub.starts_with("npub1"));

        let personal = ObserverMode::Personalized {
            pubkey_hex: HOUSE_OBSERVER_FALLBACK_HEX.to_string(),
        };
        assert_eq!(personal.ore_pov(), Some(HOUSE_OBSERVER_FALLBACK_HEX));
        assert!(personal.is_personalized());
        assert!(!personal.is_user_unprovisioned());
    }

    #[test]
    fn pov_cache_records_invalidates_and_clears() {
        clear_observer_cache();
        let hex = "aa".repeat(32);
        assert_eq!(cached_pov_status(&hex), None);

        mark_pov_unprovisioned(&hex);
        assert_eq!(cached_pov_status(&hex), Some(false));

        mark_pov_provisioned(&hex);
        assert_eq!(cached_pov_status(&hex), Some(true));

        invalidate_pov_status(&hex);
        assert_eq!(cached_pov_status(&hex), None);

        mark_pov_provisioned(&hex);
        clear_observer_cache();
        assert_eq!(cached_pov_status(&hex), None);
    }
}
