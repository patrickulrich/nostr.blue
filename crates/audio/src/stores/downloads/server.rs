//! Minimal localhost HTTP server for serving downloaded media and offline
//! `.pmtiles` map packs to the WebView (Linux desktop and Android).
//!
//! The WebView `<audio>` element and MapLibre/PMTiles `fetch()` cannot load
//! `file://` URLs with HTTP Range requests from the `dioxus://` / `https://dioxus.localhost`
//! origin. This server binds `127.0.0.1:{ephemeral}` and serves files under the
//! media dir with full Range/206 + loopback CORS support. It runs on a
//! dedicated std thread (local-file I/O, no async runtime needed).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

static PORT: AtomicU16 = AtomicU16::new(0);
static STARTING: AtomicBool = AtomicBool::new(false);
static MEDIA_ROOT: OnceLock<PathBuf> = OnceLock::new();
static SESSION_TOKEN: OnceLock<String> = OnceLock::new();
static ACTIVE_CONNS: AtomicUsize = AtomicUsize::new(0);

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CHUNK: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 8 * 1024;
/// Bound concurrent worker threads (WebView `<audio>` opens multiple parallel
/// range probes during seeks, so 32 gives ample headroom without unbounded spawns).
const MAX_ACTIVE_CONNS: usize = 32;

/// Per-process random 128-bit hex token required as the first URL path segment
/// (`/{token}/{file}`) so other local processes on `127.0.0.1` cannot enumerate
/// or read the user's downloaded media library.
pub fn session_token() -> &'static str {
    SESSION_TOKEN.get_or_init(|| {
        let mut bytes = [0u8; 16];
        getrandom::getrandom(&mut bytes)
            .expect("OS CSPRNG unavailable for local media server session token");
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

fn strip_session_token<'a>(url_path: &'a str, expected_token: &str) -> Option<&'a str> {
    let trimmed = url_path.trim_start_matches('/');
    let (candidate, rest) = trimmed.split_once('/')?;
    if !expected_token.is_empty() && constant_time_eq(candidate.as_bytes(), expected_token.as_bytes()) {
        Some(rest)
    } else {
        None
    }
}

struct ConnPermit;

impl ConnPermit {
    fn try_acquire() -> Option<Self> {
        let mut current = ACTIVE_CONNS.load(Ordering::Acquire);
        loop {
            if current >= MAX_ACTIVE_CONNS {
                return None;
            }
            match ACTIVE_CONNS.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        ACTIVE_CONNS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// RAII guard ensuring `STARTING` is always cleared even on early return or panic.
struct StartingGuard;

impl Drop for StartingGuard {
    fn drop(&mut self) {
        STARTING.store(false, Ordering::SeqCst);
    }
}

/// Ensure the server is running, returning its port. Returns `None` when the
/// media root cannot be determined or binding fails.
pub fn ensure_started() -> Option<u16> {
    let port = PORT.load(Ordering::SeqCst);
    if port != 0 {
        return Some(port);
    }
    if STARTING.swap(true, Ordering::SeqCst) {
        // Another thread is binding; wait briefly for it.
        for _ in 0..50 {
            let port = PORT.load(Ordering::SeqCst);
            if port != 0 {
                return Some(port);
            }
            if !STARTING.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        return (PORT.load(Ordering::SeqCst) != 0).then(|| PORT.load(Ordering::SeqCst));
    }
    let _starting_guard = StartingGuard;
    let port = PORT.load(Ordering::SeqCst);
    if port != 0 {
        return Some(port);
    }
    let root = super::resolver::media_dir();
    if std::fs::create_dir_all(&root).is_err() {
        log::error!("Failed to create media dir: {}", root.display());
        return None;
    }
    let listener = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(l) => l,
        Err(e) => {
            log::error!("Failed to bind media server: {}", e);
            return None;
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            log::error!("Failed to resolve media server local_addr: {}", e);
            return None;
        }
    };
    let _ = session_token();
    let _ = MEDIA_ROOT.set(root);
    // Spawn the accept thread BEFORE publishing `PORT` so callers never receive a
    // non-zero port if thread creation fails.
    if let Err(e) = std::thread::Builder::new()
        .name("media-server".to_string())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(mut stream) => {
                        let Some(permit) = ConnPermit::try_acquire() else {
                            let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
                            write_simple(&mut stream, 503, "Service Unavailable", b"");
                            continue;
                        };
                        // Per-connection thread bounded by `MAX_ACTIVE_CONNS`:
                        // each response streams its range without head-of-line
                        // blocking parallel WebView `<audio>` range probes.
                        if std::thread::Builder::new()
                            .name("media-conn".to_string())
                            .spawn(move || {
                                let _permit = permit;
                                handle_conn(stream);
                            })
                            .is_err()
                        {
                            log::warn!("Media server failed to spawn connection worker");
                        }
                    }
                    Err(e) => {
                        log::warn!("Media server accept error: {}", e);
                    }
                }
            }
        })
    {
        log::error!("Failed to spawn media server thread: {}", e);
        return None;
    }
    PORT.store(port, Ordering::SeqCst);
    log::info!("Media server listening on 127.0.0.1:{}", port);
    Some(port)
}

