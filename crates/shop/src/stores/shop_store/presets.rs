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

use super::SHOP_DB;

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
    if SHOPPER_PRESETS.peek().device_local_only {
        // Respect the local device's explicit opt-out from cloud sync.
        return;
    }
    *SHOPPER_PRESETS.write() = remote;
}

/// Load device-local shopper presets from `ShopDatabase` on store initialization.
pub async fn load_device_local_shopper_presets() {
    let db = SHOP_DB.peek().clone();
    let Some(db) = db.as_ref() else {
        return;
    };
    if let Ok(Some(json)) = db.load_device_local_presets_json().await
        && let Ok(parsed) = serde_json::from_str::<ShopperPresetsData>(&json)
    {
        *SHOPPER_PRESETS.write() = parsed;
    }
}

/// Persist updated shopper presets either strictly locally (`device_local_only`)
/// or synced via NIP-44 `UserPrefsBlob`.
pub async fn save_shopper_presets(mut next: ShopperPresetsData) -> Result<(), String> {
    super::ensure_shop_reset_hook_registered();
    next.version = 1;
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

    *SHOPPER_PRESETS.write() = next.clone();

    if next.device_local_only {
        let db = SHOP_DB.peek().clone();
        if let Some(db) = db {
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shopper presets: {e}"))?;
            db.save_device_local_presets_json(&json).await?;
        }
        // Trigger a main prefs sync so any previously synced cloud copy is cleared
        nostrblue_core::lifecycle::run_prefs_enqueue_main_hooks().await;
    } else {
        let db = SHOP_DB.peek().clone();
        if let Some(db) = db {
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
