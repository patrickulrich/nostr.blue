//! First-class NIP-5A (`15128`/`35128`/`5128`) & NIP-5D (`15129`/`35129`/`5129`)
//! sites and interactive napplets store.

pub mod blob_cache;
pub mod manifests;
pub mod pinned;
pub mod prefetch;

pub use blob_cache::{cache_stats, clear_site_blob_cache, evict_site_cache};
pub use manifests::{
    discover_sites, fetch_author_sites, fetch_manifest, register_active_site_manifest,
    DISCOVERED_SITES, NSITE_MANIFESTS, SITES_LOADING,
};
pub use pinned::{
    apply_nsite_prefs, is_site_pinned, pin_site, revoke_all_site_permissions,
    revoke_site_permissions, snapshot_nsite_prefs, unpin_site, update_nsite_prefs, NsitePrefsData,
    PinnedNsite, NSITE_PREFS,
};
pub use prefetch::{
    get_site_cache_status, get_site_icon_data_url, prefetch_site_for_offline,
    prefetch_site_icon, SiteCacheStatus, SITE_CACHE_STATUS, SITE_ICON_CACHE,
};

/// Drop every account-scoped in-memory nsite signal for the logout registry.
pub fn clear_in_memory_state() {
    use crate::stores::entity_store::EntityStoreExt;

    NSITE_MANIFESTS.resolve().clear_entries();
    SITE_CACHE_STATUS.resolve().clear_entries();
    SITE_ICON_CACHE.resolve().clear_entries();
    *NSITE_PREFS.write() = NsitePrefsData::default();
    manifests::clear_active_site_registry();
    blob_cache::clear_in_memory_blob_lru();
}