/// Build a session-tokened loopback URL for a relative POSIX path under `media_dir()`.
pub fn local_url_for_rel(rel_posix: &str) -> Option<String> {
    let port = ensure_started()?;
    let token = session_token();
    let encoded = rel_posix
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if encoded.is_empty() {
        return None;
    }
    Some(format!("http://127.0.0.1:{port}/{token}/{encoded}"))
}

fn handle_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    // Bound writes too: a stalled reader must not wedge the connection
    // thread indefinitely (the read timeout alone doesn't cover the
    // file-streaming direction).
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Some((method, path, range_header)) = read_request(&mut stream) else {
        return;
    };
    if method != "GET" && method != "HEAD" && method != "OPTIONS" {
        write_simple(&mut stream, 405, "Method Not Allowed", b"");
        return;
    }
    let Some(root) = MEDIA_ROOT.get() else {
        write_simple(&mut stream, 500, "Internal Server Error", b"");
        return;
    };
    let Some(relative_path) = strip_session_token(&path, session_token()) else {
        write_simple(&mut stream, 403, "Forbidden", b"");
        return;
    };
    if method == "OPTIONS" {
        let resp = concat!(
            "HTTP/1.1 204 No Content\r\n",
            "Access-Control-Allow-Origin: *\r\n",
            "Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n",
            "Access-Control-Allow-Headers: Range, If-Match, If-None-Match\r\n",
            "Access-Control-Expose-Headers: Content-Range, Content-Length, Accept-Ranges, ETag\r\n",
            "Access-Control-Max-Age: 86400\r\n",
            "Content-Length: 0\r\n",
            "Connection: close\r\n\r\n",
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        return;
    }
    let Some(file_path) = resolve_path(root, relative_path) else {
        write_simple(&mut stream, 404, "Not Found", b"");
        return;
    };
    let Ok(meta) = std::fs::metadata(&file_path) else {
        write_simple(&mut stream, 404, "Not Found", b"");
        return;
    };
    if !meta.is_file() {
        write_simple(&mut stream, 404, "Not Found", b"");
        return;
    }
    let total = meta.len();
    if total == 0 {
        // Empty file: advertise zero bytes up front. Computing a range over
        // a zero-length file yields a phantom Content-Length of 1 that the
        // send loop can never deliver, leaving the client waiting.
        write_simple(&mut stream, 200, "OK", b"");
        return;
    }
    let mime = content_type(&file_path);

    let (status, start, end) = match parse_range(&range_header, total) {
        Some(range) => range,
        None => (200, 0, total.saturating_sub(1)),
    };

    let mut header = Vec::with_capacity(256);
    let status_line = match status {
        206 => "HTTP/1.1 206 Partial Content",
        416 => "HTTP/1.1 416 Range Not Satisfiable",
        _ => "HTTP/1.1 200 OK",
    };
    header.extend_from_slice(status_line.as_bytes());
    header.extend_from_slice(b"\r\nContent-Type: ");
    header.extend_from_slice(mime.as_bytes());
    header.extend_from_slice(b"\r\nAccept-Ranges: bytes");
    header.extend_from_slice(b"\r\nAccess-Control-Allow-Origin: *");
    header.extend_from_slice(
        b"\r\nAccess-Control-Expose-Headers: Content-Range, Content-Length, Accept-Ranges, ETag",
    );
    header.extend_from_slice(format!("\r\nETag: \"{total}\"").as_bytes());
    if status == 416 {
        header.extend_from_slice(
            format!("\r\nContent-Range: bytes */{total}\r\nContent-Length: 0").as_bytes(),
        );
        let _ = stream.write_all(&header);
        let _ = stream.write_all(b"\r\n\r\n");
        return;
    }
    let Some(length) = end.checked_sub(start).and_then(|d| d.checked_add(1)) else {
        write_simple(&mut stream, 416, "Range Not Satisfiable", b"");
        return;
    };
    if status == 206 {
        header.extend_from_slice(
            format!("\r\nContent-Range: bytes {start}-{end}/{total}").as_bytes(),
        );
    }
    header.extend_from_slice(format!("\r\nContent-Length: {length}").as_bytes());
    header.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
    if stream.write_all(&header).is_err() {
        return;
    }
    if method == "HEAD" {
        return;
    }
    let Ok(mut file) = std::fs::File::open(&file_path) else {
        return;
    };
    if std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut remaining = length as usize;
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 {
        let to_read = remaining.min(CHUNK);
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n;
            }
            Err(_) => break,
        }
    }
    let _ = stream.flush();
}

