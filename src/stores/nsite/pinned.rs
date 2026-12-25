//! Pinned NIP-5A/5D sites & napplets, per-site capability grants, and cache
//! preferences persisted inside the encrypted `UserPrefsBlob` (NIP-78).

use dioxus::prelude::*;
use nostrblue_protocol::nsite::{content_type_for_site_path, NsiteManifest};
use serde::{Deserialize, Serialize};

/// A user-pinned NIP-5A site or NIP-5D napplet (displayed in Fast Pass, Sidebar,
/// and `/sites` Pinned shelf).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedNsite {
    /// Canonical address key `<kind>:<pubkey>:<d_tag_or_id>`.
    pub address_key: String,
    /// Deterministic sandbox key `s-<32 hex>`.
    pub site_key: String,
    pub kind: u16,
    pub pubkey: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d_tag: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_mime: Option<String>,
    #[serde(default)]
    pub offline_cached: bool,
    #[serde(default)]
    pub pinned_at: u64,
}

impl PinnedNsite {
    /// Fast Pass wire ID format: `"nsite:<kind>:<pubkey>:<d_tag_or_id>"`.
    pub fn fast_pass_wire_id(&self) -> String {
        format!("nsite:{}", self.address_key)
    }

    pub fn from_manifest(manifest: &NsiteManifest, offline_cached: bool) -> Self {
        let icon = manifest.icon_blob();
        Self {
            address_key: manifest.address_key(),
            site_key: manifest.site_key(),
            kind: manifest.kind,
            pubkey: manifest.pubkey.clone(),
            d_tag: manifest.d_tag.clone(),
            title: manifest.display_title(),
            icon_sha256: icon.map(|(_, h)| h.to_string()),
            icon_mime: icon.map(|(p, _)| content_type_for_site_path(p).to_string()),
            offline_cached,
            pinned_at: crate::platform::timestamp::now_secs(),
        }
    }
}

/// Persisted capability grant for one sandboxed nsite/napplet.
/// Note: payment (`value` / `pay`) is NEVER stored as auto-allowed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NsitePermissionGrant {
    pub site_key: String,
    pub site_title: String,
    #[serde(default)]
    pub allowed_methods: Vec<String>,
    /// Allowed Nostr event kinds for `signEvent` (empty = none unless wildcard `"signEvent"` allowed).
    #[serde(default)]
    pub allowed_kinds: Vec<u16>,
    #[serde(default)]
    pub denied_methods: Vec<String>,
    #[serde(default)]
    pub granted_at: u64,
}

/// User-synced nsite & napplet settings (encrypted in `UserPrefsBlob`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NsitePrefsData {
    #[serde(default)]
    pub pinned_sites: Vec<PinnedNsite>,
    #[serde(default)]
    pub permissions: Vec<NsitePermissionGrant>,
    /// Offline cache cap in megabytes (default 256 MB).
    #[serde(default = "default_cache_mb")]
    pub max_cache_mb: u32,
    /// Automatically prefetch site assets for offline play when pinned.
    #[serde(default = "default_true")]
    pub auto_prefetch_pinned: bool,
    /// Open NIP-5A/5D links inside nostr.blue's sandboxed host rather than external gateways.
    #[serde(default = "default_true")]
    pub prefer_in_app_host: bool,
}

fn default_cache_mb() -> u32 {
    256
}

fn default_true() -> bool {
    true
}

impl Default for NsitePrefsData {
    fn default() -> Self {
        Self {
            pinned_sites: Vec::new(),
            permissions: Vec::new(),
            max_cache_mb: default_cache_mb(),
            auto_prefetch_pinned: true,
            prefer_in_app_host: true,
        }
    }
}

impl NsitePrefsData {
    pub fn max_cache_bytes(&self) -> u64 {
        u64::from(self.max_cache_mb.clamp(32, 2048)) * 1024 * 1024
    }
}

/// Account-scoped reactive NIP-5A/5D preferences & pinned apps.
pub static NSITE_PREFS: GlobalSignal<NsitePrefsData> = Signal::global(NsitePrefsData::default);

pub fn apply_nsite_prefs(prefs: NsitePrefsData) {
    *NSITE_PREFS.write() = prefs;
}

pub fn snapshot_nsite_prefs() -> Option<NsitePrefsData> {
    Some(NSITE_PREFS.peek().clone())
}

