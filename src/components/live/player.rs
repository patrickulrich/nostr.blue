//! LiveStreamPlayer — Unified HTML5 + `hls.js` video player across Web, Desktop, and Android.
//!
//! Features:
//! - Dedicated `live-video` HLS profile (low-latency, higher retries, automatic network/media recovery)
//! - Multi-URL failover across alternate `streaming` tags
//! - HLS Quality Picker (`Auto`, `1080p`, `720p`, etc.)
//! - Live-Edge latency indicator & 1-click "Jump to Live"
//! - Native browser Picture-in-Picture, in-app Mini-Player popout, and Theater Mode toggle
//! - Keyboard shortcuts (`M` mute, `F` fullscreen, `T` theater, `J` jump to live)

use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use dioxus::prelude::*;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct HlsQualityLevel {
    index: i32,
    bitrate: u64,
    #[serde(default)]
    height: u32,
    name: String,
}

fn build_stream_setup_script(
    video_id: &str,
    stream_url: &str,
    autoplay: bool,
    is_live: bool,
    muted: bool,
    prefer_native: bool,
    init_token: &str,
) -> String {
    let video_id_json = serde_json::to_string(video_id).unwrap_or_default();
    let stream_url_json = serde_json::to_string(stream_url).unwrap_or_default();
    let init_token_json = serde_json::to_string(init_token).unwrap_or_default();
    let mode_json = serde_json::to_string(if is_live { "live-video" } else { "vod" })
        .unwrap_or_else(|_| "\"live-video\"".to_string());
    let autoplay_str = if autoplay { "true" } else { "false" };
    let muted_str = if muted { "true" } else { "false" };
    let prefer_native_str = if prefer_native { "true" } else { "false" };
    format!(
        r#"
            return (async () => {{
                try {{
                    let video = document.getElementById({video_id});
                    if (!video) return "error:Video element not found";

                    let url = {stream_url};
                    let initToken = {init_token};
                    let isHls = url.toLowerCase().includes('.m3u8');
                    video.dataset.streamToken = initToken;
                    video.dataset.streamUrl = url;
                    video.dataset.streamBackend = '';
                    if ({muted}) {{
                        video.muted = true;
                    }}

                    window.__nostrLiveErrors = window.__nostrLiveErrors || {{}};
                    delete window.__nostrLiveErrors[{video_id}];
                    if (!window.__nostrLiveErrorListenerInstalled) {{
                        window.__nostrLiveErrorListenerInstalled = true;
                        window.addEventListener('hls-stream-error', (ev) => {{
                            if (ev && ev.detail && ev.detail.elementId) {{
                                window.__nostrLiveErrors[ev.detail.elementId] = ev.detail.error || 'Stream disconnected';
                            }}
                        }});
                    }}

                    if (window.hlsManager) {{
                        window.hlsManager.detach({video_id});
                    }}

                    let backend = 'native';
                    if (!isHls) {{
                        if (video.dataset.streamToken !== initToken) {{
                            return "cancelled";
                        }}
                        video.removeAttribute('src');
                        video.load();
                        video.src = url;
                    }} else if (window.hlsManager) {{
                        let result = await window.hlsManager.attachToMedia(
                            {video_id},
                            url,
                            {{ mode: {mode}, preferNative: {prefer_native} }}
                        );
                        if (video.dataset.streamToken !== initToken) {{
                            return "cancelled";
                        }}
                        if (result && result.type === 'error') {{
                            return "error:" + (result.error || "Failed to attach HLS stream");
                        }}
                        if (result && result.type === 'cancelled') {{
                            return "cancelled";
                        }}
                        backend = (result && (result.backend || result.type)) || 'hls.js';
                    }} else {{
                        return "error:HLS manager unavailable";
                    }}

                    video.dataset.streamBackend = backend;

                    if ({autoplay}) {{
                        const playOutcome = await new Promise((resolve) => {{
                            let settled = false;
                            const finish = (val) => {{
                                if (!settled) {{
                                    settled = true;
                                    clearTimeout(timer);
                                    resolve(val);
                                }}
                            }};
                            // Bound play() await so broken-PDT MSE streams never wedge the
                            // loading spinner forever; the first-frame watchdog handles fallback.
                            const timer = setTimeout(() => finish('pending'), 4000);
                            Promise.resolve(video.play())
                                .then(() => finish('playing'))
                                .catch(async (e) => {{
                                    if (e && e.name === 'NotAllowedError' && !video.muted) {{
                                        video.muted = true;
                                        try {{
                                            await video.play();
                                            finish('muted');
                                        }} catch (_e2) {{
                                            finish('blocked');
                                        }}
                                        return;
                                    }}
                                    if (e && e.name === 'NotAllowedError') {{
                                        finish('blocked');
                                        return;
                                    }}
                                    if (e && e.name === 'AbortError') {{
                                        finish('aborted');
                                        return;
                                    }}
                                    finish('error:' + ((e && e.message) || 'Autoplay failed'));
                                }});
                        }});
                        if (video.dataset.streamToken !== initToken) {{
                            return "cancelled";
                        }}
                        if (playOutcome.startsWith('error:')) {{
                            return playOutcome;
                        }}
                        if (playOutcome === 'muted') {{
                            return "muted:" + backend;
                        }}
                        if (playOutcome === 'blocked') {{
                            return "blocked:" + backend;
                        }}
                        if (playOutcome === 'aborted') {{
                            return "aborted:" + backend;
                        }}
                    }}

                    return "success:" + backend;
                }} catch (e) {{
                    console.error('[Live] Player setup error:', e);
                    return "error:" + (e.message || "Unknown error");
                }}
            }})();
        "#,
        video_id = video_id_json,
        stream_url = stream_url_json,
        init_token = init_token_json,
        mode = mode_json,
        autoplay = autoplay_str,
        muted = muted_str,
        prefer_native = prefer_native_str,
    )
}