/// Read one HTTP request with a bounded total header deadline and buffered reads
/// (preventing Slowloris / byte-by-byte trickle DoS); returns `(method, path, range_header)`.
fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline_ms =
        crate::platform::timestamp::now_millis().saturating_add(READ_TIMEOUT.as_millis() as u64);
    let header_end = loop {
        let now_ms = crate::platform::timestamp::now_millis();
        if now_ms >= deadline_ms {
            return None;
        }
        let remaining_ms = (deadline_ms - now_ms).max(1);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(remaining_ms)));
        let max_read = (MAX_HEADER_BYTES + 1).saturating_sub(buf.len()).min(chunk.len());
        if max_read == 0 {
            return None;
        }
        match stream.read(&mut chunk[..max_read]) {
            Ok(0) => return None,
            Ok(n) => {
                let search_from = buf.len().saturating_sub(3);
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf[search_from..].windows(4).position(|w| w == b"\r\n\r\n") {
                    break search_from + pos + 4;
                }
                if buf.len() > MAX_HEADER_BYTES {
                    return None;
                }
            }
            Err(_) => return None,
        }
    };
    let text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = text.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let path = target.split(['?', '#']).next().unwrap_or("").to_string();
    let mut range = String::new();
    for line in lines {
        if let Some(value) = line
            .split_once(':')
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case("range"))
            .map(|(_, value)| value.trim())
        {
            range = value.to_string();
        }
    }
    Some((method, path, range))
}

/// Map a URL path to a file inside the media root, rejecting traversal.
fn resolve_path(root: &Path, url_path: &str) -> Option<PathBuf> {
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
            std::path::Component::Normal(seg) => rel.push(seg),
            std::path::Component::CurDir
            | std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    if rel.as_os_str().is_empty() {
        return None;
    }
    let candidate = root.join(&rel);
    // Defense in depth: canonicalize and verify containment.
    let canonical = candidate.canonicalize().ok()?;
    let canonical_root = root.canonicalize().ok()?;
    if canonical.starts_with(&canonical_root) {
        Some(canonical)
    } else {
        None
    }
}

