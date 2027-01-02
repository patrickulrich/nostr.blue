//! Resource-bounded cross-platform lookahead prefetch engine, rolling
//! throughput estimator, declarative slot URL registry, and (on `native`)
//! ephemeral authenticated loopback HTTP Range/206 server for `/videos/verts`.
//!
//! Design invariants:
//! - Strictly 1 concurrent background download at a time (`concurrency = 1`).
//! - Active playback (`index`) always preempts speculative lookahead.
//! - Auto-throttles on Android metered cellular, browser `saveData` / `2g` / `3g`,
//!   low measured throughput (`< 1.5 Mbps`), native full SOCKS5/Tor proxy, and
//!   hidden tab / backgrounded Activity.
//! - Hard per-clip byte cap (`12 MiB` unmetered, `6 MiB` metered) and rolling
//!   LRU storage ceiling (`48 MiB` / 12 clips on Web Cache API; `80 MiB` / 16
//!   clips on native `cache_dir`).
//! - Declarative slot URL registry (`VERTS_SLOT_OVERRIDE_URLS`) so Dioxus
//!   `VideoSurface` owns `<video src>` cleanly without VDOM/JS fights.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::memory_trim::TrimLevel;
use crate::stores::ui::settings_store::VertsPrefetchMode;
use dioxus::prelude::*;
use nostrblue_protocol::video_kinds::BandwidthTier;
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};

pub const UNMETERED_MAX_CLIP_BYTES: usize = 12 * 1024 * 1024;
pub const METERED_MAX_CLIP_BYTES: usize = 6 * 1024 * 1024;
pub const DEFAULT_BANDWIDTH_MBPS: f64 = 3.0;
const BANDWIDTH_WINDOW_SAMPLES: usize = 10;
const MIN_SAMPLE_BYTES: u64 = 64 * 1024;
const SLOT_OVERRIDE_CAP: usize = 64;

/// Declarative `remote_url -> local_playable_url` map (`blob:` on Web,
/// authenticated `127.0.0.1:{port}/{token}/{key}` on native).
///
/// Cleared on logout via [`clear_prefetch_cache`] and classified in
/// `src/stores/account_reset.rs`.
pub static VERTS_SLOT_OVERRIDE_URLS: GlobalEntityStore<String, String> =
    Global::new(|| EntityMap::new(SLOT_OVERRIDE_CAP));

static BANDWIDTH_SAMPLES_MBPS: LazyLock<Mutex<VecDeque<f64>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(BANDWIDTH_WINDOW_SAMPLES)));

/// Resolved lookahead prefetch budget for the current runtime conditions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefetchPolicy {
    pub enabled: bool,
    pub lookahead_depth: usize,
    pub max_clip_bytes: usize,
}

/// Pure adaptive prefetch policy matrix shared across Web, Desktop, and Android.
pub fn evaluate_prefetch_policy(
    mode: VertsPrefetchMode,
    metered: bool,
    save_data: bool,
    effective_type: &str,
    estimated_mbps: f64,
    full_proxy_active: bool,
    foreground: bool,
) -> PrefetchPolicy {
    let eff = effective_type.trim().to_ascii_lowercase();
    if !foreground
        || mode == VertsPrefetchMode::Off
        || save_data
        || full_proxy_active
        || matches!(eff.as_str(), "slow-2g" | "2g")
        || estimated_mbps < 1.5
    {
        return PrefetchPolicy {
            enabled: false,
            lookahead_depth: 0,
            max_clip_bytes: 0,
        };
    }

    if mode == VertsPrefetchMode::WifiOnly && (metered || eff == "3g") {
        return PrefetchPolicy {
            enabled: false,
            lookahead_depth: 0,
            max_clip_bytes: 0,
        };
    }

    if metered || eff == "3g" || estimated_mbps < 3.5 {
        return PrefetchPolicy {
            enabled: true,
            lookahead_depth: 2,
            max_clip_bytes: METERED_MAX_CLIP_BYTES,
        };
    }

    PrefetchPolicy {
        enabled: true,
        lookahead_depth: 4,
        max_clip_bytes: UNMETERED_MAX_CLIP_BYTES,
    }
}

/// Record a completed prefetch download sample (`>= 64 KiB`) into the rolling
/// 10-sample throughput estimator.
pub fn record_prefetch_sample(bytes: u64, elapsed_ms: u64) {
    if bytes < MIN_SAMPLE_BYTES || elapsed_ms == 0 {
        return;
    }
    let bits_per_sec = (bytes as f64 * 8.0) / (elapsed_ms as f64 / 1000.0);
    let mbps = (bits_per_sec / 1_000_000.0).clamp(0.1, 500.0);
    let mut guard = BANDWIDTH_SAMPLES_MBPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() >= BANDWIDTH_WINDOW_SAMPLES {
        guard.pop_front();
    }
    guard.push_back(mbps);
}

