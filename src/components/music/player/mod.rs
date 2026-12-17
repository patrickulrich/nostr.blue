pub mod expanded_seek_bar;
pub mod player_bar;
pub mod player_expanded;
pub mod player_floating;

use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MUSIC_PLAYER, PlayerViewMode};
#[cfg(not(feature = "mobile_platform"))]
use crate::utils::radio::NowPlaying;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;
#[cfg(feature = "web")]
use web_sys;
use crate::hooks::use_stale_guard::use_stale_guard;

pub use expanded_seek_bar::ExpandedSeekBar;
pub use player_bar::PlayerBar;
pub use player_expanded::PlayerExpanded;
pub use player_floating::PlayerFloating;

pub fn format_time(seconds: f64) -> String {
    if seconds.is_nan() {
        return "0:00".to_string();
    }
    let mins = (seconds / 60.0).floor() as u32;
    let secs = (seconds % 60.0).floor() as u32;
    format!("{}:{:02}", mins, secs)
}

#[cfg(not(feature = "mobile_platform"))]
pub(crate) fn parse_audio_bind_result(val: serde_json::Value) -> String {
    match val {
        serde_json::Value::String(result) => result,
        serde_json::Value::Null => {
            log::warn!("[Audio] Native audio bind returned null");
            "error:Native audio binding returned no result".to_string()
        }
        other => {
            log::warn!("[Audio] Native audio bind returned unexpected result: {other}");
            "error:Native audio binding returned unexpected result".to_string()
        }
    }
}

#[cfg(not(feature = "mobile_platform"))]
pub(crate) async fn ensure_audio_hls_manager() -> Result<(), String> {
    crate::utils::audio::hls::ensure_hls_manager().await
}

/// Whether the MPRIS/media-session position poller should publish on this
/// tick. The publish used to run unconditionally every 100 ms — including
/// while paused with nothing loaded — for an unchanged position. Publish
/// while playing, once more after a stop (so the shell's last-seen position
/// is the final one), and whenever the position or duration moved (a seek
/// or a track change while paused). NaN compares equal to itself so an
/// uninitialised player stays quiet.
///
/// Compiled everywhere (and tested on every target); only the Linux
/// desktop poller calls it.
#[cfg_attr(not(all(target_os = "linux", feature = "desktop")), allow(dead_code))]
fn should_publish_position(
    is_playing: bool,
    was_playing: bool,
    pos: f64,
    dur: f64,
    published: (f64, f64),
) -> bool {
    fn same(a: f64, b: f64) -> bool {
        a == b || (a.is_nan() && b.is_nan())
    }
    is_playing || was_playing || !(same(pos, published.0) && same(dur, published.1))
}