/// Parse a `Range: bytes=a-b` header. `None` means serve the whole file.
/// Returns `(status, start, end)` where end is inclusive.
fn parse_range(header: &str, total: u64) -> Option<(u16, u64, u64)> {
    if header.is_empty() || total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_str, end_str) = spec.split_once('-')?;
    let (start, end) = if start_str.is_empty() {
        // Suffix range: last N bytes (`bytes=-0` is unsatisfiable per RFC 9110).
        let n: u64 = end_str.trim().parse().ok()?;
        if n == 0 {
            return Some((416, 0, 0));
        }
        let start = total.saturating_sub(n);
        (start, total - 1)
    } else {
        let start: u64 = start_str.trim().parse().ok()?;
        let end = if end_str.trim().is_empty() {
            total - 1
        } else {
            end_str.trim().parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    if start >= total || start > end {
        return Some((416, 0, 0));
    }
    Some((206, start, end))
}

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "webm" => "audio/webm",
        "pmtiles" => "application/vnd.pmtiles",
        "pbf" | "mvt" => "application/x-protobuf",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

fn write_simple(stream: &mut TcpStream, status: u16, reason: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_range_full() {
        assert_eq!(parse_range("", 1000), None);
        assert_eq!(parse_range("bytes=0-499", 1000), Some((206, 0, 499)));
        assert_eq!(parse_range("bytes=0-0", 1000), Some((206, 0, 0)));
        assert_eq!(parse_range("bytes=10-5", 1000), Some((416, 0, 0)));
        assert_eq!(parse_range("bytes=-0", 1000), Some((416, 0, 0)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((206, 500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((206, 900, 999)));
        // Unsatisfiable.
        assert_eq!(parse_range("bytes=1000-", 1000), Some((416, 0, 0)));
        // End clamped to total-1.
        assert_eq!(parse_range("bytes=0-2000", 1000), Some((206, 0, 999)));
    }

    #[test]
    fn test_strip_session_token_requires_exact_prefix() {
        let tok = "0123456789abcdef0123456789abcdef";
        assert_eq!(strip_session_token(&format!("/{tok}/a/b.mp3"), tok), Some("a/b.mp3"));
        assert_eq!(strip_session_token("/wrongtoken/a/b.mp3", tok), None);
        assert_eq!(strip_session_token("/a/b.mp3", tok), None);
    }

    #[test]
    fn test_resolve_path_rejects_traversal() {
        let root = std::env::temp_dir();
        assert!(resolve_path(&root, "../etc/passwd").is_none());
        assert!(resolve_path(&root, "a/../../etc/passwd").is_none());
        assert!(resolve_path(&root, "/etc/passwd").is_none());
        assert!(resolve_path(&root, "%2e%2e/etc/passwd").is_none());
        assert!(resolve_path(&root, "podcasts/%2e%2e/secret").is_none());
        assert!(resolve_path(&root, "/%2fetc/passwd").is_none());
        assert!(resolve_path(&root, "podcasts\\..\\secret").is_none());
    }

    #[test]
    fn test_resolve_path_allows_consecutive_dots_inside_filename_component() {
        let tmp = std::env::temp_dir().join(format!(
            "nostrblue-dl-server-dots-{}",
            std::process::id()
        ));
        let show_dir = tmp.join("podcasts").join("show");
        std::fs::create_dir_all(&show_dir).expect("create temp podcast dir");
        let target = show_dir.join("ep..1-deadbeef.mp3");
        std::fs::write(&target, b"mp3-bytes").expect("write test audio");

        let resolved = resolve_path(&tmp, "podcasts/show/ep..1-deadbeef.mp3")
            .expect("filename containing '..' must resolve");
        assert_eq!(resolved, target.canonicalize().unwrap());

        // Real parent traversal from the same subtree must still be rejected.
        assert!(resolve_path(&tmp, "podcasts/show/../show/ep..1-deadbeef.mp3").is_none());
        assert!(resolve_path(&tmp, "podcasts/%2e%2e/podcasts/show/ep..1-deadbeef.mp3").is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_content_type() {
        assert_eq!(
            content_type(Path::new("/x/y/episode.mp3")),
            "audio/mpeg"
        );
        assert_eq!(
            content_type(Path::new("/x/y/city.pmtiles")),
            "application/vnd.pmtiles"
        );
        assert_eq!(
            content_type(Path::new("/x/y/tile.pbf")),
            "application/x-protobuf"
        );
        assert_eq!(content_type(Path::new("/x/y/file")), "application/octet-stream");
    }
}
