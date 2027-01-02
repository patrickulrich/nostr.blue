//! Bundled protocol-spec markdown loader and registry re-exports.
//!
//! Pure spec metadata (`SpecType`, `SupportedSpec`, `SUPPORTED_SPECS`, `find`,
//! `upstream_url_for`) lives in `nostrblue_protocol::nips_registry::registry`.
//! The root binary registers the bundled `/assets/docs/nips` asset base URL at
//! startup via [`registry::register_nips_docs_dir_url`].

pub use nostrblue_protocol::nips_registry::spec_links;

pub mod registry {
    pub use nostrblue_protocol::nips_registry::registry::*;

    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex, OnceLock};

    static NIPS_DOCS_DIR_URL: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
    static NOTES_CACHE: OnceLock<Mutex<HashMap<&'static str, String>>> = OnceLock::new();

    fn notes_cache() -> &'static Mutex<HashMap<&'static str, String>> {
        NOTES_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Register the Dioxus-resolved base URL for `/assets/docs/nips` at startup.
    pub fn register_nips_docs_dir_url(url: String) {
        *NIPS_DOCS_DIR_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url);
    }

    /// Lazy-load the markdown body for a supported spec from the bundled
    /// `/assets/docs/nips` directory, caching loaded specs in memory for instant
    /// repeat opens.
    pub async fn load_spec_notes(spec: &SupportedSpec) -> Result<Option<String>, String> {
        let Some(filename) = spec.notes_file else {
            return Ok(None);
        };
        if let Ok(cache) = notes_cache().lock()
            && let Some(cached) = cache.get(filename)
        {
            return Ok(Some(cached.clone()));
        }
        let base_url = NIPS_DOCS_DIR_URL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| "/assets/docs/nips".to_string());
        let asset_url = format!("{base_url}/{filename}");
        let content = crate::platform::dom::read_bundled_text_asset(&asset_url).await?;
        if let Ok(mut cache) = notes_cache().lock() {
            cache.insert(filename, content.clone());
        }
        Ok(Some(content))
    }
}
