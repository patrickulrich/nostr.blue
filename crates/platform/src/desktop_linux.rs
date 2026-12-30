//! Linux Desktop native integration helpers:
//! - Window geometry persistence (`$XDG_CONFIG_HOME/nostrblue/window-state.json`)
//! - Single-instance Unix socket (`$XDG_RUNTIME_DIR/nostrblue.sock`) for `nostr://` URI forwarding
//! - Opt-in AppImage `~/.local/share/applications/nostrblue.desktop` handler installer
//! - In-app GitHub release update checker

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

const MIN_WINDOW_WIDTH: f64 = 480.0;
const MIN_WINDOW_HEIGHT: f64 = 360.0;
const MAX_WINDOW_WIDTH: f64 = 7680.0;
const MAX_WINDOW_HEIGHT: f64 = 4320.0;
const WINDOW_GEOMETRY_DEBOUNCE_MS: u64 = 500;
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_SINGLE_INSTANCE_URI_BYTES: usize = 64 * 1024;
const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/nostr-blue/nostr.blue/releases/latest";

/// Persisted desktop window dimensions and optional screen coordinates.
/// Position `(x, y)` is optional so Wayland compositors (which do not expose
/// absolute window coordinates) degrade cleanly to size-only restoration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WindowGeometry {
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowGeometry {
    pub fn clamped(mut self) -> Self {
        self.width = self.width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_WIDTH);
        self.height = self.height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
        self
    }

    /// Clamp saved position against known monitor bounds `(x, y, width, height)`.
    /// If the saved origin falls outside every monitor (e.g. an unplugged
    /// secondary monitor), drop `(x, y)` so the window manager places it safely.
    pub fn clamp_to_monitors(mut self, monitors: &[(i32, i32, u32, u32)]) -> Self {
        if let (Some(x), Some(y)) = (self.x, self.y)
            && !monitors.is_empty()
        {
            let visible = monitors.iter().any(|&(mx, my, mw, mh)| {
                let right = mx.saturating_add(mw as i32);
                let bottom = my.saturating_add(mh as i32);
                x >= mx.saturating_sub(100)
                    && x < right.saturating_sub(64)
                    && y >= my.saturating_sub(100)
                    && y < bottom.saturating_sub(64)
            });
            if !visible {
                self.x = None;
                self.y = None;
            }
        }
        self.clamped()
    }

    /// Merge an observed window geometry update with the previously saved
    /// geometry so maximized or fullscreen states never overwrite the user's
    /// restored unmaximized size and screen coordinates.
    pub fn merge_update(
        previous: Option<&WindowGeometry>,
        observed: WindowGeometry,
        is_fullscreen: bool,
    ) -> WindowGeometry {
        if is_fullscreen {
            if let Some(prev) = previous {
                return prev.clone().clamped();
            }
            return observed.clamped();
        }
        if observed.maximized {
            if let Some(prev) = previous {
                return WindowGeometry {
                    width: prev.width,
                    height: prev.height,
                    x: prev.x,
                    y: prev.y,
                    maximized: true,
                }
                .clamped();
            }
            return observed.clamped();
        }
        if (!observed.width.is_finite()
            || !observed.height.is_finite()
            || observed.width < 1.0
            || observed.height < 1.0)
            && let Some(prev) = previous
        {
            return prev.clone().clamped();
        }
        observed.clamped()
    }
}

fn window_state_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("nostrblue").join("window-state.json"));
    }
    dirs::config_dir().map(|d| d.join("nostrblue").join("window-state.json"))
}

pub fn load_window_geometry() -> Option<WindowGeometry> {
    let path = window_state_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let geom: WindowGeometry = serde_json::from_str(&raw).ok()?;
    Some(geom.clamped())
}

struct GeometryDebounceState {
    seeded: bool,
    last_known: Option<WindowGeometry>,
    pending: Option<WindowGeometry>,
    pending_version: u64,
    flushed_version: u64,
    deadline_ms: u64,
    worker_started: bool,
}

static WINDOW_STATE_FILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static LAST_SAVED_GEOM_VERSION: AtomicU64 = AtomicU64::new(0);
static GEOMETRY_DEBOUNCE: LazyLock<(Mutex<GeometryDebounceState>, Condvar)> = LazyLock::new(|| {
    (
        Mutex::new(GeometryDebounceState {
            seeded: false,
            last_known: None,
            pending: None,
            pending_version: 0,
            flushed_version: 0,
            deadline_ms: 0,
            worker_started: false,
        }),
        Condvar::new(),
    )
});

