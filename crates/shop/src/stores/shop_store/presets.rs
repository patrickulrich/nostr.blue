//! Encrypted Shopper Presets (`ShopperPresetsData` & `SavedShippingAddress`).
//!
//! Syncs across devices inside the NIP-44 self-encrypted `UserPrefsBlob`
//! (`kind 30078`, `d = "nostr.blue/prefs"`) when `device_local_only == false`,
//! OR stays strictly local inside `ShopDatabase` / `platform::secure_storage`
//! when the user enables **"Device-local only"**.
//!
//! Privacy invariants enforced in `src/stores/user_prefs/blob.rs`:
//! 1. Stripped in `UserPrefsBlob::sanitized_for_local_cache()` (never lands in plaintext `localStorage`).
//! 2. Restored only when `!matches!(source, BlobSource::Cache)`.
//! 3. Redacted as `"<redacted>"` in `UserPrefsBlob::fmt::Debug`.
//! 4. Preserved via `PRESERVED_DISABLED_FIELDS` on builds without `feature = "marketplace"`.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::stores::shop_database::ShopDatabase;

/// Saved checkout shipping destination preset.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedShippingAddress {
    pub id: String,
    pub label: String,
    pub recipient_name: String,
    pub street1: String,
    #[serde(default)]
    pub street2: String,
    pub city: String,
    #[serde(default)]
    pub state_region: String,
    pub postal_code: String,
    /// ISO-3166-1 alpha-2 uppercase country code (e.g. `"US"`, `"DE"`, `"JP"`).
    pub country: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub delivery_notes: String,
    #[serde(default)]
    pub is_default: bool,
}

impl SavedShippingAddress {
    /// Format into a multi-line postal address string suitable for Kind-16 orders.
    pub fn format_multiline(&self) -> String {
        let mut lines = Vec::new();
        if !self.recipient_name.trim().is_empty() {
            lines.push(self.recipient_name.trim().to_string());
        }
        if !self.street1.trim().is_empty() {
            lines.push(self.street1.trim().to_string());
        }
        if !self.street2.trim().is_empty() {
            lines.push(self.street2.trim().to_string());
        }
        let city_state_zip = [
            self.city.trim(),
            self.state_region.trim(),
            self.postal_code.trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
        if !city_state_zip.is_empty() {
            lines.push(city_state_zip);
        }
        if !self.country.trim().is_empty() {
            lines.push(self.country.trim().to_ascii_uppercase());
        }
        lines.join("\n")
    }
}

/// Encrypted shopper checkout & browse presets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShopperPresetsData {
    #[serde(default)]
    pub addresses: Vec<SavedShippingAddress>,
    /// Preferred shipping destination ISO-3166-1 alpha-2 country for browse eligibility bucketing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_country: Option<String>,
    /// Default shopper contact email for digital delivery or order updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_email: Option<String>,
    /// Default shopper phone number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_phone: Option<String>,
    /// Default checkout order note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_order_note: Option<String>,
    /// When `true`, presets are stored strictly in encrypted local `ShopDatabase`
    /// and NEVER serialized into the NIP-44 `UserPrefsBlob` synced to relays.
    #[serde(default)]
    pub device_local_only: bool,
    /// Monotonic last-modified timestamp (Unix seconds) used to prevent stale
    /// remote snapshots from regressing newer local edits or deletions.
    #[serde(default)]
    pub updated_at: u64,
    /// Schema revision.
    #[serde(default = "default_presets_version")]
    pub version: u32,
}

fn default_presets_version() -> u32 {
    1
}

impl ShopperPresetsData {
    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
            && self.preferred_country.is_none()
            && self.default_email.is_none()
            && self.default_phone.is_none()
            && self.default_order_note.is_none()
    }

    pub fn default_address(&self) -> Option<&SavedShippingAddress> {
        self.addresses
            .iter()
            .find(|a| a.is_default)
            .or_else(|| self.addresses.first())
    }

    #[allow(dead_code)]
    pub fn effective_country(&self) -> Option<String> {
        self.preferred_country
            .as_deref()
            .or_else(|| self.default_address().map(|a| a.country.as_str()))
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
    }
}

/// Reactive shopper presets state (cleared on logout via `account_reset.rs`).
pub static SHOPPER_PRESETS: GlobalSignal<ShopperPresetsData> =
    GlobalSignal::new(ShopperPresetsData::default);

async fn ensure_shop_db() -> Result<Arc<ShopDatabase>, String> {
    super::orders::ensure_shop_db_for_current_account()
        .await
        .map_err(|e| format!("Encrypted local shop database is unavailable: {e}"))
}