fn parse_stream_setup_result(val: serde_json::Value) -> String {
    match val {
        serde_json::Value::String(result) => result,
        serde_json::Value::Null => {
            log::warn!("[Live] Stream setup returned null");
            "error:Stream setup returned no result".to_string()
        }
        other => {
            log::warn!("[Live] Stream setup returned unexpected result: {other}");
            "error:Stream setup returned unexpected result".to_string()
        }
    }
}

#[derive(Clone, Copy)]
struct StreamSetupState {
    init_gen: StaleGuard,
    mounted: Signal<bool>,
    error: Signal<Option<String>>,
    loading: Signal<bool>,
    reconnecting: Signal<bool>,
    playback_blocked: Signal<bool>,
    muted_autoplay: Signal<bool>,
    quality_levels: Signal<Vec<HlsQualityLevel>>,
    selected_quality: Signal<i32>,
}

fn stream_requires_hls(stream_url: &str) -> bool {
    stream_url.to_ascii_lowercase().contains(".m3u8")
}

async fn detach_stream(video_id: &str) {
    let video_id_json = serde_json::to_string(video_id).unwrap_or_default();
    let _ = document::eval(&format!(
        r#"
        (() => {{
            const video = document.getElementById({id});
            if (window.__nostrLiveErrors) {{
                delete window.__nostrLiveErrors[{id}];
            }}
            if (window.hlsManager) {{
                window.hlsManager.detach({id});
            }}
            if (video) {{
                try {{
                    video.pause();
                }} catch (_e) {{}}
                video.removeAttribute('src');
                delete video.dataset.streamToken;
                delete video.dataset.streamUrl;
                video.load();
            }}
            return true;
        }})()
        "#,
        id = video_id_json
    ))
    .await;
}

async fn detach_stream_if_current(video_id: &str, expected_token: &str) {
    let video_id_json = serde_json::to_string(video_id).unwrap_or_default();
    let expected_token_json = serde_json::to_string(expected_token).unwrap_or_default();
    let _ = document::eval(&format!(
        r#"
        (() => {{
            const video = document.getElementById({id});
            if (!video || video.dataset.streamToken !== {tok}) {{
                return false;
            }}
            try {{
                video.pause();
            }} catch (_e) {{}}
            video.src = '';
            video.removeAttribute('src');
            delete video.dataset.streamToken;
            delete video.dataset.streamUrl;
            video.load();
            if (window.hlsManager) {{
                window.hlsManager.detach({id});
            }}
            return true;
        }})()
        "#,
        id = video_id_json,
        tok = expected_token_json,
    ))
    .await;
}

