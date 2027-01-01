//! `VideoSurface` — Unified HTML5 + `hls.js` playback component for all NIP-71
//! video surfaces (`/videos/verts`, `ShortDetailView`, `LandscapePlayer`, and
//! inline `VideoCard`).
//!
//! Features:
//! - Automatic HLS (`hls-manager.js`, lazy `hls.js` on web, injected on native)
//!   and progressive MP4/WebM playback, including extension-less Blossom URLs
//! - Ordered multi-candidate failover ladder (`ParsedVideo::playback_candidates`)
//! - 8-second stall watchdog that steps to the next candidate on hang/error
//! - Graceful unmuted-autoplay fallback (`NotAllowedError` -> retry muted + notify)
//! - BlurHash/ThumbHash instant backdrop + poster cross-fade
//! - Smart aspect fitting for wide/square videos inside `9:16` portrait stages
//! - Inline & NIP-71 `Kind 39307` `<track kind="captions">` resolution with
//!   lifecycle-safe Blob URL cleanup
//! - Watch-position persistence & resume for long-form VOD

use crate::components::icons::{AlertTriangleIcon, LockIcon, RefreshIcon, SpinnerIcon};
use crate::hooks::use_stale_guard;
use crate::platform::download::{create_object_url, revoke_object_url};
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::platform::timer::sleep_ms;
use crate::platform::timestamp::now_millis;
use crate::stores::media::blossom_store;
use crate::stores::ui::settings_store::{update_blossom_read_auth_hosts, SETTINGS};
use crate::stores::{nostr_client, video_store};
use crate::utils::audio::hls::ensure_hls_manager;
use crate::utils::video_kinds::{
    is_legacy_stretched_square_frame, merge_caption_tracks, parse_text_track_event, CaptionTrack,
    ParsedVideo, PlaybackCandidate,
};
use dioxus::prelude::*;
use nostrblue_protocol::media_placeholder::media_placeholder_data_url;
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering};

const STALL_WATCHDOG_MS: u32 = 8_000;
const TIME_UPDATE_THROTTLE_MS: u64 = 450;
const WATCH_SAVE_INTERVAL_MS: u64 = 5_000;
const MAX_AUTH_BLOB_BYTES: usize = 32 * 1024 * 1024;
const PROCESSING_BACKOFF_SECS: [u64; 5] = [1, 2, 3, 5, 8];
const TRANSIENT_BACKOFF_SECS: [u64; 4] = [2, 4, 8, 16];

/// Internal context shared by `VertsPlayer` with descendant `VideoSurface` slots
/// so recovery remounts, `src` swaps, and HLS candidate failovers propagate to
/// the external stage bridge without altering `VertsSlotStage` props.
#[derive(Clone, Copy)]
pub(crate) struct VertsStageSurfaceContext {
    pub remount_count: Signal<u64>,
    pub slot_is_hls: Signal<std::collections::HashMap<String, bool>>,
}

#[derive(Clone, PartialEq)]
#[allow(dead_code)] // Fields participate in PartialEq change detection for use_reactive
struct AttachKey {
    dom_id: String,
    identity_key: String,
    candidate_idx: usize,
    candidate_url: Option<String>,
    candidate_is_hls: Option<bool>,
    active: bool,
    preload_mode: VideoPreloadMode,
    mode: VideoSurfaceMode,
    retry_nonce: u64,
    local_recovery_count: u32,
    all_failed: bool,
    external_bridge: bool,
    auth_hls_header: Option<String>,
    auth_blob_url: Option<String>,
    override_url: Option<String>,
}

enum AuthBlobFetchError {
    Oversized,
    Aborted,
    Other(String),
}

/// Typed playback failure classification used to drive smart recovery vs
/// confirmed-404-only persistent blacklisting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoErrorKind {
    AuthRequired401 {
        url: String,
        host: String,
        sha256: Option<String>,
        is_hls: bool,
    },
    Forbidden403,
    NotFound404,
    MediaProcessing202 {
        retry_after_secs: Option<u64>,
    },
    NetworkTransient,
    DecodeUnsupported,
}

fn classify_http_status(
    status: u16,
    retry_after_secs: Option<u64>,
    url: &str,
    sha256: Option<String>,
    is_hls: bool,
) -> VideoErrorKind {
    match status {
        401 => VideoErrorKind::AuthRequired401 {
            url: url.to_string(),
            host: blossom_store::auth::normalize_read_auth_host(url)
                .unwrap_or_else(|| "media server".to_string()),
            sha256,
            is_hls,
        },
        403 => VideoErrorKind::Forbidden403,
        404 | 410 => VideoErrorKind::NotFound404,
        202 | 422 => VideoErrorKind::MediaProcessing202 { retry_after_secs },
        200 | 206 => VideoErrorKind::DecodeUnsupported,
        _ => VideoErrorKind::NetworkTransient,
    }
}

/// Bounded 2.5s diagnostic HTTP status probe (`HEAD`, fallback `GET Range: 0-0`).
/// Never marks opaque CORS errors on Web as `NotFound404`.
async fn probe_candidate_error(
    url: &str,
    sha256: Option<String>,
    is_hls: bool,
) -> VideoErrorKind {
    if url.is_empty() || url.starts_with("blob:") || url.starts_with("http://127.0.0.1:") {
        return VideoErrorKind::DecodeUnsupported;
    }
    #[cfg(feature = "native")]
    {
        let allow_onion = crate::platform::http::is_proxy_active();
        let Ok(valid_url) = crate::platform::http::validate_media_download_url(url, allow_onion)
        else {
            return VideoErrorKind::NetworkTransient;
        };
        let Ok(client) = crate::platform::http::http_client() else {
            return VideoErrorKind::NetworkTransient;
        };
        let probe_fut = async {
            let mut resp = client.head(valid_url.clone()).send().await.ok()?;
            if matches!(resp.status().as_u16(), 405 | 501) {
                resp = client
                    .get(valid_url)
                    .header(reqwest::header::RANGE, "bytes=0-0")
                    .send()
                    .await
                    .ok()?;
            }
            let status = resp.status().as_u16();
            let ra = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&n| n > 0);
            Some((status, ra))
        };
        match tokio::time::timeout(std::time::Duration::from_millis(2500), probe_fut).await {
            Ok(Some((status, ra))) => classify_http_status(status, ra, url, sha256, is_hls),
            _ => VideoErrorKind::NetworkTransient,
        }
    }
    #[cfg(not(feature = "native"))]
    {
        let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            r#"return (async () => {{
                const ctrl = new AbortController();
                const t = setTimeout(() => ctrl.abort(), 2500);
                try {{
                    let resp = await fetch({url}, {{ method: 'HEAD', mode: 'cors', credentials: 'omit', signal: ctrl.signal }});
                    if (resp.status === 405 || resp.status === 501) {{
                        resp = await fetch({url}, {{ method: 'GET', mode: 'cors', credentials: 'omit', headers: {{ Range: 'bytes=0-0' }}, signal: ctrl.signal }});
                    }}
                    const raRaw = resp.headers.get('Retry-After');
                    const ra = raRaw ? parseInt(raRaw, 10) : NaN;
                    return {{ status: resp.status || 0, retryAfter: Number.isFinite(ra) && ra > 0 ? ra : null, opaque: false }};
                }} catch (_) {{
                    return {{ status: 0, retryAfter: null, opaque: true }};
                }} finally {{
                    clearTimeout(t);
                }}
            }})();"#,
            url = url_json
        );
        match document::eval(&script).await {
            Ok(val) => {
                let opaque = val.get("opaque").and_then(|v| v.as_bool()).unwrap_or(true);
                let status = val.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
                let ra = val.get("retryAfter").and_then(|v| v.as_u64());
                if opaque || status == 0 {
                    VideoErrorKind::NetworkTransient
                } else {
                    classify_http_status(status, ra, url, sha256, is_hls)
                }
            }
            Err(_) => VideoErrorKind::NetworkTransient,
        }
    }
}

