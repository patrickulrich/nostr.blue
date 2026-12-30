use serde::de::DeserializeOwned;
use serde::Serialize;

/// Maximum serialized byte size for a single key-value entry in `platform::storage`
/// (`localStorage` on Web, `settings.json` on Native).
///
/// Browser `localStorage` is capped at ~5 MiB per origin (often measured in UTF-16
/// code units), and Native `settings.json` is rewritten on every settings change.
/// Megabyte-scale catalogs and offline datasets belong in IndexedDB / SQLite
/// (`OfflineBlobs`), never in the KV settings store.
pub const MAX_KV_VALUE_BYTES: usize = 512 * 1024;

#[cfg_attr(
    all(feature = "web", not(target_arch = "wasm32")),
    allow(dead_code)
)]
fn check_kv_value_size(key: &str, byte_len: usize) -> Result<(), String> {
    if byte_len > MAX_KV_VALUE_BYTES {
        return Err(format!(
            "storage value for '{key}' exceeds {MAX_KV_VALUE_BYTES}-byte limit ({byte_len} bytes); store large blobs in IndexedDB/SQLite instead"
        ));
    }
    Ok(())
}

#[cfg(feature = "native")]
mod native_store {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, LazyLock, Mutex, Once, RwLock};
    use std::time::Duration;

    const WRITE_COALESCE_MS: u64 = 50;

    #[derive(Default)]
    struct WriterState {
        dirty_gen: u64,
        flushed_gen: u64,
        flush_waiters: usize,
        shutdown: bool,
        last_error: Option<String>,
    }

    pub(super) struct NativeStore {
        path: PathBuf,
        data: RwLock<Option<HashMap<String, serde_json::Value>>>,
        writer_state: Mutex<WriterState>,
        writer_cv: Condvar,
        writer_started: Once,
    }

    impl NativeStore {
        pub(super) fn new(path: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                path,
                data: RwLock::new(None),
                writer_state: Mutex::new(WriterState::default()),
                writer_cv: Condvar::new(),
                writer_started: Once::new(),
            })
        }

        fn ensure_writer_started(self: &Arc<Self>) {
            self.writer_started.call_once(|| {
                let engine = Arc::clone(self);
                let _ = std::thread::Builder::new()
                    .name("nostrblue-storage-writer".to_string())
                    .spawn(move || engine.writer_loop());
            });
        }

        fn writer_loop(self: Arc<Self>) {
            loop {
                let target_gen = {
                    let mut state = self
                        .writer_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    while state.dirty_gen == state.flushed_gen && !state.shutdown {
                        state = self
                            .writer_cv
                            .wait(state)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                    if state.dirty_gen == state.flushed_gen && state.shutdown {
                        break;
                    }
                    // Coalesce rapid bursts unless an explicit flush waiter or shutdown is pending.
                    if state.flush_waiters == 0 && !state.shutdown {
                        let (next_state, _) = self
                            .writer_cv
                            .wait_timeout_while(
                                state,
                                Duration::from_millis(WRITE_COALESCE_MS),
                                |s| s.flush_waiters == 0 && !s.shutdown,
                            )
                            .unwrap_or_else(|e| e.into_inner());
                        state = next_state;
                    }
                    state.dirty_gen
                };

                let snapshot = {
                    let guard = self.data.read().unwrap_or_else(|e| e.into_inner());
                    guard.clone()
                };
                let write_err = if let Some(ref map) = snapshot {
                    match super::save_store_to(&self.path, map) {
                        Ok(()) => None,
                        Err(e) => {
                            log::warn!("platform::storage background flush failed: {e}");
                            Some(e)
                        }
                    }
                } else {
                    None
                };

                let mut state = self
                    .writer_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if target_gen > state.flushed_gen {
                    state.flushed_gen = target_gen;
                }
                state.last_error = write_err;
                self.writer_cv.notify_all();
            }
        }

        fn mark_dirty(self: &Arc<Self>) {
            self.ensure_writer_started();
            let mut state = self
                .writer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.dirty_gen = state.dirty_gen.saturating_add(1);
            self.writer_cv.notify_all();
        }

        fn ensure_loaded_for_write<'a>(
            &'a self,
        ) -> Result<std::sync::RwLockWriteGuard<'a, Option<HashMap<String, serde_json::Value>>>, String>
        {
            let mut guard = self.data.write().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                let loaded = super::load_store_from(&self.path)?;
                *guard = Some(loaded);
            }
            Ok(guard)
        }

        pub(super) fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<T, String> {
            {
                let guard = self.data.read().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = guard.as_ref() {
                    let value = map
                        .get(key)
                        .ok_or_else(|| format!("key not found: {key}"))?;
                    return serde_json::from_value(value.clone()).map_err(|e| e.to_string());
                }
            }
            // First access: populate in-memory mirror once under write lock.
            let guard = self.ensure_loaded_for_write()?;
            let map = guard
                .as_ref()
                .ok_or_else(|| format!("key not found: {key}"))?;
            let value = map
                .get(key)
                .ok_or_else(|| format!("key not found: {key}"))?;
            serde_json::from_value(value.clone()).map_err(|e| e.to_string())
        }

        pub(super) fn set<T: serde::Serialize + ?Sized>(
            self: &Arc<Self>,
            key: &str,
            value: &T,
        ) -> Result<(), String> {
            let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
            super::check_kv_value_size(key, json.len())?;
            let json_value: serde_json::Value =
                serde_json::from_str(&json).map_err(|e| e.to_string())?;
            {
                let mut guard = self.ensure_loaded_for_write()?;
                if let Some(map) = guard.as_mut() {
                    map.insert(key.to_string(), json_value);
                }
            }
            self.mark_dirty();
            Ok(())
        }

        pub(super) fn delete(self: &Arc<Self>, key: &str) -> Result<(), String> {
            let removed = {
                let mut guard = self.ensure_loaded_for_write()?;
                guard.as_mut().and_then(|map| map.remove(key)).is_some()
            };
            if removed {
                self.mark_dirty();
            }
            Ok(())
        }

        pub(super) fn delete_by_prefix(self: &Arc<Self>, prefix: &str) -> Result<(), String> {
            let changed = {
                let mut guard = self.ensure_loaded_for_write()?;
                if let Some(map) = guard.as_mut() {
                    let before = map.len();
                    map.retain(|k, _| !k.starts_with(prefix));
                    map.len() != before
                } else {
                    false
                }
            };
            if changed {
                self.mark_dirty();
            }
            Ok(())
        }

        pub(super) fn flush(self: &Arc<Self>) -> Result<(), String> {
            let mut state = self
                .writer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let target = state.dirty_gen;
            if target <= state.flushed_gen {
                return state.last_error.clone().map_or(Ok(()), Err);
            }
            self.ensure_writer_started();
            state.flush_waiters += 1;
            self.writer_cv.notify_all();
            while state.flushed_gen < target {
                state = self
                    .writer_cv
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            state.flush_waiters = state.flush_waiters.saturating_sub(1);
            state.last_error.clone().map_or(Ok(()), Err)
        }

        #[cfg(test)]
        pub(super) fn shutdown(self: &Arc<Self>) {
            let mut state = self
                .writer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            self.writer_cv.notify_all();
        }
    }

    static GLOBAL_STORE: LazyLock<Arc<NativeStore>> =
        LazyLock::new(|| NativeStore::new(super::storage_path()));

    pub(super) fn global() -> &'static Arc<NativeStore> {
        &GLOBAL_STORE
    }

    pub(super) fn load_from(path: &Path) -> Result<HashMap<String, serde_json::Value>, String> {
        match std::fs::read_to_string(path) {
            Ok(contents) => serde_json::from_str(&contents).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Flush any queued native storage writes synchronously to disk.
/// No-op on web targets where `localStorage` commits synchronously.
pub fn flush() -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        native_store::global().flush()
    }
    #[cfg(not(feature = "native"))]
    {
        Ok(())
    }
}