#[component]
pub fn PersistentMusicPlayer() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_track = store.current_track().cloned();
    let is_visible = store.is_visible().cloned();
    let view_mode = store.view_mode().cloned();
    #[allow(unused_mut)]
    let mut is_seeking = use_signal(|| false);
    #[allow(unused_mut, unused_variables)]
    let seek_gen = use_stale_guard();
    let _show_share_modal = use_signal(|| false);
    #[cfg(not(feature = "mobile_platform"))]
    #[allow(unused_mut)]
    let mut native_source_bound = use_signal(|| false);
    #[cfg(not(feature = "mobile_platform"))]
    #[allow(unused_mut)]
    let native_bind_token = use_stale_guard();
    #[cfg(not(feature = "mobile_platform"))]
    let mut last_synced_time = use_signal(|| 0.0f64);
    let audio_id: &'static str = "global-music-player-audio";

    {
        use_future(move || async move {
            let mut last_flushed_gen = 0u64;
            loop {
                let generation = music_player::queue_save_gen();
                if generation != last_flushed_gen {
                    crate::platform::timer::sleep_ms(1200).await;
                    let latest = music_player::queue_save_gen();
                    if latest == generation {
                        music_player::persist_queue_snapshot();
                        last_flushed_gen = generation;
                    }
                } else {
                    crate::platform::timer::sleep_ms(250).await;
                }
            }
        });
    }

    {
        let track_for_session = store.current_track().cloned();
        let is_playing_for_session = store.is_playing().cloned();
        use_effect(use_reactive(
            (&track_for_session, &is_playing_for_session),
            move |(track, _is_playing)| {
                if track.is_some() {
                    spawn(async move {
                        crate::platform::media_session::setup_action_handlers(audio_id).await;
                    });
                }
            },
        ));
    }

    #[cfg(all(target_os = "linux", feature = "desktop"))]
    {
        use_future(move || async move {
            // `true` while the previous tick published while playing, so a
            // play → pause transition still sends the final position once.
            let mut was_playing = false;
            // Last (position, duration) published, for seek-while-paused.
            let mut published = (f64::NAN, f64::NAN);
            loop {
                if let Some(event) = crate::platform::mpris::poll_event() {
                    use music_player::TransportCommand;
                    let command = match event {
                        crate::platform::mpris::MediaEvent::Play => Some(TransportCommand::Play),
                        crate::platform::mpris::MediaEvent::Pause => Some(TransportCommand::Pause),
                        crate::platform::mpris::MediaEvent::Toggle => Some(TransportCommand::Toggle),
                        crate::platform::mpris::MediaEvent::Next => {
                            music_player::next_track();
                            None
                        }
                        crate::platform::mpris::MediaEvent::Prev => {
                            music_player::previous_track();
                            None
                        }
                    };
                    // `Play`/`Pause` are idempotent — no longer a blind toggle.
                    if let Some(command) = command {
                        music_player::apply_transport_command(command);
                    }
                }
                // Transport commands must be answered while paused too, so
                // only the position publish is gated on `is_playing`
                // (untracked peeks: a background loop subscribes to nothing).
                let pos = *store.current_time().peek();
                let dur = *store.duration().peek();
                let is_playing = *store.is_playing().peek();
                if should_publish_position(is_playing, was_playing, pos, dur, published) {
                    crate::platform::mpris::update_position(pos);
                    crate::platform::media_session::set_position_state(dur, pos, 1.0).await;
                    published = (pos, dur);
                }
                was_playing = is_playing;
                crate::platform::timer::sleep_ms(100).await;
            }
        });
    }

    #[cfg(all(not(feature = "mobile_platform"), not(feature = "web")))]
    {
        use_effect(move || {
            spawn(async move {
                if let Err(e) = ensure_audio_hls_manager().await {
                    log::error!("[Audio] {}", e);
                }
            });
        });
    }

    #[cfg(not(feature = "mobile_platform"))]
    {
        let current_track_for_bind = store.current_track().cloned();
        let is_playing_for_bind = store.is_playing().cloned();
        let is_visible_for_bind = store.is_visible().cloned();
        let replay_seq_for_bind = store.replay_seq().cloned();
        let mut last_replay_seq = use_signal(|| replay_seq_for_bind);
        use_effect(use_reactive(
            (
                &current_track_for_bind,
                &is_playing_for_bind,
                &is_visible_for_bind,
                &replay_seq_for_bind,
            ),
            move |(current_track, is_playing, is_visible, replay_seq)| {
            let force_replay = replay_seq != *last_replay_seq.peek();
            if force_replay {
                last_replay_seq.set(replay_seq);
            }
            native_source_bound.set(false);
            let bind_token = native_bind_token.bump();

            let Some(track) = (if is_visible { current_track.as_ref() } else { None }) else {
                spawn(async move {
                    let audio_id_json = serde_json::to_string(&"global-music-player-audio")
                        .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                    let script = format!(
                        r#"
                        (function() {{
                            let audio = document.getElementById({audio_id});
                            if (window.hlsManager) {{
                                window.hlsManager.detach({audio_id});
                            }}
                            if (!audio) return;
                            audio.pause();
                            audio.src = "";
                            audio.currentTime = 0;
                            delete audio.dataset.currentUrl;
                            delete audio.dataset.pendingUrl;
                            delete audio.dataset.bindToken;
                        }})();
                        "#,
                        audio_id = audio_id_json,
                    );
                    let _ = document::eval(&script).await;
                });
                return;
            };

            let media_url = track.media_url.clone();
            let is_hls = music_player::current_stream_is_hls()
                || crate::utils::radio::StreamFormat::from_url(&media_url).is_hls();
            let force_replay_literal = if force_replay { "true" } else { "false" };
            spawn(async move {
                if is_hls
                    && let Err(e) = ensure_audio_hls_manager().await {
                        if native_bind_token.current() == bind_token {
                            native_source_bound.set(false);
                            if !music_player::try_next_stream() {
                                music_player::set_playback_error(Some(format!(
                                    "Failed to load HLS support: {}",
                                    e
                                )));
                            }
                        }
                        return;
                    }
                let audio_id_json = serde_json::to_string(&audio_id)
                    .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                let media_url_json =
                    serde_json::to_string(&media_url).unwrap_or_else(|_| "\"\"".to_string());
                let is_playing_literal = if is_playing { "true" } else { "false" };
                let script = if is_hls {
                    format!(
                        r#"
                            return (async function() {{
                                try {{
                                    let audio = document.getElementById({audio_id});
                                    if (!audio) return "missing";
                                    audio.dataset.isPlaying = {is_playing};
                                    if (audio.dataset.currentUrl === {media_url}) {{
                                        audio.dataset.bindToken = "{bind_token}";
                                        if ({force_replay}) {{
                                            try {{ audio.currentTime = 0; }} catch (_) {{}}
                                            audio.play().catch(e => console.log('Play failed:', e));
                                        }} else if ({is_playing} && audio.paused) {{
                                            audio.play().catch(e => console.log('Play failed:', e));
                                        }} else if (!{is_playing} && !audio.paused) {{
                                            audio.pause();
                                        }}
                                        return "bound:" + audio.dataset.currentUrl;
                                    }}
                                    if (!window.hlsManager) {{
                                        return "error:HLS manager unavailable";
                                    }}
                                    const result = await window.hlsManager.attachToMedia({audio_id}, {media_url});
                                    console.log('[Radio] Stream attached:', result);
                                    if (result && result.type === 'error') {{
                                        console.error('[Radio] Stream attach returned error:', result.error || 'unknown');
                                        return "error:" + (result.error || 'Failed to attach stream');
                                    }}
                                    if (result && result.type === 'cancelled') {{
                                        return "cancelled";
                                    }}
                                    audio.dataset.currentUrl = {media_url};
                                    audio.dataset.bindToken = "{bind_token}";
                                    if ({is_playing}) {{
                                        audio.play().catch(e => console.log('Play failed:', e));
                                    }}
                                    return "bound:" + audio.dataset.currentUrl;
                                }} catch (e) {{
                                    console.error('[Radio] Stream attach failed:', e);
                                    return "error:" + (e.message || "Failed to attach stream");
                                }}
                            }})();
                            "#,
                        audio_id = audio_id_json,
                        media_url = media_url_json,
                        is_playing = is_playing_literal,
                        bind_token = bind_token,
                        force_replay = force_replay_literal,
                    )
                } else {
                    format!(
                        r#"
                            return (function() {{
                                let audio = document.getElementById({audio_id});
                                if (!audio) return "missing";
                                audio.dataset.isPlaying = {is_playing};
                                if (window.hlsManager) {{
                                    window.hlsManager.detach({audio_id});
                                }}
                                const urlChanged = audio.dataset.currentUrl !== {media_url};
                                if (audio._nostrBlueOnCanPlay) {{
                                    audio.removeEventListener('canplay', audio._nostrBlueOnCanPlay);
                                    audio._nostrBlueOnCanPlay = null;
                                }}
                                if (urlChanged) {{
                                    audio.dataset.currentUrl = {media_url};
                                    audio.dataset.bindToken = "{bind_token}";
                                    audio.src = {media_url};
                                    if ({is_playing}) {{
                                        const onCanPlay = function() {{
                                            if (audio.dataset.currentUrl !== {media_url}) return;
                                            if (audio.dataset.currentUrl !== audio.dataset.pendingUrl) return;
                                            if (audio.dataset.isPlaying !== 'true') return;
                                            audio.removeEventListener('canplay', onCanPlay);
                                            audio._nostrBlueOnCanPlay = null;
                                            audio.play().catch(e => console.log('Play failed:', e.name, e.message));
                                        }};
                                        audio._nostrBlueOnCanPlay = onCanPlay;
                                        audio.dataset.pendingUrl = {media_url};
                                        audio.addEventListener('canplay', onCanPlay);
                                        audio.load();
                                    }}
                                }} else {{
                                    audio.dataset.bindToken = "{bind_token}";
                                    if ({force_replay}) {{
                                        try {{ audio.currentTime = 0; }} catch (_) {{}}
                                        audio.play().catch(e => console.log('Play failed:', e.name, e.message));
                                    }} else if ({is_playing} && audio.paused) {{
                                        audio.play().catch(e => console.log('Play failed:', e.name, e.message));
                                    }} else if (!{is_playing} && !audio.paused) {{
                                        audio.pause();
                                    }}
                                }}
                                return "bound:" + audio.dataset.currentUrl;
                            }})();
                            "#,
                        audio_id = audio_id_json,
                        media_url = media_url_json,
                        is_playing = is_playing_literal,
                        bind_token = bind_token,
                        force_replay = force_replay_literal,
                    )
                };
                match document::eval(&script).await {
                    Ok(val) => {
                        let result = parse_audio_bind_result(val);
                        if native_bind_token.current() == bind_token {
                            if result == format!("bound:{}", media_url) {
                                native_source_bound.set(true);
                                music_player::set_playback_error(None);
                            } else {
                                native_source_bound.set(false);
                                if result == "cancelled" {
                                    log::warn!("[Audio] Stream attach cancelled for {}", media_url);
                                } else if !music_player::try_next_stream() {
                                    let error_msg = result
                                        .strip_prefix("error:")
                                        .unwrap_or("Failed to attach stream")
                                        .to_string();
                                    log::error!("[Audio] {}", error_msg);
                                    music_player::set_playback_error(Some(error_msg));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if native_bind_token.current() == bind_token {
                            native_source_bound.set(false);
                            if !music_player::try_next_stream() {
                                let error_msg =
                                    format!("Failed to apply audio source script: {:?}", e);
                                log::warn!("{}", error_msg);
                                music_player::set_playback_error(Some(error_msg));
                            }
                        }
                    }
                }
            });
            },
    ));
    }

    #[cfg(not(feature = "mobile_platform"))]
    {
        let audio_id_for_volume = audio_id.to_string();
        let volume_memo = use_memo(move || {
            let store = MUSIC_PLAYER.resolve();
            let is_muted = store.is_muted().cloned();
            if is_muted {
                0.0
            } else {
                store.volume().cloned()
            }
        });
        use_effect(move || {
            let volume_value = *volume_memo.read();
            let audio_id_clone = audio_id_for_volume.clone();
            spawn(async move {
                let audio_id_json = serde_json::to_string(&audio_id_clone)
                    .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                let script = format!(
                    r#"
                    (function() {{
                        let audio = document.getElementById({audio_id});
                        if (audio) audio.volume = {volume};
                    }})();
                    "#,
                    audio_id = audio_id_json,
                    volume = volume_value,
                );
                let _ = document::eval(&script).await;
            });
        });
    }

    #[cfg(all(not(feature = "web"), not(feature = "mobile_platform")))]
    use_effect(move || {
        let store = MUSIC_PLAYER.resolve();
        let current_time = store.current_time().cloned();
        let last_time = last_synced_time();
        if (current_time - last_time).abs() > 0.5 {
            last_synced_time.set(current_time);
            let generation = seek_gen.bump();
            is_seeking.set(true);
            spawn(async move {
                {
                    let audio_id_json = serde_json::to_string(&audio_id)
                        .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                    let script = format!(
                        r#"
                        (function() {{
                            let audio = document.getElementById({audio_id});
                            if (!audio) return;
                            if (Math.abs(audio.currentTime - {current_time}) > 0.5) {{
                                audio.currentTime = {current_time};
                            }}
                        }})();
                        "#,
                        audio_id = audio_id_json,
                        current_time = current_time,
                    );
                    let _ = document::eval(&script).await;
                }
                crate::platform::timer::sleep_ms(500).await;
                if seek_gen.current() == generation {
                    is_seeking.set(false);
                }
            });
        }
    });

    #[cfg(all(not(feature = "web"), not(feature = "mobile_platform")))]
    {
        let _time_poller = use_coroutine(move |_rx: UnboundedReceiver<()>| async move {
            loop {
                crate::platform::timer::sleep_ms(250).await;
                if !MUSIC_PLAYER.resolve().is_playing().cloned() || *is_seeking.read() {
                    continue;
                }
                let result = document::eval(
                    r#"
                    let a = document.getElementById("global-music-player-audio");
                    if (!a) return [0, 0];
                    return [a.currentTime || 0, a.duration || 0];
                    "#,
                )
                .await;
                match result {
                    Ok(val) => {
                        let (time, dur) = if let Some(arr) = val.as_array() {
                            let t = arr.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let d = arr.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0);
                            (t, d)
                        } else if let Some(s) = val.as_str() {
                            serde_json::from_str::<[f64; 2]>(s)
                                .map(|[t, d]| (t, d))
                                .unwrap_or((0.0, 0.0))
                        } else {
                            log::warn!("Unexpected time poll result: {:?}", val);
                            continue;
                        };
                        if !time.is_nan() && time >= 0.0 {
                            last_synced_time.set(time);
                            music_player::set_current_time(time);
                        }
                        if !dur.is_nan() && dur > 0.0 {
                            music_player::set_duration(dur);
                        }
                    }
                    Err(e) => {
                        log::warn!("Time poll eval error: {:?}", e);
                    }
                }
            }
        });
    }

    #[cfg(not(feature = "mobile_platform"))]
    let playback_speed = use_memo(move || MUSIC_PLAYER.resolve().playback_speed().cloned());
    #[cfg(not(feature = "mobile_platform"))]
    use_effect(move || {
        let speed = playback_speed();
        {
            spawn(async move {
                let audio_id_json = serde_json::to_string(&audio_id)
                    .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                let script = format!(
                    r#"
                    (function() {{
                        let audio = document.getElementById({audio_id});
                        if (audio) audio.playbackRate = {speed};
                    }})();
                    "#,
                    audio_id = audio_id_json,
                    speed = speed,
                );
                let _ = document::eval(&script).await;
            });
        }
    });

    let is_live = use_memo(move || {
        MUSIC_PLAYER
            .resolve()
            .current_track()
            .cloned()
            .as_ref()
            .map(|t| t.is_live_stream)
            .unwrap_or(false)
    });
    use_effect(move || {
        if !is_live() && MUSIC_PLAYER.resolve().now_playing().cloned().is_some() {
            music_player::clear_now_playing();
        }
    });

    #[cfg(feature = "mobile_platform")]
    let _native_snapshot_poller = use_coroutine(move |_rx: UnboundedReceiver<()>| async move {
        loop {
            crate::platform::timer::sleep_ms(1000).await;
            if *is_seeking.read() {
                continue;
            }
            // The snapshot JNI must run OFF the main thread: dioxus tasks
            // (coroutines) are polled on the main event-loop thread on
            // mobile, and a synchronous JNI call there stalls event
            // dispatch and wry's global android mutex — the UI freezes
            // while audio keeps playing. Awaiting the handle inside the
            // loop also keeps snapshots ordered.
            let snap = tokio::task::spawn_blocking(crate::platform::android_media::snapshot)
                .await
                .ok()
                .and_then(|r| r.ok());
            if let Some(snapshot) = snap {
                music_player::sync_native_playback_snapshot(snapshot);
            }
        }
    });

    #[cfg(not(feature = "mobile_platform"))]
    let _now_playing_poller = use_coroutine(move |_rx: UnboundedReceiver<()>| async move {
        loop {
            crate::platform::timer::sleep_ms(2000).await;
            if !is_live() {
                continue;
            }
            let result = document::eval(
                r#"
                if (window.hlsManager && window.hlsManager.nowPlaying) {
                    return JSON.stringify(window.hlsManager.nowPlaying);
                }
                return null;
                "#,
            )
            .await;
            if let Ok(json_val) = result
                && let Some(json_str) = json_val.as_str()
                    && let Ok(now_playing) = serde_json::from_str::<NowPlaying>(json_str)
                        && now_playing.has_data() {
                            music_player::set_now_playing(Some(now_playing));
                        }
        }
    });

    let onerror_handler = {
        #[cfg(feature = "mobile_platform")]
        {
            move |_| {
                if !music_player::try_next_stream_mobile() {
                    music_player::set_playback_error(Some(
                        "Playback error on this platform. Please retry.".to_string(),
                    ));
                }
            }
        }
        #[cfg(not(feature = "mobile_platform"))]
        {
            move |_| {
                if !music_player::try_next_stream() {
                    music_player::set_playback_error(Some(
                        "Playback error on this platform. Please retry.".to_string(),
                    ));
                }
            }
        }
    };

    if !is_visible || current_track.is_none() {
        #[cfg(feature = "mobile_platform")]
        {
            return rsx! {};
        }
        #[cfg(not(feature = "mobile_platform"))]
        return rsx! {
            audio {
                id: "{audio_id}",
                preload: "metadata",
                style: "display: none;",
                ontimeupdate: move |_evt| {
                    if !*is_seeking.read() {
                        #[cfg(feature = "web")]
                        if let Some(target) = _evt.data.as_web_event().target()
                            && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                                let current_time = audio.current_time();
                                if !current_time.is_nan() {
                                    last_synced_time.set(current_time);
                                    music_player::set_current_time(current_time);
                                    let dur = audio.duration();
                                    if !dur.is_nan() && dur > 0.0 {
                                        spawn(async move {
                                            crate::platform::media_session::set_position_state(dur, current_time, 1.0).await;
                                        });
                                    }
                                }
                            }
                    }
                },
                onloadedmetadata: move |_evt| {
                    #[cfg(feature = "web")]
                    if let Some(target) = _evt.data.as_web_event().target()
                        && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                            let duration = audio.duration();
                            if !duration.is_nan() {
                                music_player::set_duration(duration);
                                let pos = audio.current_time();
                                spawn(async move {
                                    crate::platform::media_session::set_position_state(duration, pos, 1.0).await;
                                });
                            }
                        }
                },
                onended: move |_| {
                    music_player::next_track();
                },
            }
        };
    }

    let Some(track) = current_track.as_ref() else {
        return rsx! {};
    };
    let is_hls_track = track.media_url.to_lowercase().contains(".m3u8");

    rsx! {
        if cfg!(not(feature = "mobile_platform")) {
            audio {
                id: "{audio_id}",
                preload: if track.is_live_stream { "none" } else { "metadata" },
                style: "display: none;",
                src: if cfg!(feature = "web") && !is_hls_track {
                    track.media_url.as_str()
                } else {
                    ""
                },
                ontimeupdate: move |_evt| {
                    if !*is_seeking.read() {
                        #[cfg(feature = "web")]
                        if let Some(target) = _evt.data.as_web_event().target()
                            && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                                let current_time = audio.current_time();
                                if !current_time.is_nan() {
                                    last_synced_time.set(current_time);
                                    music_player::set_current_time(current_time);
                                    let dur = audio.duration();
                                    if !dur.is_nan() && dur > 0.0 {
                                        spawn(async move {
                                            crate::platform::media_session::set_position_state(dur, current_time, 1.0).await;
                                        });
                                    }
                                }
                            }
                    }
                },
                onloadedmetadata: move |_evt| {
                    #[cfg(feature = "web")]
                    if let Some(target) = _evt.data.as_web_event().target()
                        && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                            let duration = audio.duration();
                            if !duration.is_nan() {
                                music_player::set_duration(duration);
                                let pos = audio.current_time();
                                spawn(async move {
                                    crate::platform::media_session::set_position_state(duration, pos, 1.0).await;
                                });
                            }
                        }
                },
                onended: move |_| {
                    music_player::next_track();
                },
                onerror: onerror_handler,
                onwaiting: move |_| {
                    music_player::set_buffering(true);
                },
                onplaying: move |_| {
                    music_player::set_buffering(false);
                    music_player::set_playback_error(None);
                },
            }
        }
        if matches!(view_mode, PlayerViewMode::Bar) {
            PlayerBar { }
        }
        if matches!(view_mode, PlayerViewMode::Expanded) {
            PlayerExpanded { }
        }
        if matches!(view_mode, PlayerViewMode::Floating) {
            PlayerFloating { }
        }
    }
}