/// Fetch a BUD-11 viewer-authorized progressive video strictly into an ephemeral
/// in-memory `blob:` Object URL (never written to Cache API or disk), enforcing
/// a streaming 32 MiB byte cap and tracking the `AbortController` by
/// `surface_instance` so unmount cleanly aborts in-flight downloads.
async fn fetch_authorized_blob_object_url(
    surface_instance: u64,
    url: &str,
    auth_header: &str,
) -> Result<String, AuthBlobFetchError> {
    let key_json =
        serde_json::to_string(&surface_instance.to_string()).unwrap_or_else(|_| "\"\"".to_string());
    let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
    let auth_json = serde_json::to_string(auth_header).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        r#"return (async () => {{
            const MAX_BYTES = {max_bytes};
            const key = {key};
            window.__nbAuthBlobCtrls = window.__nbAuthBlobCtrls || new Map();
            const prevCtrl = window.__nbAuthBlobCtrls.get(key);
            if (prevCtrl) {{
                try {{ prevCtrl.abort(); }} catch (_) {{}}
            }}
            const ctrl = new AbortController();
            window.__nbAuthBlobCtrls.set(key, ctrl);
            const t = setTimeout(() => ctrl.abort(), 20000);
            try {{
                const resp = await fetch({url}, {{
                    method: 'GET',
                    mode: 'cors',
                    credentials: 'omit',
                    cache: 'no-store',
                    headers: {{ Authorization: {auth} }},
                    signal: ctrl.signal
                }});
                if (ctrl.signal.aborted) return {{ ok: false, aborted: true }};
                if (!resp.ok) return {{ ok: false, error: 'HTTP ' + resp.status }};
                const cl = parseInt(resp.headers.get('Content-Length') || '0', 10);
                if (Number.isFinite(cl) && cl > MAX_BYTES) {{
                    ctrl.abort();
                    return {{ ok: false, oversized: true }};
                }}
                const ct = resp.headers.get('Content-Type') || 'video/mp4';
                let blob;
                if (resp.body && typeof resp.body.getReader === 'function') {{
                    const reader = resp.body.getReader();
                    const chunks = [];
                    let received = 0;
                    while (true) {{
                        const step = await reader.read();
                        if (ctrl.signal.aborted) {{
                            try {{ reader.cancel(); }} catch (_) {{}}
                            return {{ ok: false, aborted: true }};
                        }}
                        if (step.done) break;
                        if (step.value && step.value.byteLength > 0) {{
                            received += step.value.byteLength;
                            if (received > MAX_BYTES) {{
                                ctrl.abort();
                                try {{ reader.cancel(); }} catch (_) {{}}
                                return {{ ok: false, oversized: true }};
                            }}
                            chunks.push(step.value);
                        }}
                    }}
                    blob = new Blob(chunks, {{ type: ct }});
                }} else {{
                    blob = await resp.blob();
                    if (ctrl.signal.aborted) return {{ ok: false, aborted: true }};
                    if (blob.size > MAX_BYTES) return {{ ok: false, oversized: true }};
                }}
                if (ctrl.signal.aborted || window.__nbAuthBlobCtrls.get(key) !== ctrl) {{
                    return {{ ok: false, aborted: true }};
                }}
                const objUrl = URL.createObjectURL(blob);
                if (ctrl.signal.aborted || window.__nbAuthBlobCtrls.get(key) !== ctrl) {{
                    try {{ URL.revokeObjectURL(objUrl); }} catch (_) {{}}
                    return {{ ok: false, aborted: true }};
                }}
                return {{ ok: true, objectUrl: objUrl }};
            }} catch (e) {{
                if (ctrl.signal.aborted) return {{ ok: false, aborted: true }};
                return {{ ok: false, error: (e && e.message) ? e.message : 'Authorization fetch failed' }};
            }} finally {{
                clearTimeout(t);
                if (window.__nbAuthBlobCtrls && window.__nbAuthBlobCtrls.get(key) === ctrl) {{
                    window.__nbAuthBlobCtrls.delete(key);
                }}
            }}
        }})();"#,
        max_bytes = MAX_AUTH_BLOB_BYTES,
        key = key_json,
        url = url_json,
        auth = auth_json,
    );
    let val = document::eval(&script)
        .await
        .map_err(|e| AuthBlobFetchError::Other(format!("Authorized media fetch failed: {e:?}")))?;
    if val.get("ok").and_then(|v| v.as_bool()) == Some(true)
        && let Some(obj) = val.get("objectUrl").and_then(|v| v.as_str())
    {
        Ok(obj.to_string())
    } else if val.get("oversized").and_then(|v| v.as_bool()) == Some(true) {
        Err(AuthBlobFetchError::Oversized)
    } else if val.get("aborted").and_then(|v| v.as_bool()) == Some(true) {
        Err(AuthBlobFetchError::Aborted)
    } else {
        Err(AuthBlobFetchError::Other(
            val.get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Authorized media fetch failed")
                .to_string(),
        ))
    }
}

/// Synchronously abort any in-flight BUD-11 progressive blob fetch for `surface_instance`.
fn abort_authorized_blob_fetch(surface_instance: u64) {
    if dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus::document::Document>>().is_none()
    {
        return;
    }
    let key_json =
        serde_json::to_string(&surface_instance.to_string()).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        r#"(() => {{
            const m = window.__nbAuthBlobCtrls;
            if (m) {{
                const c = m.get({key});
                if (c) {{
                    try {{ c.abort(); }} catch (_) {{}}
                    m.delete({key});
                }}
            }}
        }})();"#,
        key = key_json
    );
    let _ = document::eval(&script);
}

/// Compute the canonical same-origin scope allowed to receive a BUD-11
/// `Authorization` header during HLS sub-request fetching (`hls-manager.js`).
/// Requires `https://` for clearnet hosts (and permits `.onion` only when a
/// native Tor/SOCKS5 proxy is active); rejects embedded credentials and
/// cleartext clearnet `http://`.
///
/// Note: `hls.js`'s `xhrSetup` hook is synchronous and therefore supports static
/// BUD-11 `kind:24242` tokens only; any future per-segment NIP-98 `kind:27235`
/// HLS signing would require subclassing `Hls.DefaultConfig.loader`.
fn hls_auth_origin_for_stream(stream_url: &str, allow_onion: bool) -> Option<String> {
    let trimmed = stream_url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let is_onion = crate::platform::http::is_onion_host(&host);
    if is_onion && !allow_onion {
        return None;
    }
    match parsed.scheme() {
        "https" => {}
        "http" if is_onion && allow_onion => {}
        _ => return None,
    }
    Some(parsed.origin().ascii_serialization())
}

/// Revoke an ephemeral authorized `blob:` Object URL created in the WebView/browser.
fn revoke_webview_blob_url(url: &str) {
    if !url.starts_with("blob:")
        || dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus::document::Document>>()
            .is_none()
    {
        return;
    }
    let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!("try {{ URL.revokeObjectURL({u}); }} catch (_) {{}}", u = url_json);
    let _ = document::eval(&script);
}

/// Look up up to 2 cached Blossom mirror URLs from the author's `kind 10063`
/// server list in the local SDK database (zero network wait).
async fn lookup_cached_author_blossom_mirrors(
    author_pubkey_hex: &str,
    sha256: &str,
    ext: Option<&str>,
    existing_urls: &[String],
) -> Vec<PlaybackCandidate> {
    let Ok(pk) = nostr_sdk::prelude::PublicKey::parse(author_pubkey_hex) else {
        return Vec::new();
    };
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let filter = nostr_sdk::prelude::Filter::new()
        .kind(nostr_sdk::prelude::Kind::Custom(
            blossom_store::KIND_USER_BLOSSOM_SERVERS,
        ))
        .author(pk)
        .limit(1);
    let Ok(evs) = client.database().query(filter).await else {
        return Vec::new();
    };
    let Some(ev) = evs.into_iter().max_by_key(|e| e.created_at) else {
        return Vec::new();
    };
    let suffix = match ext {
        Some(e) if !e.is_empty() => format!("/{sha256}.{e}"),
        _ => format!("/{sha256}"),
    };
    let mut out = Vec::new();
    for server in blossom_store::parse_server_tags(&ev.tags) {
        let base = server.trim_end_matches('/');
        let candidate_url = format!("{base}{suffix}");
        if existing_urls.contains(&candidate_url)
            || out
                .iter()
                .any(|c: &PlaybackCandidate| c.url == candidate_url)
        {
            continue;
        }
        out.push(PlaybackCandidate {
            url: candidate_url,
            mime_type: Some("video/mp4".to_string()),
            is_hls: false,
            dimensions: None,
        });
        if out.len() >= 2 {
            break;
        }
    }
    out
}

static NEXT_SURFACE_INSTANCE: AtomicU64 = AtomicU64::new(1);

struct RenderedCaptionTrack {
    key: String,
    kind: String,
    url: String,
    lang: String,
    label: String,
    is_default: bool,
}

/// Preload priority for slots inside a multi-slot stage (e.g. 3-slot Verts carousel).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoPreloadMode {
    /// Actively playing (or ready to play immediately).
    #[default]
    Active,
    /// Pre-warmed next slide (`preload="auto"` once current slide is playing).
    WarmNext,
    /// Recently visited previous slide (`preload="metadata"`).
    WarmPrev,
    /// Metadata/poster only (no network bytes fetched until promoted).
    MetadataOnly,
}

impl VideoPreloadMode {
    fn html_preload_attr(self) -> &'static str {
        match self {
            Self::Active => "auto",
            Self::WarmNext => "auto",
            Self::WarmPrev => "metadata",
            Self::MetadataOnly => "none",
        }
    }
}

/// Playback tuning preset passed to `hls-manager.js` and watch-progress heuristics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoSurfaceMode {
    /// Short-form vertical player (`short-vod` HLS buffer profile, fast failover).
    ShortLoop,
    /// Landscape / long-form watch page (`vod` HLS buffer profile, watch-position resume).
    #[default]
    AdaptiveVod,
    /// Inline feed card preview/player (`vod` profile, click/controls driven).
    InlineCard,
}

impl VideoSurfaceMode {
    fn hls_mode_name(self) -> &'static str {
        match self {
            Self::ShortLoop => "short-vod",
            Self::AdaptiveVod | Self::InlineCard => "vod",
        }
    }
}

/// HLS quality level metadata returned by `window.hlsManager.getQualityLevels`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct VideoQualityLevel {
    pub index: i32,
    pub bitrate: u64,
    #[serde(default)]
    pub height: u32,
    pub name: String,
}

/// Snapshot of live HTML5 `<video>` playback metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoPlaybackSnapshot {
    #[serde(default)]
    pub current_time: f64,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub buffered_end: f64,
    #[serde(default)]
    pub video_width: u32,
    #[serde(default)]
    pub video_height: u32,
    #[serde(default)]
    pub ready_state: u32,
}

/// Seek a `<video>` element by DOM ID.
pub async fn video_seek_to(element_id: &str, secs: f64) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            const el = document.getElementById({id});
            if (!el) return false;
            if (window.hlsManager && window.hlsManager.seekTo) {{
                return window.hlsManager.seekTo({id}, {secs});
            }}
            const max = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : {secs};
            el.currentTime = Math.max(0, Math.min({secs}, max));
            return true;
        }})();"#,
        id = id_json,
        secs = secs,
    );
    let _ = document::eval(&script).await;
}

/// Set playback speed (`0.5..=2.0`) on a `<video>` element.
pub async fn video_set_playback_rate(element_id: &str, rate: f64) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            const el = document.getElementById({id});
            if (!el) return false;
            try {{ el.playbackRate = {rate}; return true; }} catch (_e) {{ return false; }}
        }})();"#,
        id = id_json,
        rate = rate,
    );
    let _ = document::eval(&script).await;
}

/// Toggle play/pause on a `<video>` element, retrying muted if autoplay is blocked.
pub async fn video_toggle_play_pause(element_id: &str) -> String {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (async () => {{
            if (window.hlsManager && window.hlsManager.togglePlayPause) {{
                return await window.hlsManager.togglePlayPause({id});
            }}
            const el = document.getElementById({id});
            if (!el) return 'missing';
            if (!el.paused && !el.ended) {{
                try {{ el.pause(); }} catch (_e) {{}}
                return 'paused';
            }}
            try {{
                await el.play();
                return 'playing';
            }} catch (e) {{
                if (e && e.name === 'NotAllowedError' && !el.muted) {{
                    el.muted = true;
                    try {{
                        await el.play();
                        return 'muted-autoplay';
                    }} catch (_e2) {{
                        return 'blocked';
                    }}
                }}
                return 'blocked';
            }}
        }})();"#,
        id = id_json,
    );
    match document::eval(&script).await {
        Ok(val) => val.as_str().unwrap_or("blocked").to_string(),
        Err(_) => "blocked".to_string(),
    }
}