pub fn save_window_geometry(geom: &WindowGeometry) {
    let _file_guard = WINDOW_STATE_FILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    write_window_geometry_unlocked(geom);
}

fn save_window_geometry_if_newer(version: u64, geom: &WindowGeometry) {
    let _file_guard = WINDOW_STATE_FILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if version <= LAST_SAVED_GEOM_VERSION.load(Ordering::Acquire) {
        return;
    }
    write_window_geometry_unlocked(geom);
    LAST_SAVED_GEOM_VERSION.store(version, Ordering::Release);
}

fn write_window_geometry_unlocked(geom: &WindowGeometry) {
    let Some(path) = window_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let clamped = geom.clone().clamped();
    let Ok(json) = serde_json::to_string_pretty(&clamped) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Schedule debounced persistence of desktop window geometry on move/resize,
/// or flush synchronously when `immediate` is `true` (e.g. `CloseRequested`).
/// Preserves the last unmaximized `(x, y, width, height)` while maximized or
/// fullscreen so exiting maximized/fullscreen restores normal bounds.
pub fn schedule_save_window_geometry(
    observed: WindowGeometry,
    is_fullscreen: bool,
    immediate: bool,
) {
    let (lock, cvar) = &*GEOMETRY_DEBOUNCE;
    let immediate_flush: Option<(u64, WindowGeometry)> = {
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !state.seeded {
            state.seeded = true;
            state.last_known = load_window_geometry();
        }
        let merged = WindowGeometry::merge_update(state.last_known.as_ref(), observed, is_fullscreen);
        if state.last_known.as_ref() == Some(&merged)
            && (!immediate || state.pending_version == state.flushed_version)
        {
            return;
        }
        state.last_known = Some(merged.clone());
        state.pending_version = state.pending_version.saturating_add(1);
        let version = state.pending_version;
        if immediate {
            state.pending = None;
            state.flushed_version = version;
            Some((version, merged))
        } else {
            state.pending = Some(merged);
            state.deadline_ms =
                crate::timestamp::now_millis().saturating_add(WINDOW_GEOMETRY_DEBOUNCE_MS);
            if !state.worker_started {
                state.worker_started = true;
                let _ = std::thread::Builder::new()
                    .name("nb-window-geom".to_string())
                    .spawn(window_geometry_debounce_worker);
            }
            cvar.notify_one();
            None
        }
    };
    if let Some((version, geom)) = immediate_flush {
        save_window_geometry_if_newer(version, &geom);
    }
}

fn window_geometry_debounce_worker() {
    let (lock, cvar) = &*GEOMETRY_DEBOUNCE;
    loop {
        let to_flush: (u64, WindowGeometry) = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.pending.is_none() {
                    state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let now = crate::timestamp::now_millis();
                if now < state.deadline_ms {
                    let wait_ms = state
                        .deadline_ms
                        .saturating_sub(now)
                        .min(WINDOW_GEOMETRY_DEBOUNCE_MS);
                    let (next_state, _) = cvar
                        .wait_timeout(state, std::time::Duration::from_millis(wait_ms))
                        .unwrap_or_else(|e| e.into_inner());
                    state = next_state;
                    continue;
                }
                if let Some(geom) = state.pending.take() {
                    break (state.pending_version, geom);
                }
            }
        };
        save_window_geometry_if_newer(to_flush.0, &to_flush.1);
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.flushed_version = state.flushed_version.max(to_flush.0);
    }
}

/// Extract a `nostr:` or `web+nostr:` URI passed on the CLI (e.g. from `.desktop` `%u`).
pub fn extract_nostr_uri_from_args() -> Option<String> {
    std::env::args().skip(1).find(|arg| {
        let lower = arg.to_ascii_lowercase();
        lower.starts_with("nostr:") || lower.starts_with("web+nostr:")
    })
}

#[cfg(unix)]
fn single_instance_socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR")
        && !runtime_dir.trim().is_empty()
    {
        return PathBuf::from(runtime_dir).join("nostrblue.sock");
    }
    std::env::temp_dir().join(format!(
        "nostrblue-{}.sock",
        std::env::var("USER").unwrap_or_else(|_| "user".to_string())
    ))
}