#[cfg(test)]
mod position_publish_tests {
    use super::should_publish_position;

    const REST: (f64, f64) = (10.0, 200.0);

    /// A paused player with an already-published position stays quiet: the
    /// 100 ms poll used to publish this unchanged state ten times a second.
    #[test]
    fn paused_and_unchanged_publishes_nothing() {
        assert!(!should_publish_position(false, false, 10.0, 200.0, REST));
    }

    /// While playing every tick publishes (the position is advancing).
    #[test]
    fn playing_always_publishes() {
        assert!(should_publish_position(true, true, 10.0, 200.0, REST));
        assert!(should_publish_position(true, false, 10.0, 200.0, REST));
    }

    /// The first tick after a stop sends the final position once; the next
    /// one is quiet again.
    #[test]
    fn stop_publishes_one_trailing_position() {
        assert!(should_publish_position(false, true, 10.0, 200.0, REST));
        assert!(!should_publish_position(false, false, 10.0, 200.0, REST));
    }

    /// A seek or a duration change while paused must still reach the shell.
    #[test]
    fn paused_seek_or_duration_change_publishes() {
        assert!(should_publish_position(false, false, 150.0, 200.0, REST));
        assert!(should_publish_position(false, false, 10.0, 300.0, REST));
    }

    /// An uninitialised player (NaN position/duration against the NaN seed)
    /// does not publish forever.
    #[test]
    fn nan_compares_equal_to_itself() {
        let nan = (f64::NAN, f64::NAN);
        assert!(!should_publish_position(false, false, f64::NAN, f64::NAN, nan));
        assert!(should_publish_position(false, false, 0.0, f64::NAN, nan));
    }
}