/// Update `muted` directly on a `<video>` element.
pub async fn video_set_muted(element_id: &str, muted: bool) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let m = if muted { "true" } else { "false" };
    let script = format!(
        r#"return (() => {{
            const el = document.getElementById({id});
            if (el) el.muted = {m};
            return true;
        }})();"#,
        id = id_json,
        m = m,
    );
    let _ = document::eval(&script).await;
}

/// Set HLS quality level (`-1` = Auto).
pub async fn video_set_quality_level(element_id: &str, level_index: i32) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            if (window.hlsManager && window.hlsManager.setQualityLevel) {{
                window.hlsManager.setQualityLevel({id}, {lvl});
            }}
            return true;
        }})();"#,
        id = id_json,
        lvl = level_index,
    );
    let _ = document::eval(&script).await;
}

/// Toggle browser Picture-in-Picture for a `<video>` element.
pub async fn video_toggle_pip(element_id: &str) -> bool {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (async () => {{
            if (window.hlsManager && window.hlsManager.togglePiP) {{
                return await window.hlsManager.togglePiP({id});
            }}
            const video = document.getElementById({id});
            if (!video || !document.pictureInPictureEnabled) return false;
            try {{
                if (document.pictureInPictureElement === video) {{
                    await document.exitPictureInPicture();
                }} else {{
                    await video.requestPictureInPicture();
                }}
                return true;
            }} catch (_e) {{
                return false;
            }}
        }})();"#,
        id = id_json,
    );
    document::eval(&script)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Toggle native fullscreen on an optional container (falling back to the `<video>`).
pub async fn video_toggle_fullscreen(container_id: Option<&str>, element_id: &str) -> bool {
    let container_json = match container_id {
        Some(c) => serde_json::to_string(c).unwrap_or_else(|_| "null".to_string()),
        None => "null".to_string(),
    };
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (async () => {{
            if (window.hlsManager && window.hlsManager.toggleFullscreen) {{
                return await window.hlsManager.toggleFullscreen({cid}, {id});
            }}
            const target = ({cid} && document.getElementById({cid})) || document.getElementById({id});
            const video = document.getElementById({id});
            try {{
                if (document.fullscreenElement) {{
                    await document.exitFullscreen();
                    return true;
                }}
                if (target && target.requestFullscreen) {{
                    await target.requestFullscreen();
                    return true;
                }}
                if (video && typeof video.webkitEnterFullscreen === 'function') {{
                    video.webkitEnterFullscreen();
                    return true;
                }}
                return false;
            }} catch (_e) {{
                return false;
            }}
        }})();"#,
        cid = container_json,
        id = id_json,
    );
    document::eval(&script)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Read current playback metrics (`currentTime`, `duration`, `paused`, dimensions, etc.).
pub async fn video_get_snapshot(element_id: &str) -> Option<VideoPlaybackSnapshot> {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            if (window.hlsManager && window.hlsManager.getPlaybackSnapshot) {{
                return window.hlsManager.getPlaybackSnapshot({id});
            }}
            const el = document.getElementById({id});
            if (!el) return null;
            let bufferedEnd = 0;
            try {{
                if (el.buffered && el.buffered.length > 0) {{
                    bufferedEnd = el.buffered.end(el.buffered.length - 1);
                }}
            }} catch (_e) {{}}
            return {{
                currentTime: Number.isFinite(el.currentTime) ? el.currentTime : 0,
                duration: Number.isFinite(el.duration) ? el.duration : 0,
                paused: Boolean(el.paused),
                muted: Boolean(el.muted),
                bufferedEnd: Number.isFinite(bufferedEnd) ? bufferedEnd : 0,
                videoWidth: el.videoWidth || 0,
                videoHeight: el.videoHeight || 0,
                readyState: el.readyState || 0
            }};
        }})();"#,
        id = id_json,
    );
    let val = document::eval(&script).await.ok()?;
    if val.is_null() {
        return None;
    }
    serde_json::from_value(val).ok()
}

/// Instance-scoped teardown used by `VideoSurface::use_drop`.
///
/// If a newer `VideoSurface` instance has already mounted with the same DOM `id`,
/// `el.dataset.surfaceInstance` will no longer match `expected_instance`, preventing
/// a stale async teardown from wiping `src` or destroying the live HLS instance.
async fn video_detach_scoped(element_id: &str, expected_instance: u64) {
    if dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus::document::Document>>().is_none()
    {
        return;
    }
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let expected_json = serde_json::to_string(&expected_instance.to_string()).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            const el = document.getElementById({id});
            if (el && el.dataset.surfaceInstance !== {expected}) {{
                return false;
            }}
            if (window.hlsManager && window.hlsManager.detach) {{
                window.hlsManager.detach({id});
            }}
            if (el) {{
                try {{ el.pause(); }} catch (_e) {{}}
                el.removeAttribute('src');
                try {{ el.load(); }} catch (_e) {{}}
            }}
            return true;
        }})();"#,
        id = id_json,
        expected = expected_json,
    );
    let _ = document::eval(&script).await;
}

/// Release buffered media for an idle `MetadataOnly` slot without racing a newer
/// promotion to `WarmNext`/`Active` (checked via `preload === 'none'` and instance token).
async fn video_release_idle_buffer(element_id: &str, expected_instance: u64) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let expected_json = serde_json::to_string(&expected_instance.to_string()).unwrap_or_default();
    let script = format!(
        r#"return (() => {{
            const el = document.getElementById({id});
            if (!el || el.dataset.surfaceInstance !== {expected}) {{
                return false;
            }}
            if (el.getAttribute('preload') !== 'none') {{
                return false;
            }}
            if (window.hlsManager && window.hlsManager.detach) {{
                window.hlsManager.detach({id});
            }}
            try {{ el.pause(); }} catch (_e) {{}}
            const curSrc = el.getAttribute('src');
            if (curSrc && curSrc.startsWith('blob:')) {{
                el.removeAttribute('src');
            }}
            if (!el.getAttribute('src')) {{
                try {{ el.load(); }} catch (_e) {{}}
            }}
            return true;
        }})();"#,
        id = id_json,
        expected = expected_json,
    );
    let _ = document::eval(&script).await;
}

async fn apply_captions_enabled(element_id: &str, enabled: bool) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let en = if enabled { "true" } else { "false" };
    let script = format!(
        r#"return (() => {{
            if (window.hlsManager && window.hlsManager.setCaptionsEnabled) {{
                return window.hlsManager.setCaptionsEnabled({id}, {en});
            }}
            const el = document.getElementById({id});
            if (!el || !el.textTracks) return false;
            let shown = false;
            for (let i = 0; i < el.textTracks.length; i++) {{
                if ({en} && !shown) {{
                    el.textTracks[i].mode = 'showing';
                    shown = true;
                }} else {{
                    el.textTracks[i].mode = 'hidden';
                }}
            }}
            return shown;
        }})();"#,
        id = id_json,
        en = en,
    );
    let _ = document::eval(&script).await;
}

fn inline_vtt_to_track_src(vtt: &str, created_object_urls: &mut Vec<String>) -> String {
    if let Some(blob_url) = create_object_url(vtt.as_bytes(), "text/vtt") {
        created_object_urls.push(blob_url.clone());
        return blob_url;
    }
    // Native WebView fallback where `create_object_url` returns `None`: encode as data URI.
    format!("data:text/vtt;charset=utf-8,{}", urlencoding::encode(vtt))
}

#[derive(Props, Clone, PartialEq)]
pub struct VideoSurfaceProps {
    pub video_dom_id: String,
    pub parsed: ParsedVideo,
    pub identity_key: String,
    #[props(default = true)]
    pub active: bool,
    #[props(default = VideoPreloadMode::Active)]
    pub preload_mode: VideoPreloadMode,
    #[props(default = VideoSurfaceMode::AdaptiveVod)]
    pub mode: VideoSurfaceMode,
    #[props(default = false)]
    pub muted: bool,
    #[props(default = false)]
    pub loop_video: bool,
    #[props(default = true)]
    pub native_controls: bool,
    /// When `true` in `ShortLoop`, detects landscape/square videos and frames
    /// them with `object-contain` over a blurred ambient backdrop instead of
    /// cropping the sides.
    #[props(default = true)]
    pub smart_aspect_fit: bool,
    #[props(default = false)]
    pub captions_enabled: bool,
    #[props(default = 1.0)]
    pub playback_rate: f64,
    #[props(default)]
    pub resume_secs: Option<f64>,
    #[props(default = 0)]
    pub retry_nonce: u64,
    /// Optional declaratively-owned cached or authorized playable URL (`blob:` on
    /// Web, authenticated `127.0.0.1` loopback URL on native) so Dioxus VDOM
    /// never overwrites or fights imperatively mutated `<video src>`.
    #[props(default)]
    pub override_url: Option<String>,
    /// When `true`, progressive slot activation (`muted`, `playbackRate`,
    /// `play()`/`pause()`, metadata) is batched through the parent stage's
    /// single streaming `Eval` bridge instead of per-slot `document::eval` calls.
    #[props(default = false)]
    pub external_bridge: bool,
    /// When `true`, omits HTML5 `<track>` elements so external captions never
    /// force `crossorigin="anonymous"` onto non-CORS progressive MP4 hosts.
    #[props(default = false)]
    pub disable_native_tracks: bool,
    /// Bumped by the stage watchdog when active playback freezes past seek-kick
    /// recovery so `VideoSurface` advances to the next candidate cleanly.
    #[props(default = 0)]
    pub stale_failover_nonce: u64,
    /// Optional decoded video dimensions pushed by the external stage bridge.
    #[props(default)]
    pub detected_dimensions_override: Option<(u32, u32)>,
    #[props(default)]
    pub class: String,
    #[props(default)]
    pub on_playing: Option<EventHandler<()>>,
    #[props(default)]
    pub on_pause: Option<EventHandler<()>>,
    #[props(default)]
    pub on_ended: Option<EventHandler<()>>,
    #[props(default)]
    pub on_time_update: Option<EventHandler<VideoPlaybackSnapshot>>,
    #[props(default)]
    pub on_autoplay_blocked: Option<EventHandler<()>>,
    #[props(default)]
    pub on_all_failed: Option<EventHandler<String>>,
    #[props(default)]
    pub on_skip: Option<EventHandler<()>>,
    #[props(default)]
    pub on_quality_levels: Option<EventHandler<Vec<VideoQualityLevel>>>,
    #[props(default)]
    pub on_captions_available: Option<EventHandler<bool>>,
    #[props(default)]
    pub on_captions_resolved: Option<EventHandler<Vec<CaptionTrack>>>,
    /// Invoked whenever `VideoSurface` remounts `<video>` after recovery or swaps
    /// its active `src` so an external stage bridge can rebind listeners and play.
    #[props(default)]
    pub on_media_remount: Option<EventHandler<()>>,
}