/// Forward a `nostr://` URI to an already-running desktop instance via
/// `$XDG_RUNTIME_DIR/nostrblue.sock`. Returns `true` if delivered.
pub fn try_forward_nostr_uri_to_running_instance(uri: &str) -> bool {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let sock_path = single_instance_socket_path();
        let Ok(mut stream) = UnixStream::connect(&sock_path) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
        let line = format!("{}\n", uri.trim());
        stream.write_all(line.as_bytes()).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = uri;
        false
    }
}

/// Read a single newline-delimited URI from a single-instance IPC stream while
/// capping allocation to `max_bytes` so a local peer cannot trigger unbounded
/// memory growth.
#[cfg_attr(not(unix), allow(dead_code))]
fn read_bounded_single_instance_line<R: std::io::Read>(
    reader: R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    use std::io::{BufRead, BufReader};
    let mut buf_reader = BufReader::new(reader.take((max_bytes as u64).saturating_add(1)));
    let mut bytes = Vec::new();
    let n = buf_reader.read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if bytes.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "single-instance URI payload exceeds maximum allowed size",
        ));
    }
    let line = String::from_utf8(bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(line.trim().to_string()))
}

/// Start the single-instance Unix socket listener on `$XDG_RUNTIME_DIR/nostrblue.sock`
/// that forwards incoming `nostr:` / `web+nostr:` URIs into [`crate::desktop_commands`].
pub fn start_single_instance_listener() {
    #[cfg(unix)]
    {
        use std::os::unix::net::{UnixListener, UnixStream};

        let sock_path = single_instance_socket_path();
        // Remove stale socket file ONLY if no live instance answers `connect()`.
        if sock_path.exists() {
            if UnixStream::connect(&sock_path).is_ok() {
                log::info!("Another nostr.blue desktop instance already owns {}", sock_path.display());
                return;
            }
            let _ = std::fs::remove_file(&sock_path);
        }
        let Ok(listener) = UnixListener::bind(&sock_path) else {
            log::warn!("Failed to bind single-instance socket at {}", sock_path.display());
            return;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = std::thread::Builder::new()
            .name("nb-single-instance".to_string())
            .spawn(move || {
                for incoming in listener.incoming() {
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    match read_bounded_single_instance_line(stream, MAX_SINGLE_INSTANCE_URI_BYTES) {
                        Ok(Some(trimmed)) if !trimmed.is_empty() => {
                            crate::desktop_commands::send_desktop_command(
                                crate::desktop_commands::DesktopCommand::OpenNostrUri(trimmed),
                            );
                        }
                        Ok(_) => {
                            crate::desktop_commands::send_desktop_command(
                                crate::desktop_commands::DesktopCommand::ShowWindow,
                            );
                        }
                        Err(err) => {
                            log::warn!("Rejected single-instance socket message: {err}");
                        }
                    }
                }
            });
    }
}

fn user_desktop_entry_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("applications").join("nostrblue.desktop"))
}

pub fn is_linux_desktop_entry_installed() -> bool {
    user_desktop_entry_path().is_some_and(|p| p.exists())
}