/// Pure reconciliation rule for authoritative (non-cache) NIP-78 shopper presets.
///
/// - When the local device opted into `device_local_only`, remote payloads and
///   remote clears are ignored so local encrypted PII is never clobbered.
/// - When remote explicitly sends `None` (all addresses deleted or another device
///   switched to `device_local_only`), synced presets are cleared to empty so
///   deleted PII is NEVER resurrected on the next save.
/// - When remote sends a `Some(remote)` payload, strictly newer local edits are
///   preserved and `remote.device_local_only` is coerced to `false`.
pub fn resolve_synced_presets_update(
    current: &ShopperPresetsData,
    incoming: Option<ShopperPresetsData>,
) -> Option<ShopperPresetsData> {
    if current.device_local_only {
        return None;
    }
    match incoming {
        Some(mut remote) => {
            remote.device_local_only = false;
            if remote.updated_at > 0 && current.updated_at > remote.updated_at {
                return None;
            }
            Some(remote)
        }
        None => {
            if current.is_empty() && current.updated_at == 0 {
                None
            } else {
                Some(ShopperPresetsData::default())
            }
        }
    }
}

/// Snapshot presets for `UserPrefsBlob` (returns `None` when the user opted into
/// `device_local_only` or when no presets are saved).
pub fn snapshot_shopper_presets_for_sync() -> Option<ShopperPresetsData> {
    let data = SHOPPER_PRESETS.peek().clone();
    if data.device_local_only || data.is_empty() {
        return None;
    }
    Some(data)
}

/// Apply shopper presets restored from an authoritative (non-cache) NIP-44 `UserPrefsBlob`.
pub fn apply_synced_shopper_presets(remote: ShopperPresetsData) {
    super::ensure_shop_reset_hook_registered();
    let current = SHOPPER_PRESETS.peek().clone();
    if let Some(next) = resolve_synced_presets_update(&current, Some(remote)) {
        *SHOPPER_PRESETS.write() = next;
    }
}

/// Apply an explicit remote clear (`shopper_presets: None` / `null`) from an
/// authoritative (non-cache) NIP-44 `UserPrefsBlob` so deleted shipping PII is
/// cleared across devices instead of being resurrected on next save.
pub fn apply_synced_shopper_presets_clear() {
    super::ensure_shop_reset_hook_registered();
    let current = SHOPPER_PRESETS.peek().clone();
    if let Some(next) = resolve_synced_presets_update(&current, None) {
        *SHOPPER_PRESETS.write() = next;
    }
}

/// Load encrypted device-local shopper presets from an already-opened `ShopDatabase`
/// without re-acquiring the single-flight DB open lock.
pub(super) async fn load_device_local_shopper_presets_from_db(db: &ShopDatabase) {
    match db.load_device_local_presets_json().await {
        Ok(Some(json)) => match serde_json::from_str::<ShopperPresetsData>(&json) {
            Ok(parsed) => {
                if dioxus::core::Runtime::try_current().is_some() {
                    *SHOPPER_PRESETS.write() = parsed;
                }
            }
            Err(e) => {
                log::warn!("Failed to parse device-local shopper presets JSON: {e}");
            }
        },
        Ok(None) => {}
        Err(e) => {
            log::warn!("Failed to read encrypted device-local shopper presets: {e}");
        }
    }
}

/// Load encrypted device-local shopper presets from `ShopDatabase` on store initialization.
/// Opens or re-opens `SHOP_DB` for the active account scope if needed (`P0-19`).
pub async fn load_device_local_shopper_presets() {
    let db = match ensure_shop_db().await {
        Ok(db) => db,
        Err(e) => {
            log::warn!("Skipping device-local shopper presets load: {e}");
            return;
        }
    };
    load_device_local_shopper_presets_from_db(&db).await;
}