#[component]
pub fn VideoSurface(props: VideoSurfaceProps) -> Element {
    let mut candidate_idx = use_signal(|| 0usize);
    let mut all_failed = use_signal(|| false);
    let mut failure_reason = use_signal(|| None::<String>);
    let mut failure_kind: Signal<Option<VideoErrorKind>> = use_signal(|| None);
    let mut confirmed_not_found = use_signal(|| false);
    let mut saw_auth_or_forbidden = use_signal(|| false);
    let mut all_failed_notified = use_signal(|| false);
    let mut auto_retry_attempt = use_signal(|| 0usize);
    let mut local_recovery_count = use_signal(|| 0u32);
    let mut bypassed_override_url: Signal<Option<String>> = use_signal(|| None);
    let mut auth_blob_url: Signal<Option<String>> = use_signal(|| None);
    let mut auth_hls_header: Signal<Option<String>> = use_signal(|| None);
    let mut auth_loading = use_signal(|| false);
    let mut mirror_candidates: Signal<Vec<PlaybackCandidate>> = use_signal(Vec::new);
    let mut has_first_frame = use_signal(|| false);
    let mut is_playing = use_signal(|| false);
    let stage_ctx = dioxus::core::try_consume_context::<VertsStageSurfaceContext>();
    let on_media_remount_cb = props.on_media_remount;
    let notify_media_remount = move || {
        if let Some(cb) = on_media_remount_cb {
            cb.call(());
        }
        if let Some(mut ctx) = stage_ctx
            && let Ok(mut w) = ctx.remount_count.try_write()
        {
            *w = w.saturating_add(1);
        }
    };
    let mut is_buffering = use_signal(|| false);
    let mut detected_dim = use_signal(|| props.parsed.dimensions);
    let mut resolved_captions: Signal<Vec<CaptionTrack>> =
        use_signal(|| props.parsed.captions.direct.clone());
    let mut caption_object_urls: Signal<Vec<String>> = use_signal(Vec::new);
    let mut last_time_emit_ms = use_signal(|| 0u64);
    let mut last_watch_save_ms = use_signal(|| 0u64);
    let mut resume_applied = use_signal(|| false);

    let attach_guard = use_stale_guard();
    let watchdog_guard = use_stale_guard();
    let probe_guard = use_stale_guard();
    let retry_guard = use_stale_guard();
    let caption_guard = use_stale_guard();
    let surface_instance = use_hook(|| NEXT_SURFACE_INSTANCE.fetch_add(1, Ordering::Relaxed));

    // Reset state whenever the target video identity or manual retry nonce changes.
    let reset_key = (props.identity_key.clone(), props.retry_nonce);
    let mut prev_reset_key = use_signal(|| reset_key.clone());
    let parsed_dim_init = props.parsed.dimensions;
    let parsed_captions_init = props.parsed.captions.direct.clone();
    use_effect(use_reactive(&reset_key, move |next_key| {
        if *prev_reset_key.peek() == next_key {
            return;
        }
        prev_reset_key.set(next_key);
        let _ = probe_guard.bump();
        let _ = retry_guard.bump();
        abort_authorized_blob_fetch(surface_instance);
        let stale_urls = std::mem::take(&mut *caption_object_urls.write());
        for url in stale_urls {
            revoke_object_url(Some(&url));
        }
        if let Some(prev_auth_blob) = auth_blob_url.write().take() {
            revoke_webview_blob_url(&prev_auth_blob);
        }
        auth_hls_header.set(None);
        auth_loading.set(false);
        bypassed_override_url.set(None);
        candidate_idx.set(0);
        all_failed.set(false);
        all_failed_notified.set(false);
        failure_reason.set(None);
        failure_kind.set(None);
        confirmed_not_found.set(false);
        saw_auth_or_forbidden.set(false);
        auto_retry_attempt.set(0);
        mirror_candidates.set(Vec::new());
        has_first_frame.set(false);
        is_playing.set(false);
        is_buffering.set(false);
        detected_dim.set(parsed_dim_init);
        resume_applied.set(false);
        resolved_captions.set(parsed_captions_init.clone());
    }));

    // Lazily append up to 2 cached author `kind 10063` Blossom mirror URLs when `sha256` exists.
    let mirror_sha = props.parsed.sha256.clone();
    let mirror_author = props.parsed.pubkey.clone();
    let mirror_mime = props.parsed.primary_mime.clone();
    let existing_urls_for_mirrors: Vec<String> = props
        .parsed
        .playback_candidates
        .iter()
        .map(|c| c.url.clone())
        .collect();
    use_effect(use_reactive(
        (&props.identity_key, &mirror_sha),
        move |(_ident, sha_opt)| {
            let Some(sha) = sha_opt else {
                return;
            };
            let author = mirror_author.clone();
            let ext = mirror_mime
                .as_deref()
                .and_then(blossom_store::extension_for_mime);
            let existing = existing_urls_for_mirrors.clone();
            spawn(async move {
                let extra =
                    lookup_cached_author_blossom_mirrors(&author, &sha, ext, &existing).await;
                if !extra.is_empty() {
                    mirror_candidates.set(extra);
                }
            });
        },
    ));

    // Lazy NIP-71 Kind 39307 caption resolution (only when active or captions toggled on).
    let pending_captions = props.parsed.captions.pending.clone();
    let inline_captions = props.parsed.captions.direct.clone();
    let should_resolve_captions = props.active || props.captions_enabled;
    let on_captions_available = props.on_captions_available;
    let on_captions_resolved = props.on_captions_resolved;
    let skip_native_track_blobs = props.disable_native_tracks;
    use_effect(use_reactive(
        (&props.identity_key, &should_resolve_captions, &pending_captions),
        move |(_id, active_now, pending)| {
            if !inline_captions.is_empty() {
                if let Some(cb) = on_captions_available {
                    cb.call(true);
                }
                if pending.is_empty()
                    && let Some(cb) = on_captions_resolved
                {
                    cb.call(inline_captions.clone());
                }
            }
            if !active_now || pending.is_empty() {
                return;
            }
            let token = caption_guard.bump();
            let base = inline_captions.clone();
            spawn(async move {
                let mut fetched_tracks = Vec::new();
                for req in pending {
                    if let Ok(Some(ev)) = nostr_client::fetch_event_by_coordinate_with_relays(
                        req.kind,
                        req.pubkey_hex.clone(),
                        req.d_tag.clone(),
                        req.relay_hint.into_iter().collect(),
                    )
                    .await
                        && let Some(track) = parse_text_track_event(
                            &ev,
                            req.language.as_deref(),
                            Some(req.track_type.as_str()),
                        )
                    {
                        fetched_tracks.push(track);
                    }
                }
                if caption_guard.is_stale(token) {
                    return;
                }
                let merged = merge_caption_tracks(&base, &fetched_tracks);
                if let Some(cb) = on_captions_resolved {
                    cb.call(merged.clone());
                }
                let mut new_urls = Vec::new();
                let materialized: Vec<CaptionTrack> = if skip_native_track_blobs {
                    merged
                } else {
                    merged
                        .into_iter()
                        .map(|mut t| {
                            if t.url.is_empty()
                                && let Some(ref vtt) = t.inline_content
                            {
                                t.url = inline_vtt_to_track_src(vtt, &mut new_urls);
                            }
                            t
                        })
                        .filter(|t| !t.url.is_empty())
                        .collect()
                };
                let prev_urls = std::mem::replace(&mut *caption_object_urls.write(), new_urls);
                for url in prev_urls {
                    revoke_object_url(Some(&url));
                }
                let has_any = !materialized.is_empty();
                resolved_captions.set(materialized);
                if let Some(cb) = on_captions_available {
                    cb.call(has_any);
                }
            });
        },
    ));

    // Teardown on unmount: abort in-flight BUD-11 fetch, detach HLS worker, pause video,
    // and revoke caption + auth blob URLs.
    let drop_dom_id = props.video_dom_id.clone();
    use_drop(move || {
        abort_authorized_blob_fetch(surface_instance);
        if let Ok(mut guard) = caption_object_urls.try_write() {
            let urls = std::mem::take(&mut *guard);
            for url in urls {
                revoke_object_url(Some(&url));
            }
        }
        if let Ok(mut auth_guard) = auth_blob_url.try_write()
            && let Some(prev_auth) = auth_guard.take()
        {
            revoke_webview_blob_url(&prev_auth);
        }
        let dom_id = drop_dom_id.clone();
        spawn_forever_catch_unwind("video_surface_detach", async move {
            video_detach_scoped(&dom_id, surface_instance).await;
        });
    });

    // Build ordered failover ladder:
    // 1. Local Blossom Cache (`127.0.0.1:24242`) first when available & `sha256` present
    // 2. Healthy NIP-71 playback candidates
    // 3. Up to 2 cached author `kind 10063` Blossom mirrors
    // 4. Recently failed transcoded derivatives (90s cooldown) pushed to the tail
    let candidates: Vec<PlaybackCandidate> = {
        let mut healthy = Vec::new();
        let mut demoted = Vec::new();
        if let Some(ref sha) = props.parsed.sha256
            && blossom_store::is_local_cache_available()
        {
            let ext = props
                .parsed
                .primary_mime
                .as_deref()
                .and_then(blossom_store::extension_for_mime);
            if let Some(local_url) = blossom_store::build_local_cache_url(sha, ext, &[], &[]) {
                healthy.push(PlaybackCandidate {
                    url: local_url,
                    mime_type: props.parsed.primary_mime.clone(),
                    is_hls: false,
                    dimensions: props.parsed.dimensions,
                });
            }
        }
        for cand in props.parsed.playback_candidates.iter() {
            if video_store::is_derivative_recently_failed(&cand.url) {
                demoted.push(cand.clone());
            } else {
                healthy.push(cand.clone());
            }
        }
        for mirror in mirror_candidates.read().iter() {
            if !healthy.iter().any(|c| c.url == mirror.url)
                && !demoted.iter().any(|c| c.url == mirror.url)
            {
                healthy.push(mirror.clone());
            }
        }
        healthy.extend(demoted);
        healthy
    };
    let cur_idx = *candidate_idx.read();
    let current_candidate = candidates.get(cur_idx).cloned();
    let has_candidates = !candidates.is_empty();
    let hls_fallback_idx = candidates.iter().position(|c| c.is_hls);

    // Scope `override_url` strictly to the primary source URL it was materialized for,
    // and ignore it once that ephemeral `blob:` has failed `onerror`.
    let effective_override_url: Option<String> = match (&current_candidate, &props.override_url) {
        (Some(c), Some(ov))
            if !c.is_hls
                && !ov.is_empty()
                && props.parsed.primary_url.as_deref() == Some(c.url.as_str())
                && bypassed_override_url.read().as_deref() != Some(ov.as_str()) =>
        {
            Some(ov.clone())
        }
        _ => None,
    };

    // Helper to execute consent-gated BUD-11 `t=get` authorization for a 401 candidate.
    let mut perform_bud11_authorize = move |url: String, sha256: String, is_hls: bool, persist_host: bool| {
        if *auth_loading.peek() {
            return;
        }
        auth_loading.set(true);
        let p_tok = probe_guard.bump();
        spawn(async move {
            if persist_host
                && let Some(host) = blossom_store::auth::normalize_read_auth_host(&url)
            {
                let mut hosts = SETTINGS.peek().blossom_read_auth_hosts.clone();
                if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
                    hosts.push(host);
                    update_blossom_read_auth_hosts(hosts).await;
                }
            }
            match blossom_store::auth::sign_read_auth_header(&url, &sha256).await {
                Ok(hdr) => {
                    let hdr_str = hdr.to_str().unwrap_or_default().to_string();
                    if probe_guard.is_stale(p_tok) {
                        auth_loading.set(false);
                        return;
                    }
                    if is_hls {
                        auth_hls_header.set(Some(hdr_str));
                        all_failed.set(false);
                        all_failed_notified.set(false);
                        failure_kind.set(None);
                        failure_reason.set(None);
                        has_first_frame.set(false);
                        local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                        notify_media_remount();
                    } else {
                        match fetch_authorized_blob_object_url(surface_instance, &url, &hdr_str).await {
                            Ok(obj_url) => {
                                if probe_guard.is_stale(p_tok) {
                                    revoke_webview_blob_url(&obj_url);
                                } else {
                                    if let Some(old) = auth_blob_url.write().replace(obj_url) {
                                        revoke_webview_blob_url(&old);
                                    }
                                    all_failed.set(false);
                                    all_failed_notified.set(false);
                                    failure_kind.set(None);
                                    failure_reason.set(None);
                                    has_first_frame.set(false);
                                    local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                                    notify_media_remount();
                                }
                            }
                            Err(AuthBlobFetchError::Oversized) => {
                                if let Some(hls_idx) = hls_fallback_idx {
                                    auth_hls_header.set(Some(hdr_str));
                                    candidate_idx.set(hls_idx);
                                    all_failed.set(false);
                                    all_failed_notified.set(false);
                                    failure_kind.set(None);
                                    failure_reason.set(None);
                                    has_first_frame.set(false);
                                    local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                                    notify_media_remount();
                                } else {
                                    failure_reason.set(Some(
                                        "Authorized video exceeds 32 MiB direct buffer limit."
                                            .to_string(),
                                    ));
                                }
                            }
                            Err(AuthBlobFetchError::Aborted) => {}
                            Err(AuthBlobFetchError::Other(e)) => {
                                failure_reason.set(Some(e));
                            }
                        }
                    }
                }
                Err(e) => {
                    failure_reason.set(Some(e));
                }
            }
            auth_loading.set(false);
        });
    };

    // Smart diagnostic failover: probes HTTP status before stepping/blacklisting
    // and schedules automatic retry for `202` processing & transient network drops.
    let candidates_for_fail = candidates.clone();
    let total_candidates = candidates.len();
    let identity_for_fail = props.identity_key.clone();
    let sha_for_fail = props.parsed.sha256.clone();
    let on_all_failed_cb = props.on_all_failed;
    let active_for_auto_retry = props.active;
    let mode_for_fail = props.mode;
    let advance_or_fail = move |reason: String| {
        let cur = *candidate_idx.peek();
        let failed_cand = candidates_for_fail.get(cur).cloned();
        let p_tok = probe_guard.bump();
        let ident = identity_for_fail.clone();
        let sha_opt = sha_for_fail.clone();
        let active_now = active_for_auto_retry;
        let mut auth_trigger = perform_bud11_authorize;

        spawn(async move {
            let err_kind = if let Some(ref c) = failed_cand {
                probe_candidate_error(&c.url, sha_opt.clone(), c.is_hls).await
            } else {
                VideoErrorKind::NotFound404
            };
            if probe_guard.is_stale(p_tok) {
                return;
            }

            // Consent-gated BUD-11 401 handling (never treated as 404).
            if let VideoErrorKind::AuthRequired401 {
                ref url,
                ref sha256,
                is_hls,
                ..
            } = err_kind
            {
                saw_auth_or_forbidden.set(true);
                let has_signer = *nostr_client::HAS_SIGNER.peek();
                if has_signer
                    && let Some(ref sha) = *sha256
                {
                    let configured = blossom_store::peek_servers();
                    let consented = SETTINGS.peek().blossom_read_auth_hosts.clone();
                    if blossom_store::auth::is_host_allowed_for_read_auth(
                        url,
                        &configured,
                        &consented,
                        blossom_store::auth::ReadAuthContext::PublicMedia,
                    ) {
                        auth_trigger(url.clone(), sha.clone(), is_hls, false);
                        return;
                    }
                }
                is_buffering.set(false);
                is_playing.set(false);
                all_failed.set(true);
                failure_kind.set(Some(err_kind));
                failure_reason.set(Some("Authorization required to play this media.".to_string()));
                return;
            }

            if matches!(err_kind, VideoErrorKind::Forbidden403) {
                saw_auth_or_forbidden.set(true);
            }

            if matches!(err_kind, VideoErrorKind::NotFound404) {
                confirmed_not_found.set(true);
            }

            // Demote failed derivative URLs for 90s when another candidate exists.
            if cur + 1 < total_candidates {
                if let Some(ref c) = failed_cand
                    && matches!(
                        err_kind,
                        VideoErrorKind::NotFound404 | VideoErrorKind::MediaProcessing202 { .. }
                    )
                {
                    video_store::mark_derivative_failed(&c.url);
                }
                log::debug!(
                    "VideoSurface [{}]: candidate {}/{} failed ({:?}: {}); stepping to next",
                    ident,
                    cur + 1,
                    total_candidates,
                    err_kind,
                    reason
                );
                has_first_frame.set(false);
                is_playing.set(false);
                candidate_idx.set(cur + 1);
                notify_media_remount();
                return;
            }

            // All candidates exhausted -> classify automatic retry vs terminal failure.
            match err_kind {
                VideoErrorKind::MediaProcessing202 { retry_after_secs } if active_now => {
                    let attempt = *auto_retry_attempt.peek();
                    if attempt < PROCESSING_BACKOFF_SECS.len() {
                        auto_retry_attempt.set(attempt + 1);
                        is_buffering.set(false);
                        is_playing.set(false);
                        all_failed.set(true);
                        failure_kind.set(Some(err_kind));
                        failure_reason.set(Some("Preparing video…".to_string()));
                        let delay_secs = retry_after_secs
                            .map(|s| s.clamp(1, 15))
                            .unwrap_or(PROCESSING_BACKOFF_SECS[attempt]);
                        let r_tok = retry_guard.bump();
                        spawn(async move {
                            sleep_ms((delay_secs * 1000) as u32).await;
                            if !retry_guard.is_stale(r_tok) {
                                all_failed.set(false);
                                all_failed_notified.set(false);
                                failure_kind.set(None);
                                has_first_frame.set(false);
                                candidate_idx.set(0);
                                local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                                notify_media_remount();
                            }
                        });
                        return;
                    }
                }
                VideoErrorKind::NetworkTransient if active_now => {
                    let attempt = *auto_retry_attempt.peek();
                    if attempt < TRANSIENT_BACKOFF_SECS.len() {
                        auto_retry_attempt.set(attempt + 1);
                        is_buffering.set(false);
                        is_playing.set(false);
                        all_failed.set(true);
                        failure_kind.set(Some(err_kind));
                        failure_reason.set(Some(format!(
                            "Network issue — retrying ({}/{})…",
                            attempt + 1,
                            TRANSIENT_BACKOFF_SECS.len()
                        )));
                        let delay_secs = TRANSIENT_BACKOFF_SECS[attempt];
                        let r_tok = retry_guard.bump();
                        spawn(async move {
                            sleep_ms((delay_secs * 1000) as u32).await;
                            if !retry_guard.is_stale(r_tok) {
                                all_failed.set(false);
                                all_failed_notified.set(false);
                                failure_kind.set(None);
                                has_first_frame.set(false);
                                candidate_idx.set(0);
                                local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                                notify_media_remount();
                            }
                        });
                        return;
                    }
                }
                _ => {}
            }

            log::warn!(
                "VideoSurface [{}]: all {} candidate(s) failed ({:?}: {})",
                ident,
                total_candidates,
                err_kind,
                reason
            );
            is_buffering.set(false);
            is_playing.set(false);
            all_failed.set(true);
            let is_404 = *confirmed_not_found.peek()
                && matches!(err_kind, VideoErrorKind::NotFound404)
                && !*saw_auth_or_forbidden.peek();
            failure_kind.set(Some(err_kind));
            failure_reason.set(Some(reason.clone()));
            // Keep confirmed-404 auto-skip in `ShortLoop` strictly session-only;
            // persist broken mark only for non-ShortLoop confirmed 404/410 (never 401/403).
            if is_404 && mode_for_fail != VideoSurfaceMode::ShortLoop {
                video_store::mark_video_broken(&ident);
            }
            let already_notified = *all_failed_notified.peek();
            if let Some(cb) = on_all_failed_cb
                && !already_notified
            {
                all_failed_notified.set(true);
                cb.call(if is_404 {
                    format!("404:{reason}")
                } else {
                    reason
                });
            }
        });
    };

    // Advance candidate when the external stage stale-playback watchdog requests failover.
    let stale_nonce_prop = props.stale_failover_nonce;
    let mut prev_stale_nonce = use_signal(|| stale_nonce_prop);
    let adv_for_stale = advance_or_fail.clone();
    use_effect(use_reactive(&stale_nonce_prop, move |next_nonce| {
        if *prev_stale_nonce.peek() == next_nonce {
            return;
        }
        prev_stale_nonce.set(next_nonce);
        if !*all_failed.peek() {
            adv_for_stale("Playback stalled mid-stream after recovery attempts".to_string());
        }
    }));

    // Main attach / play / pause effect driven by active candidate & slot mode.
    // Deliberately excludes `props.muted` (handled live by the sync effect below)
    // so toggling audio mute never re-attaches HLS or restarts buffering.
    let auth_hls_snap = auth_hls_header.read().clone();
    let auth_blob_snap = auth_blob_url.read().clone();
    let all_failed_snap = *all_failed.read();
    let local_recovery_snap = *local_recovery_count.read();
    let attach_key = AttachKey {
        dom_id: props.video_dom_id.clone(),
        identity_key: props.identity_key.clone(),
        candidate_idx: cur_idx,
        candidate_url: current_candidate.as_ref().map(|c| c.url.clone()),
        candidate_is_hls: current_candidate.as_ref().map(|c| c.is_hls),
        active: props.active,
        preload_mode: props.preload_mode,
        mode: props.mode,
        retry_nonce: props.retry_nonce,
        local_recovery_count: local_recovery_snap,
        all_failed: all_failed_snap,
        external_bridge: props.external_bridge,
        auth_hls_header: auth_hls_snap.clone(),
        auth_blob_url: auth_blob_snap.clone(),
        override_url: effective_override_url.clone(),
    };
    let muted_for_attach = props.muted;
    let on_autoplay_blocked = props.on_autoplay_blocked;
    let on_quality_levels = props.on_quality_levels;
    let resume_secs_prop = props.resume_secs;
    let playback_rate_prop = props.playback_rate;
    let captions_enabled_prop = props.captions_enabled;
    let disable_native_tracks_prop = props.disable_native_tracks;
    let advance_for_attach = advance_or_fail.clone();
    use_effect(use_reactive(&attach_key, move |key: AttachKey| {
        let dom_id = key.dom_id;
        let url_opt = key.candidate_url;
        let is_hls_opt = key.candidate_is_hls;
        let active = key.active;
        let preload_mode = key.preload_mode;
        let mode = key.mode;
        let ext_bridge = key.external_bridge;
        let hls_auth = key.auth_hls_header;
        let muted = muted_for_attach;

        // Report this slot's real active-candidate HLS flag back to `VertsPlayer`
        // so `ConfigureSlot` never tears down HLS after failover onto an HLS rung.
        if let Some(mut ctx) = stage_ctx
            && let Some(cand_hls) = is_hls_opt
        {
            let changed = ctx
                .slot_is_hls
                .try_peek()
                .is_ok_and(|m| m.get(&dom_id).copied() != Some(cand_hls));
            if changed && let Ok(mut m) = ctx.slot_is_hls.try_write() {
                if m.len() > 24 {
                    m.clear();
                }
                m.insert(dom_id.clone(), cand_hls);
            }
        }

        if key.all_failed {
            return;
        }
        let Some(url) = url_opt else {
            return;
        };
        let is_hls = is_hls_opt.unwrap_or(false);
        let token = attach_guard.bump();
        let w_token = watchdog_guard.bump();

        if preload_mode == VideoPreloadMode::MetadataOnly && !active {
            // Keep slot quiet until promoted without racing a newer WarmNext/Active render.
            spawn(async move {
                if attach_guard.is_stale(token) {
                    return;
                }
                video_release_idle_buffer(&dom_id, surface_instance).await;
            });
            return;
        }

        if active && !*has_first_frame.peek() {
            is_buffering.set(true);
        }

        // When `external_bridge` drives progressive `ShortLoop` playback via a single
        // streaming `document::Eval` channel, skip per-slot attach/mute/play evals and
        // run only the 8-second startup stall watchdog here.
        if ext_bridge && !is_hls {
            if active {
                let adv = advance_for_attach.clone();
                spawn(async move {
                    sleep_ms(STALL_WATCHDOG_MS).await;
                    if !watchdog_guard.is_stale(w_token)
                        && !*has_first_frame.peek()
                        && !*all_failed.peek()
                    {
                        let progressed = video_get_snapshot(&dom_id).await.is_some_and(|s| {
                            s.ready_state >= 3
                                || s.current_time > 0.05
                                || (!s.paused && s.ready_state >= 2)
                        });
                        if !progressed && !watchdog_guard.is_stale(w_token) {
                            adv("Playback timed out before first frame".to_string());
                        }
                    }
                });
            }
            return;
        }

        let adv = advance_for_attach.clone();
        spawn(async move {
            if is_hls {
                if let Err(e) = ensure_hls_manager().await {
                    if !attach_guard.is_stale(token) && active {
                        adv(format!("HLS unavailable: {e}"));
                    }
                    return;
                }
                if attach_guard.is_stale(token) {
                    return;
                }
                let id_json = serde_json::to_string(&dom_id).unwrap_or_default();
                let url_json = serde_json::to_string(&url).unwrap_or_default();
                let mode_json = serde_json::to_string(mode.hls_mode_name()).unwrap_or_default();
                let allow_onion = crate::platform::http::is_proxy_active();
                let scoped_auth = hls_auth.as_ref().and_then(|h| {
                    hls_auth_origin_for_stream(&url, allow_onion).map(|origin| (h, origin))
                });
                let (auth_json, auth_origin_json) = match scoped_auth {
                    Some((h, origin)) => (
                        serde_json::to_string(h).unwrap_or_else(|_| "null".to_string()),
                        serde_json::to_string(&origin).unwrap_or_else(|_| "null".to_string()),
                    ),
                    None => ("null".to_string(), "null".to_string()),
                };
                let script = format!(
                    r#"return (async () => {{
                        if (!window.hlsManager) return {{ type: 'error', error: 'HLS manager unavailable' }};
                        return await window.hlsManager.attachToMedia({id}, {url}, {{ mode: {mode}, forceHls: true, authHeader: {auth}, authOrigin: {auth_origin}, allowOnionHttp: {allow_onion} }});
                    }})();"#,
                    id = id_json,
                    url = url_json,
                    mode = mode_json,
                    auth = auth_json,
                    auth_origin = auth_origin_json,
                    allow_onion = allow_onion,
                );
                let result = document::eval(&script).await;
                if attach_guard.is_stale(token) {
                    return;
                }
                match result {
                    Ok(val) => {
                        let rtype = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if rtype == "error" {
                            let err = val
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("HLS stream error")
                                .to_string();
                            if active {
                                adv(err);
                            }
                            return;
                        }
                        if rtype == "cancelled" {
                            return;
                        }
                        if let Some(cb) = on_quality_levels {
                            let q_script = format!(
                                r#"return (window.hlsManager && window.hlsManager.getQualityLevels) ? window.hlsManager.getQualityLevels({id}) : [];"#,
                                id = id_json,
                            );
                            if let Ok(q_val) = document::eval(&q_script).await
                                && let Ok(levels) = serde_json::from_value::<Vec<VideoQualityLevel>>(q_val)
                            {
                                cb.call(levels);
                            }
                        }
                    }
                    Err(e) => {
                        if active {
                            adv(format!("HLS attach eval failed: {e:?}"));
                        }
                        return;
                    }
                }
            } else {
                // Ensure any previous HLS worker is detached before progressive playback.
                let id_json = serde_json::to_string(&dom_id).unwrap_or_default();
                let _ = document::eval(&format!(
                    "if (window.hlsManager) window.hlsManager.detach({id}); return true;",
                    id = id_json,
                ))
                .await;
                if let Some(cb) = on_quality_levels {
                    cb.call(Vec::new());
                }
            }

            if attach_guard.is_stale(token) {
                return;
            }

            if !ext_bridge {
                video_set_muted(&dom_id, muted).await;
                if (playback_rate_prop - 1.0).abs() > 0.01 {
                    video_set_playback_rate(&dom_id, playback_rate_prop).await;
                }
                if captions_enabled_prop && !disable_native_tracks_prop {
                    apply_captions_enabled(&dom_id, true).await;
                }
            }

            if active {
                if !*resume_applied.peek()
                    && let Some(secs) = resume_secs_prop
                    && secs >= 5.0
                {
                    resume_applied.set(true);
                    video_seek_to(&dom_id, secs).await;
                }
                let id_json = serde_json::to_string(&dom_id).unwrap_or_default();
                let muted_js = if muted { "true" } else { "false" };
                let play_script = format!(
                    r#"return (async () => {{
                        const el = document.getElementById({id});
                        if (!el) return 'missing';
                        el.muted = {m};
                        try {{
                            await el.play();
                            return 'playing';
                        }} catch (e) {{
                            if (e && e.name === 'NotAllowedError' && !el.muted) {{
                                el.muted = true;
                                try {{
                                    await el.play();
                                    return 'muted-autoplay';
                                }} catch (_e2) {{
                                    return 'blocked';
                                }}
                            }}
                            if (e && e.name === 'AbortError') return 'aborted';
                            return 'error:' + (e && e.message ? e.message : 'play failed');
                        }}
                    }})();"#,
                    id = id_json,
                    m = muted_js,
                );
                let outcome = document::eval(&play_script)
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_else(|| "blocked".to_string());
                if attach_guard.is_stale(token) {
                    return;
                }
                match outcome.as_str() {
                    "muted-autoplay" => {
                        if let Some(cb) = on_autoplay_blocked {
                            cb.call(());
                        }
                    }
                    "blocked" => {
                        is_buffering.set(false);
                        if let Some(cb) = on_autoplay_blocked {
                            cb.call(());
                        }
                    }
                    other if other.starts_with("error:") => {
                        adv(other.trim_start_matches("error:").to_string());
                        return;
                    }
                    _ => {}
                }

                // 8-second stall watchdog for active playback startup.
                sleep_ms(STALL_WATCHDOG_MS).await;
                if !watchdog_guard.is_stale(w_token) && !*has_first_frame.peek() && !*all_failed.peek() {
                    // Confirm via snapshot whether playback actually started before failing over.
                    let progressed = video_get_snapshot(&dom_id)
                        .await
                        .is_some_and(|s| s.ready_state >= 3 || s.current_time > 0.05 || (!s.paused && s.ready_state >= 2));
                    if !progressed && !watchdog_guard.is_stale(w_token) {
                        adv("Playback timed out before first frame".to_string());
                    }
                }
            } else {
                // Non-active warm slide: ensure paused and rewound to start.
                let id_json = serde_json::to_string(&dom_id).unwrap_or_default();
                let _ = document::eval(&format!(
                    r#"return (() => {{
                        const el = document.getElementById({id});
                        if (el) {{
                            try {{ el.pause(); }} catch (_e) {{}}
                            if (el.currentTime > 0.1) {{
                                try {{ el.currentTime = 0; }} catch (_e) {{}}
                            }}
                        }}
                        return true;
                    }})();"#,
                    id = id_json,
                ))
                .await;
            }
        });
    }));

    // Sync muted / speed / captions live without re-attaching media (skips redundant
    // mount-time run and skips completely when the external stage bridge owns them).
    let dom_id_sync = props.video_dom_id.clone();
    let muted_sync = props.muted;
    let rate_sync_millis = (props.playback_rate * 1000.0).round() as i64;
    let captions_sync = props.captions_enabled;
    let ext_bridge_sync = props.external_bridge;
    let disable_tracks_sync = props.disable_native_tracks;
    let sync_key = (
        dom_id_sync,
        muted_sync,
        rate_sync_millis,
        captions_sync,
        ext_bridge_sync,
        disable_tracks_sync,
    );
    let mut prev_sync_key = use_signal(|| sync_key.clone());
    use_effect(use_reactive(&sync_key, move |next_key| {
        if *prev_sync_key.peek() == next_key {
            return;
        }
        prev_sync_key.set(next_key.clone());
        let (dom_id, muted, rate_ms, captions, ext_bridge, disable_tracks) = next_key;
        if ext_bridge {
            return;
        }
        let rate = rate_ms as f64 / 1000.0;
        spawn(async move {
            video_set_muted(&dom_id, muted).await;
            video_set_playback_rate(&dom_id, rate).await;
            if !disable_tracks {
                apply_captions_enabled(&dom_id, captions).await;
            }
        });
    }));

    // BlurHash/ThumbHash instant placeholder background.
    let thumbhash_prop = props.parsed.thumbhash.clone();
    let blurhash_prop = props.parsed.blurhash.clone();
    let placeholder_bg = use_memo(use_reactive!(|thumbhash_prop, blurhash_prop| {
        media_placeholder_data_url(thumbhash_prop.as_deref(), blurhash_prop.as_deref(), 24, 24)
    }));

    // Determine smart aspect fit & legacy stretched-square restoration for `ShortLoop`.
    let effective_dim = props.detected_dimensions_override.or_else(|| *detected_dim.read());
    let is_legacy_stretched_square = effective_dim
        .is_some_and(|(w, h)| is_legacy_stretched_square_frame(&props.parsed, w, h));
    let is_wide_in_portrait = props.mode == VideoSurfaceMode::ShortLoop
        && props.smart_aspect_fit
        && !is_legacy_stretched_square
        && effective_dim
            .is_some_and(|(w, h)| w > 0 && h > 0 && (w as f32 / h as f32) > 0.92);

    let video_fit_class = if is_legacy_stretched_square {
        "w-full aspect-square object-fill relative z-[1] my-auto"
    } else if props.mode == VideoSurfaceMode::ShortLoop {
        if is_wide_in_portrait {
            "w-full h-full object-contain relative z-[1]"
        } else {
            "w-full h-full object-cover relative z-[1]"
        }
    } else {
        "w-full h-full object-contain relative z-[1]"
    };

    let auth_required_or_pending = *auth_loading.read()
        || matches!(
            failure_kind.read().as_ref(),
            Some(VideoErrorKind::AuthRequired401 { .. })
        )
        || auth_blob_snap.is_some()
        || auth_hls_snap.is_some();
    let poster_url = (!auth_required_or_pending)
        .then(|| props.parsed.thumbnail.clone())
        .flatten();
    let placeholder_data = placeholder_bg();
    let show_poster_layer = !*has_first_frame.read() && !all_failed_snap;
    let direct_src = match (&current_candidate, props.preload_mode) {
        (Some(c), mode) if !c.is_hls && (mode != VideoPreloadMode::MetadataOnly || props.active) => {
            Some(
                auth_blob_snap
                    .or_else(|| effective_override_url.clone())
                    .unwrap_or_else(|| c.url.clone()),
            )
        }
        _ => None,
    };
    let tracks_snapshot = if props.disable_native_tracks {
        Vec::new()
    } else {
        resolved_captions.read().clone()
    };
    // Only request CORS mode when loading external HTTP(S) `<track>` captions;
    // unconditional `crossorigin="anonymous"` blocks progressive MP4/WebM hosts
    // that omit `Access-Control-Allow-Origin`.
    let needs_crossorigin = tracks_snapshot
        .iter()
        .any(|t| t.url.starts_with("http://") || t.url.starts_with("https://"));
    let rendered_tracks: Vec<RenderedCaptionTrack> = tracks_snapshot
        .into_iter()
        .enumerate()
        .filter(|(_, track)| !track.url.is_empty())
        .map(|(i, track)| {
            let lang = track.language.as_deref().unwrap_or("en").to_string();
            let label = track
                .language
                .as_deref()
                .map(|l| l.to_ascii_uppercase())
                .unwrap_or_else(|| "Captions".to_string());
            RenderedCaptionTrack {
                key: format!("{i}-{}", track.url),
                kind: track.kind,
                url: track.url,
                lang,
                label,
                is_default: i == 0 && props.captions_enabled,
            }
        })
        .collect();

    if !has_candidates || *all_failed.read() {
        let reason_text = failure_reason
            .read()
            .clone()
            .unwrap_or_else(|| "No playable video source available".to_string());
        let err_kind_snap = failure_kind.read().clone();
        let is_processing = matches!(err_kind_snap, Some(VideoErrorKind::MediaProcessing202 { .. }));
        let has_signer_now = *nostr_client::HAS_SIGNER.read();
        let is_auth_loading = *auth_loading.read();
        let identity_retry = props.identity_key.clone();
        return rsx! {
            div {
                class: "relative w-full h-full flex flex-col items-center justify-center bg-black/95 text-white p-6 text-center gap-3 {props.class}",
                "data-verts-no-swipe": "",
                if let Some(bg) = placeholder_data.clone() {
                    img {
                        src: "{bg}",
                        alt: "",
                        class: "absolute inset-0 w-full h-full object-cover opacity-35 blur-xl pointer-events-none",
                    }
                }
                div { class: "relative z-10 flex flex-col items-center gap-3 max-w-xs",
                    if let Some(VideoErrorKind::AuthRequired401 {
                        url: auth_url,
                        host: auth_host,
                        sha256: auth_sha,
                        is_hls: auth_is_hls,
                    }) = err_kind_snap
                    {
                        div { class: "w-12 h-12 rounded-full bg-white/10 flex items-center justify-center",
                            LockIcon { class: "w-6 h-6 text-primary".to_string() }
                        }
                        p { class: "text-sm font-medium", "Authorize {auth_host} to watch" }
                        p { class: "text-xs text-white/70",
                            "This media host requires signed Nostr viewer authorization (BUD-11)."
                        }
                        if has_signer_now && let Some(sha_hex) = auth_sha {
                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                button {
                                    r#type: "button",
                                    disabled: is_auth_loading,
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-60",
                                    onclick: {
                                        let u = auth_url.clone();
                                        let s = sha_hex.clone();
                                        move |e| {
                                            e.stop_propagation();
                                            perform_bud11_authorize(u.clone(), s.clone(), auth_is_hls, false);
                                        }
                                    },
                                    if is_auth_loading {
                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                    }
                                    span { "Authorize once" }
                                }
                                button {
                                    r#type: "button",
                                    disabled: is_auth_loading,
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full bg-white/15 hover:bg-white/25 text-white text-xs font-medium transition cursor-pointer disabled:opacity-60",
                                    onclick: {
                                        let u = auth_url.clone();
                                        let s = sha_hex.clone();
                                        move |e| {
                                            e.stop_propagation();
                                            perform_bud11_authorize(u.clone(), s.clone(), auth_is_hls, true);
                                        }
                                    },
                                    span { "Always allow" }
                                }
                            }
                        } else {
                            p { class: "text-xs text-amber-300/90",
                                "Sign in with a Nostr account to authorize playback."
                            }
                        }
                        if let Some(skip_cb) = props.on_skip {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-1.5 rounded-full bg-white/10 hover:bg-white/20 text-white/90 text-xs font-medium transition cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    skip_cb.call(());
                                },
                                span { "Skip" }
                            }
                        }
                    } else if is_processing {
                        div { class: "w-12 h-12 rounded-full bg-white/10 flex items-center justify-center",
                            SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                        }
                        p { class: "text-sm font-medium", "Preparing video…" }
                        p { class: "text-xs text-white/70", "Still transcoding on the media server. Retrying automatically." }
                        if let Some(skip_cb) = props.on_skip {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-white/10 hover:bg-white/20 text-white/90 text-xs font-medium transition cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    skip_cb.call(());
                                },
                                span { "Skip" }
                            }
                        }
                    } else {
                        div { class: "w-12 h-12 rounded-full bg-white/10 flex items-center justify-center",
                            AlertTriangleIcon { class: "w-6 h-6 text-amber-400".to_string() }
                        }
                        p { class: "text-sm font-medium", "Video unavailable" }
                        p { class: "text-xs text-white/70 line-clamp-2", "{reason_text}" }
                        div { class: "flex items-center gap-2",
                            if has_candidates {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-white/15 hover:bg-white/25 text-white text-xs font-medium transition cursor-pointer",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        let _ = retry_guard.bump();
                                        video_store::unmark_video_broken(&identity_retry);
                                        all_failed.set(false);
                                        all_failed_notified.set(false);
                                        failure_reason.set(None);
                                        failure_kind.set(None);
                                        confirmed_not_found.set(false);
                                        saw_auth_or_forbidden.set(false);
                                        auto_retry_attempt.set(0);
                                        has_first_frame.set(false);
                                        candidate_idx.set(0);
                                        local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                                        notify_media_remount();
                                    },
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Retry" }
                                }
                            }
                            if let Some(skip_cb) = props.on_skip {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-white/10 hover:bg-white/20 text-white/90 text-xs font-medium transition cursor-pointer",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        skip_cb.call(());
                                    },
                                    span { "Skip" }
                                }
                            }
                        }
                    }
                }
            }
        };
    }

    let dom_id_meta = props.video_dom_id.clone();
    let ext_bridge_meta = props.external_bridge;
    let disable_tracks_meta = props.disable_native_tracks;
    let dom_id_time = props.video_dom_id.clone();
    let identity_playing = props.identity_key.clone();
    let identity_watch = props.identity_key.clone();
    let mode_watch = props.mode;
    let on_playing_cb = props.on_playing;
    let on_pause_cb = props.on_pause;
    let on_ended_cb = props.on_ended;
    let on_time_update_cb = props.on_time_update;
    let advance_for_err = advance_or_fail.clone();
    let active_for_err = props.active;
    let active_override_for_err = effective_override_url.clone();
    let primary_url_for_err = props.parsed.primary_url.clone();
    let active_for_waiting = props.active;
    let dom_id_wait = props.video_dom_id.clone();
    let advance_for_wait = advance_or_fail;

    rsx! {
        div { class: "relative w-full h-full overflow-hidden bg-black flex items-center justify-center {props.class}",
            // Ambient blurred backdrop for BlurHash/ThumbHash or wide videos in portrait stages.
            if let Some(bg) = placeholder_data {
                img {
                    src: "{bg}",
                    alt: "",
                    class: "absolute inset-0 w-full h-full object-cover scale-110 blur-2xl opacity-75 pointer-events-none select-none",
                }
            }
            if is_wide_in_portrait {
                if let Some(ref poster) = poster_url {
                    img {
                        src: "{poster}",
                        alt: "",
                        class: "absolute inset-0 w-full h-full object-cover scale-110 blur-2xl opacity-45 pointer-events-none select-none",
                    }
                }
            }

            // Poster layer shown until the first frame decodes (prevents black flashes).
            if show_poster_layer {
                if let Some(ref poster) = poster_url {
                    img {
                        src: "{poster}",
                        alt: "{props.parsed.display_title()}",
                        class: "absolute inset-0 w-full h-full object-cover z-[2] pointer-events-none select-none transition-opacity duration-200",
                    }
                }
            }

            video {
                id: "{props.video_dom_id}",
                "data-surface-instance": "{surface_instance}",
                class: "{video_fit_class}",
                src: direct_src,
                poster: poster_url,
                preload: "{props.preload_mode.html_preload_attr()}",
                controls: props.native_controls,
                r#loop: props.loop_video,
                muted: props.muted,
                playsinline: true,
                crossorigin: needs_crossorigin.then_some("anonymous"),
                onloadedmetadata: move |_| {
                    if ext_bridge_meta {
                        return;
                    }
                    let dom_id = dom_id_meta.clone();
                    let captions_on = props.captions_enabled && !disable_tracks_meta;
                    spawn(async move {
                        if let Some(snap) = video_get_snapshot(&dom_id).await
                            && snap.video_width > 0
                            && snap.video_height > 0
                        {
                            detected_dim.set(Some((snap.video_width, snap.video_height)));
                        }
                        if captions_on {
                            apply_captions_enabled(&dom_id, true).await;
                        }
                    });
                },
                onloadeddata: move |_| {
                    has_first_frame.set(true);
                    is_buffering.set(false);
                },
                oncanplay: move |_| {
                    is_buffering.set(false);
                },
                onplay: move |_| {
                    is_playing.set(true);
                },
                onplaying: move |_| {
                    let _ = watchdog_guard.bump();
                    has_first_frame.set(true);
                    is_playing.set(true);
                    is_buffering.set(false);
                    video_store::unmark_video_broken(&identity_playing);
                    if let Some(cb) = on_playing_cb {
                        cb.call(());
                    }
                },
                onpause: move |_| {
                    is_playing.set(false);
                    is_buffering.set(false);
                    if let Some(cb) = on_pause_cb {
                        cb.call(());
                    }
                },
                onwaiting: move |_| {
                    if active_for_waiting {
                        is_buffering.set(true);
                        let w_tok = watchdog_guard.bump();
                        let dom_id = dom_id_wait.clone();
                        let adv = advance_for_wait.clone();
                        spawn(async move {
                            sleep_ms(STALL_WATCHDOG_MS).await;
                            if !watchdog_guard.is_stale(w_tok) && *is_buffering.peek() && !*all_failed.peek() {
                                let still_stalled = video_get_snapshot(&dom_id)
                                    .await
                                    .is_some_and(|s| !s.paused && s.ready_state < 3);
                                if still_stalled && !watchdog_guard.is_stale(w_tok) {
                                    adv("Playback stalled while buffering".to_string());
                                }
                            }
                        });
                    }
                },
                onstalled: move |_| {
                    if active_for_waiting && !*has_first_frame.peek() {
                        is_buffering.set(true);
                    }
                },
                onended: move |_| {
                    is_playing.set(false);
                    if let Some(cb) = on_ended_cb {
                        cb.call(());
                    }
                },
                ontimeupdate: move |_| {
                    let now = now_millis();
                    let need_emit = on_time_update_cb.is_some()
                        && now.saturating_sub(*last_time_emit_ms.peek()) >= TIME_UPDATE_THROTTLE_MS;
                    let need_save = mode_watch == VideoSurfaceMode::AdaptiveVod
                        && now.saturating_sub(*last_watch_save_ms.peek()) >= WATCH_SAVE_INTERVAL_MS;
                    if !need_emit && !need_save {
                        return;
                    }
                    if need_emit {
                        last_time_emit_ms.set(now);
                    }
                    if need_save {
                        last_watch_save_ms.set(now);
                    }
                    let dom_id = dom_id_time.clone();
                    let ident = identity_watch.clone();
                    spawn(async move {
                        if let Some(snap) = video_get_snapshot(&dom_id).await {
                            if need_save && snap.duration > 15.0 {
                                video_store::save_watch_position(
                                    &ident,
                                    snap.current_time,
                                    snap.duration,
                                );
                            }
                            if need_emit
                                && let Some(cb) = on_time_update_cb
                            {
                                cb.call(snap);
                            }
                        }
                    });
                },
                onerror: move |_| {
                    if !active_for_err || *all_failed.peek() {
                        return;
                    }
                    if auth_blob_url.peek().is_none()
                        && let Some(ref ov) = active_override_for_err
                    {
                        bypassed_override_url.set(Some(ov.clone()));
                        if let Some(ref remote) = primary_url_for_err {
                            crate::stores::verts_prefetch::remove_slot_override_if_matches(
                                remote, ov,
                            );
                        }
                        has_first_frame.set(false);
                        local_recovery_count.with_mut(|n| *n = n.saturating_add(1));
                        notify_media_remount();
                        return;
                    }
                    advance_for_err("Media element decode or network error".to_string());
                },
                for track in rendered_tracks {
                    track {
                        key: "{track.key}",
                        kind: "{track.kind}",
                        src: "{track.url}",
                        srclang: "{track.lang}",
                        label: "{track.label}",
                        default: track.is_default,
                    }
                }
            }

            // Subtle buffering spinner when active and loading.
            if props.active && *is_buffering.read() {
                div { class: "absolute inset-0 z-[3] flex items-center justify-center pointer-events-none",
                    div { class: "w-10 h-10 rounded-full bg-black/55 backdrop-blur-sm flex items-center justify-center text-white",
                        SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod hls_auth_origin_tests {
    use super::hls_auth_origin_for_stream;

    #[test]
    fn hls_auth_origin_requires_https_or_proxied_onion_and_rejects_credentials() {
        assert_eq!(
            hls_auth_origin_for_stream("https://cdn.example.com:8443/live/master.m3u8", false)
                .as_deref(),
            Some("https://cdn.example.com:8443")
        );
        assert_eq!(
            hls_auth_origin_for_stream("https://CDN.Example.COM/live/master.m3u8", false)
                .as_deref(),
            Some("https://cdn.example.com")
        );
        // Clearnet HTTP must never receive BUD-11 Authorization headers.
        assert_eq!(
            hls_auth_origin_for_stream("http://cdn.example.com/live/master.m3u8", false),
            None
        );
        assert_eq!(
            hls_auth_origin_for_stream("http://cdn.example.com/live/master.m3u8", true),
            None
        );
        // Embedded credentials and control chars are rejected.
        assert_eq!(
            hls_auth_origin_for_stream("https://user:pass@cdn.example.com/live.m3u8", false),
            None
        );
        assert_eq!(
            hls_auth_origin_for_stream("https://cdn.example.com/\r\nmaster.m3u8", false),
            None
        );
        // .onion requires active Tor/SOCKS5 proxy for both http and https.
        assert_eq!(
            hls_auth_origin_for_stream("http://example1234567890.onion/master.m3u8", false),
            None
        );
        assert_eq!(
            hls_auth_origin_for_stream("https://example1234567890.onion/master.m3u8", false),
            None
        );
        assert_eq!(
            hls_auth_origin_for_stream("http://example1234567890.onion/master.m3u8", true)
                .as_deref(),
            Some("http://example1234567890.onion")
        );
    }
}