/// Opt-in desktop entry installer for AppImage/local Linux builds: writes
/// `~/.local/share/applications/nostrblue.desktop` with `nostr:` & `web+nostr:`
/// scheme handlers and registers it via `xdg-mime`.
pub fn install_linux_desktop_entry() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let entry_path =
            user_desktop_entry_path().ok_or("Could not resolve ~/.local/share/applications")?;
        if let Some(parent) = entry_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create applications directory: {e}"))?;
        }
        let exec_path = std::env::var("APPIMAGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
            })
            .ok_or("Could not resolve executable path")?;
        let quoted_exec = if exec_path.contains(' ') {
            format!("\"{exec_path}\"")
        } else {
            exec_path
        };
        let content = format!(
            "[Desktop Entry]\n\
Type=Application\n\
Name=nostr.blue\n\
Comment=Decentralized social client for Nostr\n\
Exec={quoted_exec} %u\n\
Icon=nostrblue\n\
Terminal=false\n\
Categories=Network;Chat;SocialNetwork;\n\
MimeType=x-scheme-handler/nostr;x-scheme-handler/web+nostr;\n\
StartupWMClass=nostrblue\n"
        );
        std::fs::write(&entry_path, content)
            .map_err(|e| format!("Failed to write {}: {e}", entry_path.display()))?;

        let _ = std::process::Command::new("xdg-mime")
            .args([
                "default",
                "nostrblue.desktop",
                "x-scheme-handler/nostr",
                "x-scheme-handler/web+nostr",
            ])
            .status();
        if let Some(parent) = entry_path.parent() {
            let _ = std::process::Command::new("update-desktop-database")
                .arg(parent)
                .status();
        }
        Ok(entry_path.to_string_lossy().to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("Linux desktop entry installation is only supported on Linux".to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
}

fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_triple(current), parse_semver_triple(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// Check the latest GitHub release tag via `crate::http::http_client()` (respecting
/// configured SOCKS5/Tor proxy settings).
pub async fn check_latest_release(current_version: &str) -> Result<ReleaseUpdateInfo, String> {
    let client = crate::http::http_client().map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .get(DEFAULT_RELEASE_API_URL)
        .header(
            reqwest::header::USER_AGENT,
            format!("nostr.blue/{current_version}"),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Update check failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Update server returned HTTP {}", resp.status()));
    }
    #[derive(Deserialize)]
    struct GhRelease {
        tag_name: String,
        html_url: String,
    }
    let rel: GhRelease = resp
        .json()
        .await
        .map_err(|e| format!("Invalid release metadata: {e}"))?;
    let latest_clean = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let update_available = is_newer_version(current_version, &latest_clean);
    Ok(ReleaseUpdateInfo {
        current_version: current_version.to_string(),
        latest_version: latest_clean,
        update_available,
        release_url: rel.html_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert!(is_newer_version("0.8.24", "v0.8.25"));
        assert!(is_newer_version("0.8.24", "0.9.0"));
        assert!(!is_newer_version("0.8.24", "v0.8.24"));
        assert!(!is_newer_version("0.8.24", "0.8.23"));
    }

    #[test]
    fn window_geometry_clamps_offscreen_coordinates() {
        let g = WindowGeometry {
            width: 1200.0,
            height: 800.0,
            x: Some(3000),
            y: Some(100),
            maximized: false,
        }
        .clamp_to_monitors(&[(0, 0, 1920, 1080)]);
        assert_eq!(g.x, None);
        assert_eq!(g.y, None);

        let visible = WindowGeometry {
            width: 1200.0,
            height: 800.0,
            x: Some(100),
            y: Some(100),
            maximized: false,
        }
        .clamp_to_monitors(&[(0, 0, 1920, 1080)]);
        assert_eq!(visible.x, Some(100));
        assert_eq!(visible.y, Some(100));
    }

    #[test]
    fn window_geometry_merge_preserves_unmaximized_bounds_on_maximize_and_fullscreen() {
        let normal = WindowGeometry {
            width: 1280.0,
            height: 820.0,
            x: Some(120),
            y: Some(80),
            maximized: false,
        };
        let maximized_obs = WindowGeometry {
            width: 2560.0,
            height: 1440.0,
            x: Some(0),
            y: Some(0),
            maximized: true,
        };
        let merged_max = WindowGeometry::merge_update(Some(&normal), maximized_obs, false);
        assert_eq!(merged_max.width, 1280.0);
        assert_eq!(merged_max.height, 820.0);
        assert_eq!(merged_max.x, Some(120));
        assert_eq!(merged_max.y, Some(80));
        assert!(merged_max.maximized);

        let fullscreen_obs = WindowGeometry {
            width: 3840.0,
            height: 2160.0,
            x: Some(0),
            y: Some(0),
            maximized: false,
        };
        let merged_fs = WindowGeometry::merge_update(Some(&normal), fullscreen_obs, true);
        assert_eq!(merged_fs, normal);
    }

    #[test]
    fn single_instance_reader_enforces_size_cap() {
        let ok = read_bounded_single_instance_line(
            std::io::Cursor::new(b"nostr:npub1example\n"),
            MAX_SINGLE_INSTANCE_URI_BYTES,
        )
        .expect("small URI should succeed");
        assert_eq!(ok.as_deref(), Some("nostr:npub1example"));

        let empty = read_bounded_single_instance_line(
            std::io::Cursor::new(b""),
            MAX_SINGLE_INSTANCE_URI_BYTES,
        )
        .expect("EOF should return None");
        assert_eq!(empty, None);

        let oversized = vec![b'a'; MAX_SINGLE_INSTANCE_URI_BYTES + 128];
        let err = read_bounded_single_instance_line(
            std::io::Cursor::new(oversized),
            MAX_SINGLE_INSTANCE_URI_BYTES,
        )
        .expect_err("oversized payload must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
