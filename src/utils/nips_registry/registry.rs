//! Dioxus bundled-asset loader for the supported-spec markdown files.
//!
//! Pure spec metadata (`SpecType`, `SupportedSpec`, `SUPPORTED_SPECS`, `find`,
//! `upstream_url_for`) lives in `nostrblue_protocol::nips_registry::registry`
//! and is re-exported here unchanged.

pub use nostrblue_core::utils::nips_registry::registry::*;

use dioxus::prelude::*;

/// External bundled directory containing the 157 per-spec markdown/AsciiDoc files.
/// Keeps ~1 MiB of documentation out of the compiled WASM `.rodata` section while
/// working across web (`fetch`), desktop (bundle fs), and Android (`AssetManager`).
static NIPS_DOCS_DIR: Asset = asset!("/assets/docs/nips");

/// Resolved URL of the bundled `/assets/docs/nips` asset directory, registered
/// with `nostrblue-core` at startup so extracted crates can lazy-load spec docs.
pub fn docs_dir_url() -> String {
    NIPS_DOCS_DIR.to_string()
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
        assert_eq!(referenced.len(), 157, "expected 157 spec markdown files");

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