/// Get a value from persistent key-value storage.
#[allow(clippy::disallowed_methods, reason = "this module is the storage layer every other module goes through")]
pub fn get<T: DeserializeOwned>(key: &str) -> Result<T, String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let ls = web_sys::window()
            .ok_or_else(|| "no window object".to_string())?
            .local_storage()
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| "localStorage unavailable".to_string())?;
        let raw = ls
            .get_item(key)
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| format!("key not found: {key}"))?;
        serde_json::from_str(&raw).map_err(|e| e.to_string())
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        Err(format!("key not found (localStorage requires wasm32): {key}"))
    }
    #[cfg(feature = "native")]
    {
        native_store::global().get(key)
    }
}

/// Set a value in persistent key-value storage.
#[allow(clippy::disallowed_methods, reason = "this module is the storage layer every other module goes through")]
pub fn set<T: Serialize + ?Sized>(key: &str, value: &T) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let ls = web_sys::window()
            .ok_or_else(|| "no window object".to_string())?
            .local_storage()
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| "localStorage unavailable".to_string())?;
        let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
        check_kv_value_size(key, json.len())?;
        ls.set_item(key, &json).map_err(|e| format!("{e:?}"))
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        let _ = (key, value);
        Err("localStorage requires wasm32".to_string())
    }
    #[cfg(feature = "native")]
    {
        native_store::global().set(key, value)
    }
}

