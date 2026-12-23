//! Dioxus bundled-asset loader for the supported-spec markdown files.
//!
//! Pure spec metadata (`SpecType`, `SupportedSpec`, `SUPPORTED_SPECS`, `find`,
//! `upstream_url_for`) lives in `nostrblue_protocol::nips_registry::registry`
//! and is re-exported here unchanged.

pub use nostrblue_protocol::nips_registry::registry::*;

use dioxus::prelude::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// External bundled directory containing the 155 per-spec markdown/AsciiDoc files.
/// Keeps ~1 MiB of documentation out of the compiled WASM `.rodata` section while
/// working across web (`fetch`), desktop (bundle fs), and Android (`AssetManager`).
static NIPS_DOCS_DIR: Asset = asset!("/assets/docs/nips");

static NOTES_CACHE: OnceLock<Mutex<HashMap<&'static str, String>>> = OnceLock::new();

fn notes_cache() -> &'static Mutex<HashMap<&'static str, String>> {
    NOTES_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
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
    let asset_url = format!("{NIPS_DOCS_DIR}/{filename}");
    let content = crate::platform::dom::read_bundled_text_asset(&asset_url).await?;
    if let Ok(mut cache) = notes_cache().lock() {
        cache.insert(filename, content.clone());
    }
    Ok(Some(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_notes_files_exist_and_are_synced_on_disk() {
        use std::collections::HashSet;
        use std::path::Path;

        let docs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/docs/nips");
        assert!(docs_dir.is_dir(), "assets/docs/nips directory missing");

        let mut referenced = HashSet::new();
        for spec in SUPPORTED_SPECS.iter() {
            if let Some(file) = spec.notes_file {
                assert!(
                    referenced.insert(file),
                    "duplicate notes_file entry in SUPPORTED_SPECS: {file}"
                );
                let full_path = docs_dir.join(file);
                let text = std::fs::read_to_string(&full_path).unwrap_or_else(|e| {
                    panic!("missing or unreadable spec doc {}: {e}", full_path.display())
                });
                assert!(
                    !text.trim().is_empty(),
                    "spec doc {} is empty",
                    full_path.display()
                );
            }
        }
        assert_eq!(referenced.len(), 155, "expected 155 spec markdown files");

        let mut on_disk = HashSet::new();
        for entry in std::fs::read_dir(&docs_dir).expect("read assets/docs/nips") {
            let entry = entry.expect("dir entry");
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "README.md" || !name.ends_with(".md") {
                continue;
            }
            on_disk.insert(name);
        }
        let orphans: Vec<&String> = on_disk
            .iter()
            .filter(|name| !referenced.contains(name.as_str()))
            .collect();
        assert!(
            orphans.is_empty(),
            "unreferenced markdown files in assets/docs/nips: {orphans:?}"
        );
    }
}