async fn fetch_quality_levels(video_id: &str) -> Vec<HlsQualityLevel> {
    let id_json = serde_json::to_string(video_id).unwrap_or_default();
    let script = format!(
        r#"return (window.hlsManager && window.hlsManager.getQualityLevels) ? window.hlsManager.getQualityLevels({id}) : [];"#,
        id = id_json
    );
    match document::eval(&script).await {
        Ok(val) => serde_json::from_value(val).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

#[derive(Clone, Copy)]
struct StreamPlaybackOpts {
    autoplay: bool,
    is_live: bool,
    muted: bool,
    prefer_native: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachOutcome {
    OkHlsJs,
    OkOther,
    Failed,
}

const STARTUP_WATCHDOG_MS: u32 = 10_000;
const MAX_LIVE_AUTO_RECONNECTS: u32 = 3;

async fn inspect_startup_stall_and_native_capable(video_id: &str, init_token: &str) -> bool {
    let id_json = serde_json::to_string(video_id).unwrap_or_default();
    let tok_json = serde_json::to_string(init_token).unwrap_or_default();
    let script = format!(
        r#"
        (() => {{
            const v = document.getElementById({id});
            if (!v || v.dataset.streamToken !== {tok}) return false;
            if (v.dataset.streamBackend !== 'hls.js') return false;
            const hasBuffer = v.buffered && v.buffered.length > 0;
            const stalled = v.readyState < 2 && !hasBuffer && (v.currentTime || 0) < 0.05 && !v.paused;
            if (!stalled) return false;
            return Boolean(window.hlsManager && window.hlsManager.canPlayNativeHls && window.hlsManager.canPlayNativeHls(v));
        }})()
        "#,
        id = id_json,
        tok = tok_json,
    );
    document::eval(&script)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

async fn read_video_element_error(video_id: &str) -> Option<String> {
    let id_json = serde_json::to_string(video_id).unwrap_or_default();
    let script = format!(
        r#"
        (() => {{
            const v = document.getElementById({id});
            if (!v || !v.dataset.streamToken) return null;
            if (!v.error) return null;
            const codeMap = {{
                1: 'Playback aborted',
                2: 'Network error while loading stream',
                3: 'Media decode error',
                4: 'Stream format or source unsupported'
            }};
            const base = codeMap[v.error.code] || 'Stream playback error';
            return v.error.message ? (base + ' (' + v.error.message + ')') : base;
        }})()
        "#,
        id = id_json,
    );
    document::eval(&script)
        .await
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

async fn run_stream_setup(
    video_id: &str,
    stream_url: &str,
    opts: StreamPlaybackOpts,
    generation: u64,
    init_token: &str,
    mut state: StreamSetupState,
) -> AttachOutcome {
    if !*state.mounted.peek() || state.init_gen.current() != generation {
        return AttachOutcome::Failed;
    }

    if stream_requires_hls(stream_url)
        && let Err(e) = crate::utils::audio::hls::ensure_hls_manager().await
    {
        log::error!("[Live] {}", e);
        if state.init_gen.current() == generation && *state.mounted.peek() {
            detach_stream(video_id).await;
            state
                .error
                .set(Some(format!("Failed to load HLS support: {}", e)));
            state.loading.set(false);
            state.reconnecting.set(false);
        }
        return AttachOutcome::Failed;
    }

    if !*state.mounted.peek() || state.init_gen.current() != generation {
        return AttachOutcome::Failed;
    }

    let setup_script = build_stream_setup_script(
        video_id,
        stream_url,
        opts.autoplay,
        opts.is_live,
        opts.muted,
        opts.prefer_native,
        init_token,
    );
    match document::eval(&setup_script).await {
        Ok(val) => {
            if !*state.mounted.peek() || state.init_gen.current() != generation {
                detach_stream_if_current(video_id, init_token).await;
                return AttachOutcome::Failed;
            }
            let result = parse_stream_setup_result(val);
            let outcome = if let Some(err_msg) = result.strip_prefix("error:") {
                state.error.set(Some(err_msg.to_string()));
                state.playback_blocked.set(false);
                state.muted_autoplay.set(false);
                AttachOutcome::Failed
            } else if result == "cancelled" {
                state.playback_blocked.set(false);
                state.muted_autoplay.set(false);
                AttachOutcome::Failed
            } else if let Some(backend) = result.strip_prefix("blocked:") {
                state.error.set(None);
                state.playback_blocked.set(true);
                state.muted_autoplay.set(false);
                if backend == "hls.js" {
                    AttachOutcome::OkHlsJs
                } else {
                    AttachOutcome::OkOther
                }
            } else if let Some(backend) = result.strip_prefix("muted:") {
                state.error.set(None);
                state.playback_blocked.set(false);
                state.muted_autoplay.set(true);
                if backend == "hls.js" {
                    AttachOutcome::OkHlsJs
                } else {
                    AttachOutcome::OkOther
                }
            } else if let Some(backend) = result
                .strip_prefix("aborted:")
                .or_else(|| result.strip_prefix("success:"))
            {
                state.error.set(None);
                state.playback_blocked.set(false);
                state.muted_autoplay.set(false);
                if backend == "hls.js" {
                    AttachOutcome::OkHlsJs
                } else {
                    AttachOutcome::OkOther
                }
            } else {
                state.error.set(None);
                state.playback_blocked.set(false);
                state.muted_autoplay.set(false);
                AttachOutcome::OkOther
            };

            if outcome == AttachOutcome::OkHlsJs && stream_requires_hls(stream_url) {
                let levels = fetch_quality_levels(video_id).await;
                if state.init_gen.current() == generation && *state.mounted.peek() {
                    state.quality_levels.set(levels);
                    state.selected_quality.set(-1);
                }
            }
            state.loading.set(false);
            state.reconnecting.set(false);
            outcome
        }
        Err(e) => {
            if !*state.mounted.peek() || state.init_gen.current() != generation {
                detach_stream_if_current(video_id, init_token).await;
                return AttachOutcome::Failed;
            }
            state
                .error
                .set(Some(format!("Failed to setup stream: {:?}", e)));
            state.loading.set(false);
            state.reconnecting.set(false);
            AttachOutcome::Failed
        }
    }
}

async fn attach_candidate_list(
    video_id: &str,
    urls: &[String],
    opts: StreamPlaybackOpts,
    generation: u64,
    mut state: StreamSetupState,
) {
    for (idx, url) in urls.iter().enumerate() {
        if state.init_gen.current() != generation || !*state.mounted.peek() {
            return;
        }
        let init_token = format!("{}-{}-{}", video_id, generation, idx);
        let outcome = run_stream_setup(video_id, url, opts, generation, &init_token, state).await;
        if outcome != AttachOutcome::Failed {
            // Startup first-frame watchdog for hls.js MSE: if the server publishes skewed
            // audio/video playlists that stall MSE with an empty buffer, fall back cleanly
            // to native HLS once when supported by the browser.
            if outcome == AttachOutcome::OkHlsJs && !opts.prefer_native && stream_requires_hls(url)
            {
                let vid = video_id.to_string();
                let url_fb = url.clone();
                let tok = init_token.clone();
                spawn(async move {
                    crate::platform::timer::sleep_ms(STARTUP_WATCHDOG_MS).await;
                    if state.init_gen.current() != generation || !*state.mounted.peek() {
                        return;
                    }
                    if inspect_startup_stall_and_native_capable(&vid, &tok).await {
                        log::warn!(
                            "[Live] hls.js stalled with empty buffer after {}ms; trying native HLS fallback",
                            STARTUP_WATCHDOG_MS
                        );
                        let fb_token = format!("{}-native", tok);
                        let fb_opts = StreamPlaybackOpts {
                            prefer_native: true,
                            ..opts
                        };
                        let _ = run_stream_setup(
                            &vid,
                            &url_fb,
                            fb_opts,
                            generation,
                            &fb_token,
                            state,
                        )
                        .await;
                    }
                });
            }
            return;
        }
        if idx + 1 < urls.len() {
            log::info!(
                "[Live] Primary stream URL failed, trying fallback #{}",
                idx + 1
            );
            state.error.set(None);
            state.loading.set(true);
        }
    }
}

/// Props for the LiveStreamPlayer component
#[derive(Props, Clone, PartialEq)]
pub struct LiveStreamPlayerProps {
    /// Primary stream URL (HLS, MP4, WebM, etc.)
    pub stream_url: String,
    /// Optional fallback URLs tried automatically if primary attach fails
    #[props(default)]
    pub fallback_urls: Vec<String>,
    /// Optional poster image URL
    #[props(default = None)]
    pub poster: Option<String>,
    /// Auto-play the stream (default: true)
    #[props(default = true)]
    pub autoplay: bool,
    /// Whether this is a live broadcast (`true`) or a recorded VOD replay (`false`)
    #[props(default = true)]
    pub is_live: bool,
    /// Start muted (useful for previews and floating mini-player)
    #[props(default = false)]
    pub muted: bool,
    /// Compact mode omits top-bar overlay buttons (used in the floating mini-player)
    #[props(default = false)]
    pub compact: bool,
    /// Optional callback to pop the stream into the persistent floating mini-player
    #[props(default = None)]
    pub on_minimize: Option<EventHandler<()>>,
    /// Optional callback to toggle Theater Mode
    #[props(default = None)]
    pub on_toggle_theater: Option<EventHandler<()>>,
    /// Whether Theater Mode is currently active
    #[props(default = false)]
    pub theater_mode: bool,
}

#[component]
pub fn LiveStreamPlayer(props: LiveStreamPlayerProps) -> Element {
    let mut candidate_urls: Vec<String> = Vec::with_capacity(1 + props.fallback_urls.len());
    if validate_stream_url(&props.stream_url) {
        candidate_urls.push(props.stream_url.clone());
    }
    for fb in &props.fallback_urls {
        if validate_stream_url(fb) && !candidate_urls.contains(fb) {
            candidate_urls.push(fb.clone());
        }
    }

    let url_valid = !candidate_urls.is_empty();
    let instance_id = use_signal(|| {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(1);
        COUNTER.fetch_add(1, Ordering::Relaxed)
    });
    let video_id = format!("live-stream-player-{}", instance_id());
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| true);
    let mut reconnecting = use_signal(|| false);
    let mut auto_reconnect_attempts = use_signal(|| 0u32);
    let mut mounted = use_signal(|| false);
    let mut dom_mounted = use_signal(|| false);
    let mut playback_blocked = use_signal(|| false);
    let mut muted_autoplay = use_signal(|| false);
    let mut quality_levels = use_signal(Vec::<HlsQualityLevel>::new);
    let mut selected_quality = use_signal(|| -1i32);
    let mut show_quality_menu = use_signal(|| false);
    let mut live_lag_secs = use_signal(|| 0u64);
    let init_gen = use_stale_guard();
    let poll_guard = use_stale_guard();

    let is_live = props.is_live;
    let autoplay = props.autoplay;
    let muted = props.muted;
    let compact = props.compact;

    // Attach / re-attach whenever primary stream URL, DOM mount state, or live mode changes.
    {
        let video_id_str = video_id.clone();
        let candidates_for_effect = candidate_urls.clone();
        let dom_ready = *dom_mounted.read();
        use_effect(use_reactive(
            (&candidates_for_effect, &autoplay, &is_live, &dom_ready),
            move |(urls, autoplay_prop, is_live_prop, ready)| {
                if !ready {
                    return;
                }
                let video_id = video_id_str.clone();
                let generation = init_gen.bump();
                error.set(None);
                reconnecting.set(false);
                auto_reconnect_attempts.set(0);
                playback_blocked.set(false);
                muted_autoplay.set(false);
                quality_levels.set(Vec::new());
                selected_quality.set(-1);
                live_lag_secs.set(0);

                if urls.is_empty() {
                    mounted.set(false);
                    loading.set(false);
                    error.set(Some("Invalid stream URL".to_string()));
                    spawn(async move {
                        if init_gen.current() == generation {
                            detach_stream(&video_id).await;
                        }
                    });
                    return;
                }

                loading.set(true);
                mounted.set(true);
                spawn(async move {
                    let state = StreamSetupState {
                        init_gen,
                        mounted,
                        error,
                        loading,
                        reconnecting,
                        playback_blocked,
                        muted_autoplay,
                        quality_levels,
                        selected_quality,
                    };
                    let opts = StreamPlaybackOpts {
                        autoplay: autoplay_prop,
                        is_live: is_live_prop,
                        muted,
                        prefer_native: false,
                    };
                    attach_candidate_list(&video_id, &urls, opts, generation, state).await;
                });
            },
        ));
    }

    // Keep candidate URLs in a reactive signal so mid-stream recovery never reconnects
    // to stale render-#1 URLs when the stream switches or updates.
    let mut latest_candidate_urls = use_signal(|| candidate_urls.clone());
    if *latest_candidate_urls.peek() != candidate_urls {
        latest_candidate_urls.set(candidate_urls.clone());
    }

    // Helper closure to trigger bounded auto-reconnect for live streams before surfacing a fatal error.
    let trigger_mid_stream_recovery = {
        let video_id = video_id.clone();
        move |err_detail: String| {
            let urls = latest_candidate_urls.peek().clone();
            if !*mounted.peek() || error.peek().is_some() || *reconnecting.peek() || urls.is_empty()
            {
                return;
            }
            let attempt = *auto_reconnect_attempts.peek();
            if is_live && attempt < MAX_LIVE_AUTO_RECONNECTS {
                let next_attempt = attempt + 1;
                auto_reconnect_attempts.set(next_attempt);
                reconnecting.set(true);
                let generation = init_gen.bump();
                let backoff_ms: u32 = match next_attempt {
                    1 => 2000,
                    2 => 5000,
                    _ => 10_000,
                };
                log::warn!(
                    "[Live] Stream interrupted ({}); auto-reconnecting ({}/{}) in {}ms",
                    err_detail,
                    next_attempt,
                    MAX_LIVE_AUTO_RECONNECTS,
                    backoff_ms
                );
                let vid = video_id.clone();
                let urls_retry = urls;
                spawn(async move {
                    crate::platform::timer::sleep_ms(backoff_ms).await;
                    if init_gen.current() != generation || !*mounted.peek() {
                        return;
                    }
                    let state = StreamSetupState {
                        init_gen,
                        mounted,
                        error,
                        loading,
                        reconnecting,
                        playback_blocked,
                        muted_autoplay,
                        quality_levels,
                        selected_quality,
                    };
                    let opts = StreamPlaybackOpts {
                        autoplay,
                        is_live,
                        muted,
                        prefer_native: false,
                    };
                    attach_candidate_list(&vid, &urls_retry, opts, generation, state).await;
                });
            } else {
                reconnecting.set(false);
                error.set(Some(format!("Stream interrupted: {err_detail}")));
            }
        }
    };

    // Monitor mid-stream fatal errors & live-edge lag while video is active (StaleGuard-protected).
    {
        let video_id_poll = video_id.clone();
        let is_live_poll = is_live;
        let dom_ready = *dom_mounted.read();
        let recover = trigger_mid_stream_recovery.clone();
        use_effect(use_reactive(
            (&dom_ready, &is_live_poll, &candidate_urls),
            move |(ready, live_flag, urls)| {
                let poll_stamp = poll_guard.bump();
                if !ready || urls.is_empty() {
                    return;
                }
                let vid = video_id_poll.clone();
                let mut recover_task = recover.clone();
                spawn(async move {
                    let id_json = serde_json::to_string(&vid).unwrap_or_default();
                    let poll_script = format!(
                        r#"
                        (() => {{
                            const err = (window.__nostrLiveErrors && window.__nostrLiveErrors[{id}]) || null;
                            if (err && window.__nostrLiveErrors) {{
                                delete window.__nostrLiveErrors[{id}];
                            }}
                            const lag = (window.hlsManager && window.hlsManager.getLiveLagSeconds)
                                ? window.hlsManager.getLiveLagSeconds({id})
                                : 0;
                            return {{ err, lag }};
                        }})()
                        "#,
                        id = id_json
                    );
                    loop {
                        crate::platform::timer::sleep_ms(3000).await;
                        if poll_guard.is_stale(poll_stamp) || !*mounted.peek() {
                            break;
                        }
                        if let Ok(val) = document::eval(&poll_script).await {
                            if poll_guard.is_stale(poll_stamp) || !*mounted.peek() {
                                break;
                            }
                            if let Some(err_str) = val.get("err").and_then(|v| v.as_str()) {
                                recover_task(err_str.to_string());
                            }
                            if live_flag
                                && let Some(lag) = val.get("lag").and_then(|v| v.as_u64())
                                && *live_lag_secs.peek() != lag
                            {
                                live_lag_secs.set(lag);
                            }
                        }
                    }
                });
            },
        ));
    }

    // Cleanup HLS / video element on unmount across all platforms.
    {
        let video_id_for_cleanup = video_id.clone();
        use_drop(move || {
            mounted.set(false);
            crate::platform::spawn::spawn_forever_catch_unwind("live_player_cleanup", async move {
                detach_stream(&video_id_for_cleanup).await;
            });
        });
    }

    let handle_retry = {
        let video_id = video_id.clone();
        let urls = candidate_urls.clone();
        move |_| {
            if *loading.peek() || urls.is_empty() {
                return;
            }
            let generation = init_gen.bump();
            error.set(None);
            reconnecting.set(false);
            auto_reconnect_attempts.set(0);
            playback_blocked.set(false);
            muted_autoplay.set(false);
            loading.set(true);
            let video_id = video_id.clone();
            let urls = urls.clone();
            spawn(async move {
                let state = StreamSetupState {
                    init_gen,
                    mounted,
                    error,
                    loading,
                    reconnecting,
                    playback_blocked,
                    muted_autoplay,
                    quality_levels,
                    selected_quality,
                };
                let opts = StreamPlaybackOpts {
                    autoplay,
                    is_live,
                    muted,
                    prefer_native: false,
                };
                attach_candidate_list(&video_id, &urls, opts, generation, state).await;
            });
        }
    };

    let video_id_for_unmute = video_id.clone();
    let handle_unmute = move |_| {
        muted_autoplay.set(false);
        let id_json = serde_json::to_string(&video_id_for_unmute).unwrap_or_default();
        spawn(async move {
            let _ = document::eval(&format!(
                "(() => {{ const v = document.getElementById({id_json}); if (v) {{ v.muted = false; v.play().catch(()=>{{}}); }} }})()"
            ))
            .await;
        });
    };

    let video_id_for_manual_play = video_id.clone();
    let handle_manual_play = move |_| {
        playback_blocked.set(false);
        let id_json = serde_json::to_string(&video_id_for_manual_play).unwrap_or_default();
        spawn(async move {
            let _ = document::eval(&format!(
                "(() => {{ const v = document.getElementById({id_json}); if (v) v.play().catch(()=>{{}}); }})()"
            ))
            .await;
        });
    };

    let video_id_for_err = video_id.clone();
    let recover_on_video_error = trigger_mid_stream_recovery;

    let video_id_for_jump = video_id.clone();
    let handle_jump_live = move |_| {
        let id_json = serde_json::to_string(&video_id_for_jump).unwrap_or_default();
        spawn(async move {
            let _ = document::eval(&format!(
                "window.hlsManager && window.hlsManager.jumpToLive({id_json});"
            ))
            .await;
            live_lag_secs.set(0);
        });
    };

    let video_id_for_pip = video_id.clone();
    let handle_native_pip = move |_| {
        let id_json = serde_json::to_string(&video_id_for_pip).unwrap_or_default();
        spawn(async move {
            let _ = document::eval(&format!(
                "window.hlsManager && window.hlsManager.togglePiP({id_json});"
            ))
            .await;
        });
    };

    let video_id_for_keys = video_id.clone();
    let on_toggle_theater_key = props.on_toggle_theater;

    if !url_valid {
        return rsx! {
            div { class: "relative w-full aspect-video bg-black rounded-lg overflow-hidden flex items-center justify-center",
                div { class: "text-center p-6",
                    p { class: "text-white text-lg", "Invalid stream URL" }
                }
            }
        };
    }

    let levels = quality_levels.read().clone();
    let cur_quality = *selected_quality.read();
    let lag = *live_lag_secs.read();

    rsx! {
        div {
            class: "relative w-full aspect-video bg-black rounded-lg overflow-hidden group/player focus:outline-hidden",
            tabindex: "0",
            onkeydown: move |evt: KeyboardEvent| {
                let id_json = serde_json::to_string(&video_id_for_keys).unwrap_or_default();
                match evt.key() {
                    Key::Character(ref ch) if ch.eq_ignore_ascii_case("m") => {
                        evt.prevent_default();
                        spawn(async move {
                            let _ = document::eval(&format!(
                                "(() => {{ const v = document.getElementById({id_json}); if (v) v.muted = !v.muted; }})()"
                            ))
                            .await;
                        });
                    }
                    Key::Character(ref ch) if ch.eq_ignore_ascii_case("f") => {
                        evt.prevent_default();
                        spawn(async move {
                            let _ = document::eval(&format!(
                                "(() => {{ const v = document.getElementById({id_json}); if (!v) return; if (document.fullscreenElement) document.exitFullscreen().catch(()=>{{}}); else if (v.requestFullscreen) v.requestFullscreen().catch(()=>{{}}); }})()"
                            ))
                            .await;
                        });
                    }
                    Key::Character(ref ch) if ch.eq_ignore_ascii_case("t") => {
                        if let Some(ref handler) = on_toggle_theater_key {
                            evt.prevent_default();
                            handler.call(());
                        }
                    }
                    Key::Character(ref ch) if ch.eq_ignore_ascii_case("j") && is_live => {
                        evt.prevent_default();
                        spawn(async move {
                            let _ = document::eval(&format!(
                                "window.hlsManager && window.hlsManager.jumpToLive({id_json});"
                            ))
                            .await;
                            live_lag_secs.set(0);
                        });
                    }
                    _ => {}
                }
            },
            video {
                id: "{video_id}",
                class: "w-full h-full",
                poster: props.poster.as_deref().unwrap_or(""),
                playsinline: true,
                controls: true,
                muted: muted,
                onmounted: move |_| dom_mounted.set(true),
                onplay: move |_| playback_blocked.set(false),
                onplaying: move |_| {
                    playback_blocked.set(false);
                    reconnecting.set(false);
                    auto_reconnect_attempts.set(0);
                },
                onerror: move |_| {
                    if !*mounted.peek() || *loading.peek() || error.peek().is_some() {
                        return;
                    }
                    let vid = video_id_for_err.clone();
                    let stamp = init_gen.current();
                    let mut recover = recover_on_video_error.clone();
                    spawn(async move {
                        if let Some(detail) = read_video_element_error(&vid).await
                            && init_gen.current() == stamp
                            && *mounted.peek()
                        {
                            recover(detail);
                        }
                    });
                },
            }

            // Top-right player controls overlay (Live Edge, Quality Picker, PiP, Mini-Player, Theater)
            if !compact && error.read().is_none() && !*loading.read() {
                div { class: "absolute top-2.5 right-2.5 z-10 flex items-center gap-1.5 opacity-90 sm:opacity-0 sm:group-hover/player:opacity-100 focus-within:opacity-100 transition-opacity",
                    if is_live {
                        if lag > 12 {
                            button {
                                r#type: "button",
                                class: "px-2 py-1 rounded bg-amber-500/90 hover:bg-amber-500 text-black text-[11px] font-bold transition shadow cursor-pointer",
                                title: "Jump to live edge (J)",
                                onclick: handle_jump_live,
                                "-{lag}s · Jump to Live"
                            }
                        } else {
                            span { class: "px-2 py-1 rounded bg-red-600/90 text-white text-[11px] font-bold flex items-center gap-1 shadow",
                                span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                                "LIVE"
                            }
                        }
                    }

                    // HLS Quality Picker
                    if levels.len() > 1 {
                        div { class: "relative",
                            button {
                                r#type: "button",
                                class: "px-2 py-1 rounded bg-black/75 hover:bg-black/90 text-white text-[11px] font-semibold backdrop-blur-xs transition cursor-pointer",
                                title: "Video Quality",
                                onclick: move |_| show_quality_menu.toggle(),
                                if cur_quality < 0 {
                                    "Auto"
                                } else {
                                    {
                                        levels
                                            .iter()
                                            .find(|l| l.index == cur_quality)
                                            .map(|l| l.name.as_str())
                                            .unwrap_or("Auto")
                                    }
                                }
                            }
                            if *show_quality_menu.read() {
                                div { class: "absolute right-0 mt-1 w-28 rounded-lg bg-zinc-900/95 border border-white/15 py-1 shadow-xl z-20",
                                    {
                                        let vid_auto = video_id.clone();
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: if cur_quality == -1 {
                                                    "w-full text-left px-3 py-1.5 text-xs font-bold text-primary bg-white/10"
                                                } else {
                                                    "w-full text-left px-3 py-1.5 text-xs text-white hover:bg-white/10"
                                                },
                                                onclick: move |_| {
                                                    selected_quality.set(-1);
                                                    show_quality_menu.set(false);
                                                    let id_json = serde_json::to_string(&vid_auto).unwrap_or_default();
                                                    spawn(async move {
                                                        let _ = document::eval(&format!(
                                                            "window.hlsManager && window.hlsManager.setQualityLevel({id_json}, -1);"
                                                        ))
                                                        .await;
                                                    });
                                                },
                                                "Auto"
                                            }
                                        }
                                    }
                                    for lvl in levels.iter().rev() {
                                        {
                                            let lvl_idx = lvl.index;
                                            let vid_lvl = video_id.clone();
                                            rsx! {
                                                button {
                                                    key: "q-{lvl_idx}",
                                                    r#type: "button",
                                                    class: if cur_quality == lvl_idx {
                                                        "w-full text-left px-3 py-1.5 text-xs font-bold text-primary bg-white/10"
                                                    } else {
                                                        "w-full text-left px-3 py-1.5 text-xs text-white hover:bg-white/10"
                                                    },
                                                    onclick: move |_| {
                                                        selected_quality.set(lvl_idx);
                                                        show_quality_menu.set(false);
                                                        let id_json = serde_json::to_string(&vid_lvl).unwrap_or_default();
                                                        spawn(async move {
                                                            let _ = document::eval(&format!(
                                                                "window.hlsManager && window.hlsManager.setQualityLevel({id_json}, {lvl_idx});"
                                                            ))
                                                            .await;
                                                        });
                                                    },
                                                    "{lvl.name}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Native browser PiP button
                    button {
                        r#type: "button",
                        class: "px-2 py-1 rounded bg-black/75 hover:bg-black/90 text-white text-[11px] font-semibold backdrop-blur-xs transition cursor-pointer",
                        title: "Picture-in-Picture",
                        onclick: handle_native_pip,
                        "PiP"
                    }

                    // In-app persistent floating mini-player button
                    if let Some(ref on_min) = props.on_minimize {
                        {
                            let on_min = *on_min;
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-2 py-1 rounded bg-black/75 hover:bg-black/90 text-white text-[11px] font-semibold backdrop-blur-xs transition cursor-pointer",
                                    title: "Keep watching in Mini-Player",
                                    onclick: move |_| on_min.call(()),
                                    "Mini"
                                }
                            }
                        }
                    }

                    // Theater Mode button
                    if let Some(ref on_theater) = props.on_toggle_theater {
                        {
                            let on_theater = *on_theater;
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "hidden lg:inline-flex px-2 py-1 rounded bg-black/75 hover:bg-black/90 text-white text-[11px] font-semibold backdrop-blur-xs transition cursor-pointer",
                                    title: "Toggle Theater Mode (T)",
                                    onclick: move |_| on_theater.call(()),
                                    if props.theater_mode { "Standard" } else { "Theater" }
                                }
                            }
                        }
                    }
                }
            }

            if *loading.read() && error.read().is_none() {
                div { class: "absolute inset-0 flex items-center justify-center bg-black/70 backdrop-blur-sm pointer-events-none z-10",
                    div { class: "flex flex-col items-center gap-3",
                        div { class: "w-10 h-10 border-4 border-primary border-t-transparent rounded-full animate-spin" }
                        p { class: "text-white text-sm font-medium", "Loading stream..." }
                    }
                }
            }

            if let Some(error_msg) = error.read().as_ref() {
                div { class: "absolute inset-0 flex items-center justify-center bg-black/85 backdrop-blur-sm z-10",
                    div { class: "flex flex-col items-center gap-3 p-6 max-w-md text-center",
                        crate::components::icons::WarningTriangleAltIcon { class: "w-12 h-12 text-red-500".to_string() }
                        h3 { class: "text-lg font-bold text-white", "Stream Unavailable" }
                        p { class: "text-gray-300 text-xs", "{error_msg}" }
                        button {
                            r#type: "button",
                            class: "px-5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold rounded-lg transition-colors cursor-pointer",
                            onclick: handle_retry,
                            "Reconnect"
                        }
                    }
                }
            }

            if *reconnecting.read() && error.read().is_none() && !*loading.read() {
                div { class: "absolute top-2.5 left-2.5 z-10 inline-flex items-center gap-2 rounded-full bg-black/80 px-3 py-1.5 text-xs font-medium text-white backdrop-blur-xs pointer-events-none",
                    span { class: "w-3 h-3 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                    "Reconnecting…"
                }
            }

            if *muted_autoplay.read() && error.read().is_none() && !*loading.read() {
                button {
                    r#type: "button",
                    class: "absolute bottom-14 left-3 z-10 inline-flex items-center gap-1.5 rounded-full bg-black/80 hover:bg-black/95 px-3 py-1.5 text-xs font-semibold text-white backdrop-blur-xs transition cursor-pointer shadow",
                    onclick: handle_unmute,
                    "Muted · Click to unmute"
                }
            }

            if *playback_blocked.read() && error.read().is_none() {
                button {
                    r#type: "button",
                    class: "absolute bottom-14 left-1/2 -translate-x-1/2 z-10 rounded-full bg-black/85 hover:bg-black px-4 py-2 text-center text-xs font-semibold text-white cursor-pointer shadow transition",
                    onclick: handle_manual_play,
                    "Autoplay was blocked — Click to Play"
                }
            }
        }
    }
}

/// Validates a stream URL
fn validate_stream_url(url_str: &str) -> bool {
    if url_str.is_empty() {
        return false;
    }
    match url::Url::parse(url_str) {
        Ok(url) => {
            let scheme = url.scheme();
            if scheme != "http" && scheme != "https" {
                return false;
            }
            if !url.username().is_empty() || url.password().is_some() {
                return false;
            }
            true
        }
        Err(_) => false,
    }
}