/// Delete a key from persistent storage.
#[allow(clippy::result_unit_err)]
#[allow(clippy::disallowed_methods, reason = "this module is the storage layer every other module goes through")]
pub fn delete(key: &str) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        if let Some(ls) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            let _ = ls.remove_item(key);
        }
        Ok(())
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        let _ = key;
        Ok(())
    }
    #[cfg(feature = "native")]
    {
        native_store::global().delete(key)
    }
}

/// Delete all keys whose name starts with `prefix` from persistent storage.
#[allow(
    clippy::disallowed_methods,
    reason = "this module is the storage layer every other module goes through"
)]
pub fn delete_by_prefix(prefix: &str) -> Result<(), String> {
    if prefix.is_empty() {
        return Ok(());
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        if let Some(ls) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            let matching: Vec<String> = list_local_storage_keys()
                .into_iter()
                .filter(|k| k.starts_with(prefix))
                .collect();
            for key in matching {
                let _ = ls.remove_item(&key);
            }
        }
        Ok(())
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        let _ = prefix;
        Ok(())
    }
    #[cfg(feature = "native")]
    {
        native_store::global().delete_by_prefix(prefix)
    }
}

/// Get a raw string value from storage (convenience for String values).
pub fn get_string(key: &str) -> Option<String> {
    get::<String>(key).ok()
}

/// Set a raw string value in storage (convenience for String values).
pub fn set_string(key: &str, value: &str) -> Result<(), String> {
    set(key, value)
}

/// List all keys currently stored in browser `localStorage` (used solely for
/// one-time migration of legacy plaintext secrets into the encrypted WebCrypto
/// IndexedDB vault).
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[allow(
    clippy::disallowed_methods,
    reason = "this module is the storage layer every other module goes through"
)]
pub(crate) fn list_local_storage_keys() -> Vec<String> {
    let Some(window) = web_sys::window() else {
        return Vec::new();
    };
    let Ok(Some(ls)) = window.local_storage() else {
        return Vec::new();
    };
    let Ok(len) = ls.length() else {
        return Vec::new();
    };
    let mut keys = Vec::with_capacity(len as usize);
    for idx in 0..len {
        if let Ok(Some(k)) = ls.key(idx) {
            keys.push(k);
        }
    }
    keys
}

/// Read a raw unparsed string from browser `localStorage` without JSON decoding
/// (used during legacy secret migration when older builds wrote either raw or
/// JSON-encoded strings).
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[allow(
    clippy::disallowed_methods,
    reason = "this module is the storage layer every other module goes through"
)]
pub(crate) fn get_raw_local_storage_item(key: &str) -> Option<String> {
    let window = web_sys::window()?;
    let ls = window.local_storage().ok()??;
    ls.get_item(key).ok().flatten()
}

// --- Native file-based storage backend ---

/// Get the platform config directory on native targets (delegates to `dirs::config_dir`).
#[cfg(feature = "native")]
pub fn config_dir() -> Option<std::path::PathBuf> {
    dirs::config_dir()
}

/// Get the platform-appropriate data directory.
///
/// On Android, uses JNI to call `context.getFilesDir()` since `dirs::data_dir()` returns `None`.
/// On desktop, delegates to `dirs::data_dir()` with a fallback to the current directory.
///
/// Resolved once per process and cached: the directory cannot change while
/// the app runs, and on Android every call re-attached the calling thread
/// to the JVM and issued two JNI method calls — a dozen call sites, some
/// on per-download paths.
#[cfg(feature = "native")]
pub fn data_dir() -> std::path::PathBuf {
    static DATA_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DATA_DIR
        .get_or_init(|| {
            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
            {
                #[cfg(feature = "playstore")]
                const ANDROID_FALLBACK_FILES_DIR: &str = "/data/data/com.nostr.blue/files";
                #[cfg(not(feature = "playstore"))]
                const ANDROID_FALLBACK_FILES_DIR: &str = "/data/data/com.nostr.blue.foss/files";
                get_android_files_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from(ANDROID_FALLBACK_FILES_DIR))
            }
            #[cfg(not(target_os = "android"))]
            {
                dirs::data_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
            }
        })
        .clone()
}