/// Persist updated shopper presets either strictly locally (`device_local_only`,
/// encrypted via `ShopDatabase` / `platform::secure_storage`) or synced via
/// NIP-44 `UserPrefsBlob`.
///
/// Fails explicitly (without mutating in-memory state or claiming success) if
/// `device_local_only == true` and encrypted local storage cannot be initialized
/// or written.
pub async fn save_shopper_presets(mut next: ShopperPresetsData) -> Result<(), String> {
    super::ensure_shop_reset_hook_registered();
    next.version = 1;
    let prev_ts = SHOPPER_PRESETS.peek().updated_at;
    next.updated_at = crate::platform::timestamp::now_secs().max(prev_ts.saturating_add(1));

    // Normalize country codes
    next.preferred_country = next
        .preferred_country
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    for addr in &mut next.addresses {
        addr.country = addr.country.trim().to_ascii_uppercase();
    }
    if !next.addresses.is_empty() && !next.addresses.iter().any(|a| a.is_default) {
        next.addresses[0].is_default = true;
    }

    if next.device_local_only {
        // Initialize `SHOP_DB` lazily if needed and persist encrypted BEFORE
        // updating `SHOPPER_PRESETS` — never silently drop saves when `SHOP_DB` is `None`.
        let db = ensure_shop_db().await?;
        let json = serde_json::to_string(&next)
            .map_err(|e| format!("Failed to serialize shopper presets: {e}"))?;
        db.save_device_local_presets_json(&json).await?;
        *SHOPPER_PRESETS.write() = next;
        // Trigger a main prefs sync so any previously synced cloud copy is cleared.
        nostrblue_core::lifecycle::run_prefs_enqueue_main_hooks().await;
    } else {
        *SHOPPER_PRESETS.write() = next;
        if let Ok(db) = ensure_shop_db().await {
            let _ = db.clear_device_local_presets().await;
        }
        nostrblue_core::lifecycle::run_prefs_enqueue_main_hooks().await;
    }
    Ok(())
}

/// Add or update a saved shipping address preset.
pub async fn upsert_shipping_address(mut addr: SavedShippingAddress) -> Result<(), String> {
    let mut presets = SHOPPER_PRESETS.peek().clone();
    if addr.id.trim().is_empty() {
        addr.id = crate::utils::format::generate_unique_id();
    }
    addr.country = addr.country.trim().to_ascii_uppercase();
    if addr.is_default {
        for existing in &mut presets.addresses {
            existing.is_default = false;
        }
    }
    if let Some(pos) = presets.addresses.iter().position(|a| a.id == addr.id) {
        presets.addresses[pos] = addr;
    } else {
        if presets.addresses.is_empty() {
            addr.is_default = true;
        }
        presets.addresses.push(addr);
    }
    save_shopper_presets(presets).await
}

/// Delete a saved shipping address preset by ID.
pub async fn remove_shipping_address(id: &str) -> Result<(), String> {
    let mut presets = SHOPPER_PRESETS.peek().clone();
    presets.addresses.retain(|a| a.id != id);
    save_shopper_presets(presets).await
}

/// Toggle `"Device-local only"` mode for shopper presets.
pub async fn set_presets_device_local_only(device_local_only: bool) -> Result<(), String> {
    let mut presets = SHOPPER_PRESETS.peek().clone();
    presets.device_local_only = device_local_only;
    save_shopper_presets(presets).await
}

/// Clear in-memory shopper presets (called on logout via `clear_caches`).
pub fn clear_shopper_presets_memory() {
    *SHOPPER_PRESETS.write() = ShopperPresetsData::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_presets(email: &str, device_local_only: bool, updated_at: u64) -> ShopperPresetsData {
        ShopperPresetsData {
            addresses: vec![SavedShippingAddress {
                id: "addr-1".to_string(),
                label: "Home".to_string(),
                recipient_name: "Alice".to_string(),
                street1: "123 Market St".to_string(),
                city: "Austin".to_string(),
                postal_code: "78701".to_string(),
                country: "US".to_string(),
                is_default: true,
                ..Default::default()
            }],
            default_email: Some(email.to_string()),
            device_local_only,
            updated_at,
            version: 1,
            ..Default::default()
        }
    }

    #[test]
    fn remote_none_clears_previously_synced_pii() {
        let local = sample_presets("alice@example.com", false, 1_000);
        let next = resolve_synced_presets_update(&local, None)
            .expect("authoritative None must clear previously synced PII");
        assert!(next.is_empty());
        assert!(!next.device_local_only);
    }

    #[test]
    fn remote_clear_and_update_respect_device_local_opt_out() {
        let local = sample_presets("private@example.com", true, 1_000);
        assert!(resolve_synced_presets_update(&local, None).is_none());
        let remote = sample_presets("remote@example.com", false, 2_000);
        assert!(resolve_synced_presets_update(&local, Some(remote)).is_none());
    }

    #[test]
    fn stale_remote_does_not_overwrite_newer_local_and_clears_device_local_flag() {
        let local = sample_presets("newer@example.com", false, 2_000);
        let older_remote = sample_presets("older@example.com", false, 1_500);
        assert!(resolve_synced_presets_update(&local, Some(older_remote)).is_none());

        let newer_remote = sample_presets("cloud@example.com", true, 2_500);
        let applied = resolve_synced_presets_update(&local, Some(newer_remote))
            .expect("newer remote should apply");
        assert_eq!(applied.default_email.as_deref(), Some("cloud@example.com"));
        assert!(!applied.device_local_only);
    }
}