/// Rolling average estimated throughput in Mbps (defaults to `3.0 Mbps`).
pub fn estimated_bandwidth_mbps() -> f64 {
    let guard = BANDWIDTH_SAMPLES_MBPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_empty() {
        return DEFAULT_BANDWIDTH_MBPS;
    }
    let sum: f64 = guard.iter().copied().sum();
    sum / guard.len() as f64
}

/// Convert the current throughput estimate into a [`BandwidthTier`] for
/// multi-rendition NIP-71 MP4 selection.
pub fn current_bandwidth_tier() -> BandwidthTier {
    let mbps = estimated_bandwidth_mbps();
    if mbps < 2.0 {
        BandwidthTier::Low
    } else if mbps < 4.0 {
        BandwidthTier::Medium
    } else {
        BandwidthTier::High
    }
}

/// Reset the rolling throughput samples (used on logout or unit tests).
pub fn reset_bandwidth_samples() {
    BANDWIDTH_SAMPLES_MBPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Reactively look up a cached/override local playable URL for `remote_url`.
pub fn lookup_slot_override_url(remote_url: &str) -> Option<String> {
    if remote_url.is_empty() {
        return None;
    }
    #[cfg(feature = "native")]
    if let Some(native_hit) = native_engine::lookup_cached_loopback_url(remote_url) {
        return Some(native_hit);
    }
    VERTS_SLOT_OVERRIDE_URLS.resolve().get_tracked(remote_url)
}

/// Record a declarative local override URL (`blob:` on Web, loopback on native).
pub fn set_slot_override_url(remote_url: String, local_url: String) {
    if remote_url.is_empty() || local_url.is_empty() {
        return;
    }
    VERTS_SLOT_OVERRIDE_URLS
        .resolve()
        .insert_entry(remote_url, local_url);
}

/// Remove a declarative override URL once its slot is evicted/revoked.
pub fn remove_slot_override_url(remote_url: &str) {
    if remote_url.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    VERTS_SLOT_OVERRIDE_URLS
        .resolve()
        .remove_entry(remote_url);
}

/// Remove a declarative override URL only if it still points to `expected_local_url`,
/// preventing a delayed LRU eviction notice from wiping a freshly re-materialized `blob:` URL.
pub fn remove_slot_override_if_matches(remote_url: &str, expected_local_url: &str) {
    if remote_url.is_empty()
        || expected_local_url.is_empty()
        || dioxus::core::Runtime::try_current().is_none()
    {
        return;
    }
    let store = VERTS_SLOT_OVERRIDE_URLS.resolve();
    if store
        .peek_entry(remote_url)
        .is_some_and(|cur| cur == expected_local_url)
    {
        store.remove_entry(remote_url);
    }
}

/// Clear ephemeral Web `blob:` entries from `VERTS_SLOT_OVERRIDE_URLS` when a
/// Verts stage unmounts and revokes its object URLs (preserving native loopback entries).
pub fn clear_ephemeral_blob_overrides() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    VERTS_SLOT_OVERRIDE_URLS
        .resolve()
        .retain_entries(|_, v| !v.starts_with("blob:"));
}

/// One sequential lookahead prefetch request (`progressive MP4/WebM` only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefetchTarget {
    pub url: String,
    pub declared_size_bytes: Option<u64>,
    pub max_clip_bytes: usize,
}

/// Schedule or cancel native lookahead downloads (no-op on `web`, where
/// `public/verts-stage.js` drives Cache API lookahead over the stage bridge).
pub fn sync_native_prefetch(targets: Vec<PrefetchTarget>, paused: bool, abort_in_flight: bool) {
    #[cfg(feature = "native")]
    {
        native_engine::sync_queue(targets, paused, abort_in_flight);
    }
    #[cfg(not(feature = "native"))]
    {
        let _ = (targets, paused, abort_in_flight);
    }
}

/// Abort any in-flight native prefetch without clearing completed cached files.
pub fn cancel_in_flight_prefetch() {
    #[cfg(feature = "native")]
    {
        native_engine::cancel_active();
    }
}