/// Get the platform-appropriate cache directory for ephemeral/evictable data
/// (such as shallow bare Git repository clones).
#[cfg(feature = "native")]
pub fn cache_dir() -> std::path::PathBuf {
    static CACHE_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    CACHE_DIR
        .get_or_init(|| {
            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
            {
                data_dir().join("cache")
            }
            #[cfg(not(target_os = "android"))]
            {
                dirs::cache_dir().unwrap_or_else(|| data_dir().join("cache"))
            }
        })
        .clone()
}

#[cfg(all(target_os = "android", feature = "mobile_platform"))]
fn get_android_files_dir() -> Option<std::path::PathBuf> {
    use crate::android_jni::{
        app_context, ensure_app_context_cached, get_jvm, jni_err, LOCAL_FRAME_CAPACITY,
    };

    let vm = get_jvm()?;
    let mut env = vm.attach_current_thread().ok()?;
    ensure_app_context_cached(&mut env);
    let context = app_context();

    // Call context.getFilesDir().getAbsolutePath() directly through JNI. No
    // app-class lookup here: `find_class` uses the system classloader on
    // native threads, which cannot see app classes. This can run before any
    // other JNI call in the process, so it takes nothing for granted: one
    // frame for the references it creates, and every failed call clears the
    // exception it left pending (JNI on a thread with a pending exception is
    // undefined) before degrading to `None`.
    let path: Result<Option<std::path::PathBuf>, jni::errors::Error> = env.with_local_frame(
        LOCAL_FRAME_CAPACITY,
        |env| {
            let files_dir = match env.call_method(&context, "getFilesDir", "()Ljava/io/File;", &[]) {
                Ok(value) => match value.l() {
                    Ok(dir) if !dir.is_null() => dir,
                    Ok(_) => return Ok(None),
                    Err(e) => {
                        log::debug!("JNI: getFilesDir result: {}", jni_err(env, e));
                        return Ok(None);
                    }
                },
                Err(e) => {
                    log::debug!("JNI: getFilesDir failed: {}", jni_err(env, e));
                    return Ok(None);
                }
            };
            let abs_path = match env.call_method(
                &files_dir,
                "getAbsolutePath",
                "()Ljava/lang/String;",
                &[],
            ) {
                Ok(value) => match value.l() {
                    Ok(path) if !path.is_null() => path,
                    Ok(_) => return Ok(None),
                    Err(e) => {
                        log::debug!("JNI: getAbsolutePath result: {}", jni_err(env, e));
                        return Ok(None);
                    }
                },
                Err(e) => {
                    log::debug!("JNI: getAbsolutePath failed: {}", jni_err(env, e));
                    return Ok(None);
                }
            };
            match crate::android_jni::read_optional_java_string(env, &abs_path) {
                Ok(Some(path)) => Ok(Some(std::path::PathBuf::from(path))),
                Ok(None) => Ok(None),
                Err(e) => {
                    log::debug!("JNI: reading the files dir path failed: {}", e);
                    Ok(None)
                }
            }
        },
    );
    path.unwrap_or_else(|e| {
        log::debug!("JNI: files dir lookup frame failed: {}", jni_err(&env, e));
        None
    })
}

#[cfg(feature = "native")]
fn storage_path() -> std::path::PathBuf {
    data_dir().join("nostr-blue").join("settings.json")
}

#[cfg(feature = "native")]
fn load_store_from(
    path: &std::path::Path,
) -> Result<std::collections::HashMap<String, serde_json::Value>, String> {
    native_store::load_from(path)
}