pub async fn update_nsite_prefs(prefs: NsitePrefsData) {
    *NSITE_PREFS.write() = prefs;
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    if crate::stores::auth_store::is_authenticated() {
        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    }
}

pub fn is_site_pinned(address_key: &str) -> bool {
    NSITE_PREFS
        .read()
        .pinned_sites
        .iter()
        .any(|p| p.address_key.eq_ignore_ascii_case(address_key))
}

/// Pin a NIP-5A site or NIP-5D napplet (and optionally start background offline prefetch).
pub async fn pin_site(manifest: &NsiteManifest) -> PinnedNsite {
    let mut prefs = NSITE_PREFS.peek().clone();
    let entry = PinnedNsite::from_manifest(manifest, false);
    if let Some(existing) = prefs
        .pinned_sites
        .iter_mut()
        .find(|p| p.address_key.eq_ignore_ascii_case(&entry.address_key))
    {
        *existing = entry.clone();
    } else {
        prefs.pinned_sites.push(entry.clone());
    }
    let auto_prefetch = prefs.auto_prefetch_pinned;
    update_nsite_prefs(prefs).await;

    if auto_prefetch {
        let m = manifest.clone();
        crate::platform::spawn::spawn_forever_catch_unwind("nsite_pin_prefetch", async move {
            if super::prefetch::prefetch_site_for_offline(&m).await.is_ok() {
                let mut next = NSITE_PREFS.peek().clone();
                if let Some(slot) = next
                    .pinned_sites
                    .iter_mut()
                    .find(|p| p.address_key.eq_ignore_ascii_case(&m.address_key()))
                {
                    slot.offline_cached = true;
                    update_nsite_prefs(next).await;
                }
            }
        });
    }
    entry
}

/// Unpin a site (also removes it from Fast Pass slots if present).
pub async fn unpin_site(address_key: &str) {
    let mut prefs = NSITE_PREFS.peek().clone();
    prefs
        .pinned_sites
        .retain(|p| !p.address_key.eq_ignore_ascii_case(address_key));
    update_nsite_prefs(prefs).await;
}

/// Look up persisted permission grant for `site_key`.
pub fn get_site_permission(site_key: &str) -> Option<NsitePermissionGrant> {
    NSITE_PREFS
        .peek()
        .permissions
        .iter()
        .find(|g| g.site_key == site_key)
        .cloned()
}

/// Persist an "Allow for this site" permission grant (never persists `pay` or `nip44.decrypt`!).
pub async fn grant_site_permission(
    site_key: &str,
    site_title: &str,
    method: &str,
    event_kind: Option<u16>,
) {
    if method == "pay" || method == "value" || method == "nip44.decrypt" {
        return;
    }
    let mut prefs = NSITE_PREFS.peek().clone();
    let now = crate::platform::timestamp::now_secs();
    let grant = if let Some(existing) = prefs
        .permissions
        .iter_mut()
        .find(|g| g.site_key == site_key)
    {
        existing
    } else {
        prefs.permissions.push(NsitePermissionGrant {
            site_key: site_key.to_string(),
            site_title: site_title.to_string(),
            granted_at: now,
            ..Default::default()
        });
        prefs.permissions.last_mut().expect("just pushed")
    };
    grant.site_title = site_title.to_string();
    grant.granted_at = now;
    grant.denied_methods.retain(|m| m != method);
    if method == "signEvent" {
        if let Some(k) = event_kind {
            if !grant.allowed_kinds.contains(&k) {
                grant.allowed_kinds.push(k);
            }
        } else if !grant.allowed_methods.iter().any(|m| m == method) {
            grant.allowed_methods.push(method.to_string());
        }
    } else if !grant.allowed_methods.iter().any(|m| m == method) {
        grant.allowed_methods.push(method.to_string());
    }
    update_nsite_prefs(prefs).await;
}

/// Revoke all persisted permissions for one site.
pub async fn revoke_site_permissions(site_key: &str) {
    let mut prefs = NSITE_PREFS.peek().clone();
    prefs.permissions.retain(|g| g.site_key != site_key);
    update_nsite_prefs(prefs).await;
}

/// Revoke ALL persisted permissions across every site.
pub async fn revoke_all_site_permissions() {
    let mut prefs = NSITE_PREFS.peek().clone();
    prefs.permissions.clear();
    update_nsite_prefs(prefs).await;
}