/// Respond to OS / runtime memory pressure trim hooks (`lifecycle::register_vertical_trim_hook`).
pub fn trim_prefetch_cache(level: TrimLevel) {
    #[cfg(feature = "native")]
    {
        native_engine::trim(level);
    }
    #[cfg(feature = "web")]
    {
        if matches!(level, TrimLevel::Critical) {
            VERTS_SLOT_OVERRIDE_URLS.resolve().clear_entries();
            let _ = dioxus::document::eval(
                "if (window.vertsStage && window.vertsStage.trimAllCaches) { window.vertsStage.trimAllCaches(true); }",
            );
        } else {
            let _ = dioxus::document::eval(
                "if (window.vertsStage && window.vertsStage.trimAllCaches) { window.vertsStage.trimAllCaches(false); }",
            );
        }
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = level;
    }
}

/// Clear all prefetch caches, cancel transfers, and wipe slot URL overrides (logout).
pub fn clear_prefetch_cache() {
    reset_bandwidth_samples();
    if dioxus::core::Runtime::try_current().is_some() {
        VERTS_SLOT_OVERRIDE_URLS.resolve().clear_entries();
    }
    #[cfg(feature = "native")]
    {
        native_engine::clear_all();
    }
    #[cfg(feature = "web")]
    {
        if dioxus::core::Runtime::try_current().is_some() {
            let _ = dioxus::document::eval(
                "if (window.vertsStage && window.vertsStage.clearAllCaches) { window.vertsStage.clearAllCaches(); }",
            );
        }
    }
}

#[cfg(feature = "native")]
mod native_engine {
    use super::{record_prefetch_sample, PrefetchTarget};
    use crate::platform::http::{
        is_full_proxy_active, is_proxy_active, redirect_following_http_client,
        validate_media_download_url,
    };
    use crate::stores::memory_trim::TrimLevel;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::{Component, Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex, OnceLock};
    use std::time::Duration;

    const MAX_NATIVE_CACHE_BYTES: u64 = 80 * 1024 * 1024;
    const MAX_NATIVE_CACHE_ENTRIES: usize = 16;
    const IDLE_STALL_TIMEOUT: Duration = Duration::from_secs(8);
    const PER_CLIP_TIMEOUT: Duration = Duration::from_secs(20);
    const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(10);
    const STREAM_CHUNK: usize = 64 * 1024;
    const MAX_HEADER_BYTES: usize = 8 * 1024;
    const MAX_ACTIVE_CONNS: usize = 24;