/// Atomic, owner-only write of the settings store to `path`.
///
/// Temp file + `sync_all` + rename, with the temp file created `0o600` by
/// [`write_private_file`]: the store holds nsec/ncryptsec, NWC URIs and API
/// keys, so it must never exist on disk with default permissions — not
/// even for the write→rename window.
#[cfg(feature = "native")]
fn save_store_to(
    path: &std::path::Path,
    store: &std::collections::HashMap<String, serde_json::Value>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let contents = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    write_private_file(path, contents.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Create (or replace) `path` with `contents` so that the file is
/// owner-only from its very first byte.
///
/// On unix the file is opened with `mode(0o600)` — applied by the kernel at
/// creation, so there is no window in which the secret exists with default
/// permissions (the umask can only narrow the mode further). A pre-existing
/// file is removed and recreated rather than truncated, because `mode` is
/// ignored when opening an existing file and a stale temp file (or a file
/// written by an older build with looser permissions) would otherwise keep
/// its old mode. Non-unix targets fall back to a plain exclusive create.
#[cfg(feature = "native")]
pub fn write_private_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    fn open_exclusive(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path)
    }

    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("private");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = open_exclusive(&tmp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(all(test, feature = "native", unix))]
#[allow(clippy::disallowed_methods, reason = "test-only: runs on the host, where std has a clock")]
mod tests {
    use super::*;

    /// Fresh, unique directory per test; removed on drop.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!("{label}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            TempDir(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn write_private_file_creates_owner_only_file() {
        let dir = TempDir::new("nostr-blue-storage-mode");
        let path = dir.path().join("secret.txt");
        write_private_file(&path, b"top-secret").expect("write");

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "top-secret");
        let mode = mode_of(&path);
        assert_eq!(mode & 0o077, 0, "no group/other access: mode {mode:o}");
        assert_eq!(mode & 0o600, 0o600, "owner read+write: mode {mode:o}");
    }

    /// A stale file with loose permissions (left by an older build or an
    /// interrupted write) must be replaced, not truncated in place —
    /// truncation would keep the loose mode.
    #[test]
    fn write_private_file_replaces_stale_file_and_tightens_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("nostr-blue-storage-replace");
        let path = dir.path().join("settings.json.tmp");
        std::fs::write(&path, b"stale").expect("stale write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))
            .expect("loosen stale mode");
        assert_ne!(mode_of(&path) & 0o077, 0, "precondition: stale file is world-readable");

        write_private_file(&path, b"fresh").expect("replace");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh");
        assert_eq!(mode_of(&path) & 0o077, 0, "replacement must be owner-only");
    }

    /// The settings store writer must leave an owner-only file behind —
    /// both the temp file (if the rename were interrupted) and the final
    /// renamed store.
    #[test]
    fn save_store_writes_owner_only_file_atomically() {
        let dir = TempDir::new("nostr-blue-storage-save");
        let target = dir.path().join("settings.json");

        let mut store = std::collections::HashMap::new();
        store.insert("nsec".to_string(), serde_json::Value::String("x".repeat(64)));
        save_store_to(&target, &store).expect("save");

        assert!(!target.with_extension("json.tmp").exists(), "temp file renamed away");
        let parsed: std::collections::HashMap<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert!(parsed.contains_key("nsec"));
        assert_eq!(mode_of(&target) & 0o077, 0, "renamed store must be owner-only");
    }

    #[test]
    fn native_store_mirrors_reads_and_coalesces_background_writes() {
        let dir = TempDir::new("nostr-blue-storage-mirror");
        let target = dir.path().join("settings.json");
        let store = native_store::NativeStore::new(target.clone());

        store.set("theme", &"dark").expect("set theme");
        store.set("count", &42u64).expect("set count");
        assert_eq!(store.get::<String>("theme").unwrap(), "dark");
        assert_eq!(store.get::<u64>("count").unwrap(), 42);

        store.flush().expect("flush");
        let disk_map = load_store_from(&target).expect("load flushed disk");
        assert_eq!(disk_map.get("theme"), Some(&serde_json::json!("dark")));
        assert_eq!(disk_map.get("count"), Some(&serde_json::json!(42)));
        assert_eq!(mode_of(&target) & 0o077, 0, "flushed store must be owner-only");

        store.delete("theme").expect("delete theme");
        assert!(store.get::<String>("theme").is_err());
        store.flush().expect("flush delete");
        let disk_map = load_store_from(&target).expect("load after delete");
        assert!(!disk_map.contains_key("theme"));
        store.shutdown();
    }

    #[test]
    fn native_store_rejects_oversized_kv_entries() {
        let dir = TempDir::new("nostr-blue-storage-limit");
        let target = dir.path().join("settings.json");
        let store = native_store::NativeStore::new(target.clone());

        let huge = "x".repeat(MAX_KV_VALUE_BYTES + 1);
        let err = store
            .set("huge_catalog", &huge)
            .expect_err("oversized entry must be rejected");
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        assert!(store.get::<String>("huge_catalog").is_err());

        // Normal-sized values still succeed.
        store.set("small", &"ok").expect("small value");
        assert_eq!(store.get::<String>("small").unwrap(), "ok");
        store.shutdown();
    }
}
