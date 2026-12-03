//! Platform clock.
//!
//! The JS clock is used only when actually compiling for WASM. Selecting it
//! by the `web` *feature* alone made `cargo test` (web feature on a native
//! host) reach `js_sys` and panic, which pushed callers towards
//! `std::time::SystemTime` instead — and that panics in the browser. Keep
//! this module the one clock that is safe on every target and in tests.

/// Get the current time as seconds since Unix epoch.
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
pub fn now_secs() -> u64 {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        (js_sys::Date::now() / 1000.0) as u64
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// Get the current time as milliseconds since Unix epoch.
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
pub fn now_millis() -> u64 {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_is_usable_outside_the_browser() {
        // Host-target `cargo test` builds the `web` feature; the JS clock
        // must not be reached there (it panics off-wasm).
        let secs = now_secs();
        let millis = now_millis();
        assert!(secs > 1_600_000_000, "now_secs={secs}");
        assert!(millis / 1000 <= secs + 1 && millis / 1000 + 1 >= secs);
    }

    /// Files whose non-test code may spell a std clock. Every use there
    /// sits behind a cfg that excludes `wasm32` (the wasm branch reads the
    /// JS clock), and `clippy.toml`'s `disallowed-methods` entry for
    /// `SystemTime::now` carries the matching per-site allows.
    const STD_CLOCK_SANCTIONED_FILES: &[&str] = &[
        "src/platform/timestamp.rs",
        "src/stores/nostr_client/fetching.rs",
        "src/stores/audio/radio_cache.rs",
        "src/stores/mostro/chat.rs",
        "src/stores/ui/ai_chat_store.rs",
    ];

    /// A std clock spelled in code — the type, a method on it, or a `use`
    /// that brings it into scope. Returns what was spelled.
    fn spells_std_clock(code: &str) -> Option<&'static str> {
        if code.contains("std::time::Instant") || code.contains("std::time::SystemTime") {
            return Some("std::time::Instant/SystemTime");
        }
        if let Some(rest) = code.trim_start().strip_prefix("use std::time::") {
            if rest.contains("Instant") || rest.contains("SystemTime") {
                return Some("use std::time::…Instant/SystemTime");
            }
        }
        None
    }

    /// `code` with its comment stripped: everything from the first `//`
    /// that is not part of a `://` (so a URL in a string literal does not
    /// end the code part early).
    fn strip_comment(line: &str) -> &str {
        let bytes = line.as_bytes();
        let mut i = 0;
        while let Some(pos) = line[i..].find("//") {
            let at = i + pos;
            if at == 0 || bytes[at - 1] != b':' {
                return &line[..at];
            }
            i = at + 2;
        }
        line
    }

    /// Which lines belong to a `#[cfg(test)]` module. Test code runs on the
    /// host, where std has a clock, so it is exempt. The module's extent is
    /// found by brace matching from its opening line.
    fn test_module_lines(lines: &[&str]) -> Vec<bool> {
        let mut in_test = vec![false; lines.len()];
        let is_cfg_test = |line: &str| {
            let t = line.trim_start();
            t.starts_with("#[cfg(test") || t.starts_with("#[cfg(all(test")
        };
        let mut i = 0;
        while i < lines.len() {
            if !is_cfg_test(lines[i]) {
                i += 1;
                continue;
            }
            in_test[i] = true;
            // The item may open on the attribute's own line.
            let mut j = i;
            let mut header = lines[i];
            while !header.contains('{') && j + 1 < lines.len() && !is_cfg_test(lines[j + 1]) {
                j += 1;
                header = lines[j];
                in_test[j] = true;
            }
            if !header.contains("mod ") {
                // A cfg(test) item that is not a module: nothing to exempt
                // beyond the lines already marked.
                i = j + 1;
                continue;
            }
            let mut depth =
                header.matches('{').count() as i32 - header.matches('}').count() as i32;
            let mut k = j + 1;
            while depth > 0 && k < lines.len() {
                in_test[k] = true;
                depth += lines[k].matches('{').count() as i32 - lines[k].matches('}').count() as i32;
                k += 1;
            }
            i = k;
        }
        in_test
    }

    /// No std clock outside the sanctioned files and test modules.
    ///
    /// `std::time::Instant`/`SystemTime` panic on wasm32-unknown-unknown
    /// ("time not implemented on this platform") and nothing at compile time
    /// stops a wasm-reachable path from reaching one — the first web run of
    /// the 0.8.24 remediation aborted the app from a cache stamped with
    /// `std::time::Instant::now()`. Clippy's `disallowed-methods` cannot
    /// cover `Instant`: on native targets `instant::Instant` is a type
    /// alias for it, so the lint fires on every sanctioned
    /// `instant::Instant::now()` too (see `clippy.toml`). This check is
    /// textual instead, so it also catches the *type* spelling
    /// (`checked_at: std::time::Instant`), which no method lint sees.
    #[test]
    fn no_std_clock_outside_the_sanctioned_sites() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest.join("src");
        let mut offenders = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let mut entries: Vec<_> = std::fs::read_dir(&dir)
                .expect("read src/")
                .map(|entry| entry.expect("directory entry").path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let rel = path
                    .strip_prefix(manifest)
                    .expect("source under the manifest dir")
                    .to_string_lossy()
                    .replace('\\', "/");
                let sanctioned = STD_CLOCK_SANCTIONED_FILES.contains(&rel.as_str());
                let text = std::fs::read_to_string(&path).expect("read source");
                let lines: Vec<&str> = text.lines().collect();
                let in_test = test_module_lines(&lines);
                for (i, line) in lines.iter().enumerate() {
                    if in_test[i] {
                        continue;
                    }
                    if let Some(what) = spells_std_clock(strip_comment(line)) {
                        offenders.push(format!(
                            "{rel}:{}: {what}{}: {}",
                            i + 1,
                            if sanctioned { " (sanctioned)" } else { "" },
                            line.trim()
                        ));
                    }
                }
            }
        }
        let unsanctioned: Vec<String> = offenders
            .iter()
            .filter(|o| !o.contains("(sanctioned)"))
            .cloned()
            .collect();
        assert!(
            unsanctioned.is_empty(),
            "std clock spelled outside the sanctioned sites — it panics on wasm32-unknown-unknown; \
             use `instant::Instant` (a monotonic clock) or `platform::timestamp` (wall clock), \
             or add an allow with a reason behind a cfg that excludes wasm32:\n{}",
            unsanctioned.join("\n")
        );
        // The sanctioned files still contain what they are sanctioned for:
        // a stale entry on the list is removed, not kept.
        let mut seen = std::collections::HashSet::new();
        for o in &offenders {
            seen.insert(o.split(':').next().unwrap_or("").to_string());
        }
        for file in STD_CLOCK_SANCTIONED_FILES {
            assert!(
                seen.contains(*file),
                "`{file}` is on STD_CLOCK_SANCTIONED_FILES but no longer spells a std clock — remove it"
            );
        }
    }
}