    static SERVER_PORT: AtomicU16 = AtomicU16::new(0);
    static SERVER_STARTING: AtomicBool = AtomicBool::new(false);
    static CACHE_ROOT: OnceLock<PathBuf> = OnceLock::new();
    static SESSION_TOKEN: OnceLock<String> = OnceLock::new();
    static ACTIVE_CONNS: AtomicUsize = AtomicUsize::new(0);
    static WORKER_GEN: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Debug)]
    struct CachedClip {
        filename: String,
        size_bytes: u64,
        last_used_ms: u64,
    }

    static INDEX: LazyLock<Mutex<HashMap<String, CachedClip>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static COOLDOWNS: LazyLock<Mutex<HashMap<String, u64>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    fn cache_dir_path() -> PathBuf {
        crate::platform::storage::cache_dir()
            .join("nostr-blue")
            .join("verts-prefetch")
    }

    fn url_to_filename(url: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        let digest = hex::encode(hasher.finalize());
        let path_part = url
            .split('#')
            .next()
            .unwrap_or(url)
            .split('?')
            .next()
            .unwrap_or(url)
            .to_ascii_lowercase();
        let ext = if path_part.ends_with(".webm") {
            "webm"
        } else if path_part.ends_with(".mov") {
            "mov"
        } else {
            "mp4"
        };
        format!("{digest}.{ext}")
    }

    pub(super) fn session_token() -> &'static str {
        SESSION_TOKEN.get_or_init(|| {
            let mut bytes = [0u8; 16];
            getrandom::getrandom(&mut bytes)
                .expect("OS CSPRNG unavailable for verts prefetch session token");
            hex::encode(bytes)
        })
    }

    fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    pub(super) fn strip_session_token<'a>(url_path: &'a str, expected: &str) -> Option<&'a str> {
        let trimmed = url_path.trim_start_matches('/');
        let (cand, rest) = trimmed.split_once('/')?;
        if !expected.is_empty() && constant_time_eq(cand.as_bytes(), expected.as_bytes()) {
            Some(rest)
        } else {
            None
        }
    }

    /// Strict path-component containment rejecting traversal, NULs, and symlinks outside `root`.
    pub(super) fn resolve_path(root: &Path, url_path: &str) -> Option<PathBuf> {
        let decoded = urlencoding::decode(url_path.trim_start_matches('/')).ok()?;
        let decoded = decoded.as_ref();
        if decoded.is_empty()
            || decoded.contains('\\')
            || decoded.contains('\0')
            || decoded.starts_with('/')
        {
            return None;
        }
        let mut rel = PathBuf::new();
        for comp in Path::new(decoded).components() {
            match comp {
                Component::Normal(seg) => rel.push(seg),
                Component::CurDir
                | Component::ParentDir
                | Component::RootDir
                | Component::Prefix(_) => return None,
            }
        }
        if rel.as_os_str().is_empty() {
            return None;
        }
        let canonical_root = root.canonicalize().ok()?;
        let canonical = root.join(&rel).canonicalize().ok()?;
        if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
            return None;
        }
        Some(canonical)
    }

    struct ConnPermit;
    impl ConnPermit {
        fn try_acquire() -> Option<Self> {
            let mut cur = ACTIVE_CONNS.load(Ordering::Acquire);
            loop {
                if cur >= MAX_ACTIVE_CONNS {
                    return None;
                }
                match ACTIVE_CONNS.compare_exchange_weak(
                    cur,
                    cur + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return Some(Self),
                    Err(actual) => cur = actual,
                }
            }
        }
    }
    impl Drop for ConnPermit {
        fn drop(&mut self) {
            ACTIVE_CONNS.fetch_sub(1, Ordering::AcqRel);
        }
    }

    struct StartingGuard;
    impl Drop for StartingGuard {
        fn drop(&mut self) {
            SERVER_STARTING.store(false, Ordering::SeqCst);
        }
    }

    fn sweep_orphan_parts(root: &Path) {
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("part") {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }

    fn ensure_server_started() -> Option<u16> {
        let port = SERVER_PORT.load(Ordering::SeqCst);
        if port != 0 {
            return Some(port);
        }
        if SERVER_STARTING.swap(true, Ordering::SeqCst) {
            for _ in 0..40 {
                let p = SERVER_PORT.load(Ordering::SeqCst);
                if p != 0 {
                    return Some(p);
                }
                if !SERVER_STARTING.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let p = SERVER_PORT.load(Ordering::SeqCst);
            return (p != 0).then_some(p);
        }
        let _guard = StartingGuard;
        let root = cache_dir_path();
        if std::fs::create_dir_all(&root).is_err() {
            return None;
        }
        sweep_orphan_parts(&root);
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        let _ = session_token();
        let _ = CACHE_ROOT.set(root);

        std::thread::Builder::new()
            .name("verts-prefetch-http".to_string())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let Some(permit) = ConnPermit::try_acquire() else {
                        let _ = stream.set_write_timeout(Some(SERVER_IO_TIMEOUT));
                        let mut s = stream;
                        write_status(&mut s, 503, "Service Unavailable");
                        continue;
                    };
                    let _ = std::thread::Builder::new()
                        .name("verts-prefetch-conn".to_string())
                        .spawn(move || {
                            let _permit = permit;
                            handle_conn(stream);
                        });
                }
            })
            .ok()?;

        SERVER_PORT.store(port, Ordering::SeqCst);
        Some(port)
    }

    fn allowed_cors_origin(origin: Option<&str>) -> Option<&'static str> {
        match origin.map(str::trim) {
            Some("dioxus://index.html") => Some("dioxus://index.html"),
            Some("https://dioxus.localhost") => Some("https://dioxus.localhost"),
            Some("http://dioxus.localhost") => Some("http://dioxus.localhost"),
            Some(o) if o.starts_with("http://127.0.0.1:") || o == "http://127.0.0.1" => Some("*"),
            Some(o) if o.starts_with("http://localhost:") || o == "http://localhost" => Some("*"),
            _ => None,
        }
    }

    fn content_type_for(path: &Path) -> &'static str {
        match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            _ => "video/mp4",
        }
    }

    fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
        if total == 0 {
            return None;
        }
        let spec = header.trim().strip_prefix("bytes=")?;
        if spec.contains(',') {
            return None;
        }
        let (start_s, end_s) = spec.split_once('-')?;
        if start_s.is_empty() {
            let suffix: u64 = end_s.trim().parse().ok()?;
            if suffix == 0 {
                return None;
            }
            let start = total.saturating_sub(suffix);
            Some((start, total - 1))
        } else {
            let start: u64 = start_s.trim().parse().ok()?;
            if start >= total {
                return None;
            }
            let end = if end_s.trim().is_empty() {
                total - 1
            } else {
                end_s.trim().parse::<u64>().ok()?.min(total - 1)
            };
            (end >= start).then_some((start, end))
        }
    }

    fn write_status(stream: &mut TcpStream, code: u16, reason: &str) {
        let _ = write!(
            stream,
            "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }

    fn handle_conn(mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(SERVER_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SERVER_IO_TIMEOUT));
        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 512];
        while buf.len() < MAX_HEADER_BYTES {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => return,
            }
        }
        let header_text = String::from_utf8_lossy(&buf);
        let mut lines = header_text.lines();
        let Some(req_line) = lines.next() else {
            return;
        };
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let raw_target = parts.next().unwrap_or("");
        let path_only = raw_target.split('?').next().unwrap_or(raw_target);

        let mut range_hdr: Option<String> = None;
        let mut origin_hdr: Option<String> = None;
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("range") {
                    range_hdr = Some(v.trim().to_string());
                } else if k.eq_ignore_ascii_case("origin") {
                    origin_hdr = Some(v.trim().to_string());
                }
            }
        }

        let cors = allowed_cors_origin(origin_hdr.as_deref());
        if method == "OPTIONS" {
            let cors_line = cors
                .map(|o| {
                    format!(
                        "Access-Control-Allow-Origin: {o}\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range\r\n"
                    )
                })
                .unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 204 No Content\r\n{cors_line}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            return;
        }
        if method != "GET" && method != "HEAD" {
            write_status(&mut stream, 405, "Method Not Allowed");
            return;
        }
        let Some(rel_path) = strip_session_token(path_only, session_token()) else {
            write_status(&mut stream, 403, "Forbidden");
            return;
        };
        let Some(root) = CACHE_ROOT.get() else {
            write_status(&mut stream, 503, "Service Unavailable");
            return;
        };
        let Some(file_path) = resolve_path(root, rel_path) else {
            write_status(&mut stream, 404, "Not Found");
            return;
        };
        let Ok(mut file) = std::fs::File::open(&file_path) else {
            write_status(&mut stream, 404, "Not Found");
            return;
        };
        let Ok(meta) = file.metadata() else {
            write_status(&mut stream, 500, "Internal Server Error");
            return;
        };
        let total_len = meta.len();
        let ct = content_type_for(&file_path);
        let cors_line = cors
            .map(|o| format!("Access-Control-Allow-Origin: {o}\r\n"))
            .unwrap_or_default();

        let (status, start, end) = if let Some(ref rh) = range_hdr {
            match parse_byte_range(rh, total_len) {
                Some((s, e)) => ("206 Partial Content", s, e),
                None => {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 416 Range Not Satisfiable\r\n{cors_line}Content-Range: bytes */{total_len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
            }
        } else if total_len == 0 {
            ("200 OK", 0, 0)
        } else {
            ("200 OK", 0, total_len - 1)
        };

        let send_len = if total_len == 0 {
            0
        } else {
            end.saturating_sub(start).saturating_add(1)
        };
        let range_line = if status.starts_with("206") {
            format!("Content-Range: bytes {start}-{end}/{total_len}\r\n")
        } else {
            String::new()
        };
        let header = format!(
            "HTTP/1.1 {status}\r\n{cors_line}Content-Type: {ct}\r\nAccept-Ranges: bytes\r\n{range_line}Content-Length: {send_len}\r\nCache-Control: private, max-age=300\r\nConnection: close\r\n\r\n"
        );
        if stream.write_all(header.as_bytes()).is_err() || method == "HEAD" || send_len == 0 {
            return;
        }
        if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut remaining = send_len;
        let mut io_buf = vec![0u8; STREAM_CHUNK];
        while remaining > 0 {
            let to_read = (remaining as usize).min(io_buf.len());
            match file.read(&mut io_buf[..to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    if stream.write_all(&io_buf[..n]).is_err() {
                        break;
                    }
                    remaining = remaining.saturating_sub(n as u64);
                }
                Err(_) => break,
            }
        }
    }

    pub(super) fn lookup_cached_loopback_url(remote_url: &str) -> Option<String> {
        let now = crate::platform::timestamp::now_millis();
        let filename = {
            let mut idx = INDEX.lock().unwrap_or_else(|e| e.into_inner());
            let entry = idx.get_mut(remote_url)?;
            entry.last_used_ms = now;
            entry.filename.clone()
        };
        let root = CACHE_ROOT.get().cloned().unwrap_or_else(cache_dir_path);
        if !root.join(&filename).is_file() {
            INDEX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(remote_url);
            return None;
        }
        let port = ensure_server_started()?;
        Some(format!(
            "http://127.0.0.1:{port}/{}/{filename}",
            session_token()
        ))
    }

    fn enforce_lru_limits(max_bytes: u64, max_entries: usize) {
        let root = CACHE_ROOT.get().cloned().unwrap_or_else(cache_dir_path);
        let victims: Vec<String> = {
            let mut idx = INDEX.lock().unwrap_or_else(|e| e.into_inner());
            let mut total: u64 = idx.values().map(|v| v.size_bytes).sum();
            let mut list: Vec<(String, String, u64, u64)> = idx
                .iter()
                .map(|(u, c)| (u.clone(), c.filename.clone(), c.size_bytes, c.last_used_ms))
                .collect();
            list.sort_by_key(|item| item.3);
            let mut removed = Vec::new();
            while !list.is_empty() && (list.len() > max_entries || total > max_bytes) {
                let (u, fname, sz, _) = list.remove(0);
                idx.remove(&u);
                total = total.saturating_sub(sz);
                removed.push(fname);
            }
            removed
        };
        for fname in victims {
            let _ = std::fs::remove_file(root.join(fname));
        }
    }

    pub(super) fn cancel_active() {
        WORKER_GEN.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn trim(level: TrimLevel) {
        cancel_active();
        match level {
            TrimLevel::Moderate => {
                enforce_lru_limits(MAX_NATIVE_CACHE_BYTES / 2, MAX_NATIVE_CACHE_ENTRIES / 2);
            }
            TrimLevel::Critical => {
                clear_all();
            }
        }
    }

    pub(super) fn clear_all() {
        cancel_active();
        let files: Vec<String> = {
            let mut idx = INDEX.lock().unwrap_or_else(|e| e.into_inner());
            let f = idx.values().map(|c| c.filename.clone()).collect();
            idx.clear();
            f
        };
        COOLDOWNS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let root = CACHE_ROOT.get().cloned().unwrap_or_else(cache_dir_path);
        for fname in files {
            let _ = std::fs::remove_file(root.join(fname));
        }
        sweep_orphan_parts(&root);
    }

    pub(super) fn sync_queue(targets: Vec<PrefetchTarget>, paused: bool, abort_in_flight: bool) {
        if paused || targets.is_empty() || is_full_proxy_active() {
            if abort_in_flight || paused {
                cancel_active();
            }
            return;
        }
        let worker_seq = WORKER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = ensure_server_started();
        crate::platform::spawn::spawn_forever_catch_unwind("verts_native_prefetch", async move {
            run_worker(worker_seq, targets).await;
        });
    }

    async fn run_worker(worker_seq: u64, targets: Vec<PrefetchTarget>) {
        let root = CACHE_ROOT.get().cloned().unwrap_or_else(cache_dir_path);
        if tokio::fs::create_dir_all(&root).await.is_err() {
            return;
        }
        let Ok(client) = redirect_following_http_client() else {
            return;
        };

        for target in targets {
            if WORKER_GEN.load(Ordering::SeqCst) != worker_seq {
                return;
            }
            if target.max_clip_bytes == 0
                || target
                    .declared_size_bytes
                    .is_some_and(|sz| sz > target.max_clip_bytes as u64)
            {
                continue;
            }
            if lookup_cached_loopback_url(&target.url).is_some() {
                continue;
            }
            let now_ms = crate::platform::timestamp::now_millis();
            if COOLDOWNS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&target.url)
                .is_some_and(|&until| until > now_ms)
            {
                continue;
            }
            let Ok(valid_url) = validate_media_download_url(&target.url, is_proxy_active()) else {
                continue;
            };

            let started = universal_time::Instant::now();
            let filename = url_to_filename(&target.url);
            let final_path = root.join(&filename);
            let part_path = root.join(format!("{filename}.{worker_seq}.part"));

            let download_res = tokio::time::timeout(PER_CLIP_TIMEOUT, async {
                let mut resp = client
                    .get(valid_url)
                    .send()
                    .await
                    .map_err(|_| "request failed".to_string())?;
                if !resp.status().is_success() {
                    return Err(format!("HTTP {}", resp.status().as_u16()));
                }
                if let Some(cc) = resp
                    .headers()
                    .get(reqwest::header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok())
                    && cc.to_ascii_lowercase().contains("no-store")
                {
                    return Err("no-store".to_string());
                }
                if resp
                    .content_length()
                    .is_some_and(|cl| cl > target.max_clip_bytes as u64)
                {
                    return Err("oversized".to_string());
                }

                let mut file = tokio::fs::File::create(&part_path)
                    .await
                    .map_err(|_| "create part failed".to_string())?;
                let mut received: u64 = 0;
                loop {
                    if WORKER_GEN.load(Ordering::SeqCst) != worker_seq {
                        return Err("cancelled".to_string());
                    }
                    let next_chunk = tokio::time::timeout(IDLE_STALL_TIMEOUT, resp.chunk())
                        .await
                        .map_err(|_| "stall timeout".to_string())?
                        .map_err(|_| "read error".to_string())?;
                    let Some(bytes) = next_chunk else {
                        break;
                    };
                    received = received.saturating_add(bytes.len() as u64);
                    if received > target.max_clip_bytes as u64 {
                        return Err("oversized".to_string());
                    }
                    use tokio::io::AsyncWriteExt;
                    file.write_all(&bytes)
                        .await
                        .map_err(|_| "write failed".to_string())?;
                }
                use tokio::io::AsyncWriteExt;
                file.flush()
                    .await
                    .map_err(|_| "flush failed".to_string())?;
                Ok::<u64, String>(received)
            })
            .await;

            match download_res {
                Ok(Ok(received)) if received > 0 && WORKER_GEN.load(Ordering::SeqCst) == worker_seq => {
                    if tokio::fs::rename(&part_path, &final_path).await.is_ok() {
                        let elapsed_ms = started.elapsed().as_millis().max(1) as u64;
                        record_prefetch_sample(received, elapsed_ms);
                        {
                            let mut idx = INDEX.lock().unwrap_or_else(|e| e.into_inner());
                            idx.insert(
                                target.url.clone(),
                                CachedClip {
                                    filename: filename.clone(),
                                    size_bytes: received,
                                    last_used_ms: crate::platform::timestamp::now_millis(),
                                },
                            );
                        }
                        enforce_lru_limits(MAX_NATIVE_CACHE_BYTES, MAX_NATIVE_CACHE_ENTRIES);
                    } else {
                        let _ = tokio::fs::remove_file(&part_path).await;
                    }
                }
                _ => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    if WORKER_GEN.load(Ordering::SeqCst) == worker_seq {
                        COOLDOWNS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(target.url.clone(), now_ms.saturating_add(60_000));
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod server_tests {
        use super::*;

        #[test]
        fn session_token_and_path_containment_reject_traversal() {
            assert_eq!(
                strip_session_token("/abc123/clip.mp4", "abc123"),
                Some("clip.mp4")
            );
            assert_eq!(strip_session_token("/wrong/clip.mp4", "abc123"), None);
            assert_eq!(strip_session_token("/clip.mp4", "abc123"), None);

            let tmp = std::env::temp_dir().join(format!(
                "nostrblue-verts-prefetch-test-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp).expect("create temp dir");
            let clip = tmp.join("deadbeef.mp4");
            std::fs::write(&clip, b"0123456789").expect("write clip");

            assert_eq!(
                resolve_path(&tmp, "deadbeef.mp4"),
                Some(clip.canonicalize().unwrap())
            );
            assert!(resolve_path(&tmp, "../etc/passwd").is_none());
            assert!(resolve_path(&tmp, "%2e%2e/etc/passwd").is_none());
            assert!(resolve_path(&tmp, "/etc/passwd").is_none());
            assert!(resolve_path(&tmp, "a\\..\\deadbeef.mp4").is_none());
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn byte_range_parser_handles_standard_and_suffix_ranges() {
            assert_eq!(parse_byte_range("bytes=0-9", 100), Some((0, 9)));
            assert_eq!(parse_byte_range("bytes=50-", 100), Some((50, 99)));
            assert_eq!(parse_byte_range("bytes=-10", 100), Some((90, 99)));
            assert_eq!(parse_byte_range("bytes=200-300", 100), None);
            assert_eq!(parse_byte_range("bytes=0-5, 10-15", 100), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_policy_matrix_respects_metered_savedata_tor_and_background() {
        // Fast Wi-Fi / Desktop in foreground -> full 4-clip lookahead, 12 MiB cap
        let wifi = evaluate_prefetch_policy(
            VertsPrefetchMode::Auto,
            false,
            false,
            "4g",
            8.0,
            false,
            true,
        );
        assert_eq!(
            wifi,
            PrefetchPolicy {
                enabled: true,
                lookahead_depth: 4,
                max_clip_bytes: UNMETERED_MAX_CLIP_BYTES,
            }
        );

        // Metered cellular under Auto -> conservative 2-clip lookahead, 6 MiB cap
        let cell = evaluate_prefetch_policy(
            VertsPrefetchMode::Auto,
            true,
            false,
            "4g",
            8.0,
            false,
            true,
        );
        assert_eq!(
            cell,
            PrefetchPolicy {
                enabled: true,
                lookahead_depth: 2,
                max_clip_bytes: METERED_MAX_CLIP_BYTES,
            }
        );

        // WifiOnly on metered -> OFF
        assert!(
            !evaluate_prefetch_policy(
                VertsPrefetchMode::WifiOnly,
                true,
                false,
                "4g",
                12.0,
                false,
                true
            )
            .enabled
        );

        // Save-Data, 2g, slow link, full SOCKS5/Tor proxy, Off mode, or backgrounded -> OFF
        for (mode, save_data, eff, mbps, proxy, fg) in [
            (VertsPrefetchMode::Auto, true, "4g", 10.0, false, true),
            (VertsPrefetchMode::Auto, false, "2g", 10.0, false, true),
            (VertsPrefetchMode::Auto, false, "4g", 1.2, false, true),
            (VertsPrefetchMode::Auto, false, "4g", 10.0, true, true),
            (VertsPrefetchMode::Off, false, "4g", 10.0, false, true),
            (VertsPrefetchMode::Auto, false, "4g", 10.0, false, false),
        ] {
            assert!(
                !evaluate_prefetch_policy(mode, false, save_data, eff, mbps, proxy, fg).enabled
            );
        }
    }

    #[test]
    fn bandwidth_estimator_updates_rolling_window_and_tiers() {
        reset_bandwidth_samples();
        assert_eq!(current_bandwidth_tier(), BandwidthTier::Medium);

        // Small sample (< 64 KiB) is ignored
        record_prefetch_sample(16 * 1024, 100);
        assert!((estimated_bandwidth_mbps() - DEFAULT_BANDWIDTH_MBPS).abs() < 0.01);

        // 1 MiB in 1000 ms ~= 8.39 Mbps -> High
        record_prefetch_sample(1024 * 1024, 1000);
        assert_eq!(current_bandwidth_tier(), BandwidthTier::High);

        // Flush with slow samples: 128 KiB in 1000 ms ~= 1.05 Mbps -> Low
        for _ in 0..10 {
            record_prefetch_sample(128 * 1024, 1000);
        }
        assert_eq!(current_bandwidth_tier(), BandwidthTier::Low);
        reset_bandwidth_samples();
    }

    #[test]
    fn slot_override_helpers_clear_ephemeral_blobs_and_match_removals() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        VERTS_SLOT_OVERRIDE_URLS.resolve().clear_entries();
        set_slot_override_url(
            "https://cdn.example.com/a.mp4".to_string(),
            "blob:https://nostr.blue/blob-a".to_string(),
        );
        set_slot_override_url(
            "https://cdn.example.com/b.mp4".to_string(),
            "http://127.0.0.1:45678/tok/clip.mp4".to_string(),
        );

        // Mismatched expected blob URL must not remove a freshly replaced entry.
        remove_slot_override_if_matches(
            "https://cdn.example.com/a.mp4",
            "blob:https://nostr.blue/stale-blob",
        );
        assert_eq!(
            VERTS_SLOT_OVERRIDE_URLS
                .resolve()
                .peek_entry("https://cdn.example.com/a.mp4")
                .as_deref(),
            Some("blob:https://nostr.blue/blob-a")
        );

        // Clearing ephemeral blob overrides drops `blob:` while preserving native loopback entries.
        clear_ephemeral_blob_overrides();
        assert!(
            VERTS_SLOT_OVERRIDE_URLS
                .resolve()
                .peek_entry("https://cdn.example.com/a.mp4")
                .is_none()
        );
        assert_eq!(
            VERTS_SLOT_OVERRIDE_URLS
                .resolve()
                .peek_entry("https://cdn.example.com/b.mp4")
                .as_deref(),
            Some("http://127.0.0.1:45678/tok/clip.mp4")
        );

        // Matching removal drops the entry cleanly.
        remove_slot_override_if_matches(
            "https://cdn.example.com/b.mp4",
            "http://127.0.0.1:45678/tok/clip.mp4",
        );
        assert!(
            VERTS_SLOT_OVERRIDE_URLS
                .resolve()
                .peek_entry("https://cdn.example.com/b.mp4")
                .is_none()
        );
    }
}
