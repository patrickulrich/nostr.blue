#[cfg(feature = "web")]
pub async fn update_metadata(
    title: &str,
    artist: &str,
    album: &str,
    artwork_url: Option<&str>,
) {
    let artwork_js = match artwork_url {
        Some(url) => {
            let src_json = serde_json::to_string(url).unwrap_or_else(|_| "''".to_string());
            format!("[{{ src: {}, sizes: '512x512', type: 'image/jpeg' }}]", src_json)
        }
        None => "[]".to_string(),
    };
    let title_json = serde_json::to_string(title).unwrap_or_default();
    let artist_json = serde_json::to_string(artist).unwrap_or_default();
    let album_json = serde_json::to_string(album).unwrap_or_default();
    let script = format!(
        r#"if ('mediaSession' in navigator) {{
            navigator.mediaSession.metadata = new MediaMetadata({{
                title: {title_json},
                artist: {artist_json},
                album: {album_json},
                artwork: {artwork_js}
            }});
        }}"#
    );
    let _ = dioxus::document::eval(&script).await;
}

#[cfg(feature = "web")]
pub async fn set_playback_state(playing: bool) {
    let state = if playing { "playing" } else { "paused" };
    let script = format!(
        "if ('mediaSession' in navigator) {{ navigator.mediaSession.playbackState = '{}'; }}",
        state
    );
    let _ = dioxus::document::eval(&script).await;
}

#[cfg(feature = "web")]
pub async fn set_position_state(duration: f64, position: f64, playback_rate: f64) {
    if !duration.is_finite() || duration <= 0.0 {
        return;
    }
    let clamped_pos = if position.is_finite() {
        position.clamp(0.0, duration)
    } else {
        0.0
    };
    let safe_rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate
    } else {
        1.0
    };
    let script = format!(
        "if ('mediaSession' in navigator && typeof navigator.mediaSession.setPositionState === 'function') {{ try {{ navigator.mediaSession.setPositionState({{ duration: {}, playbackRate: {}, position: {} }}); }} catch (_) {{}} }}",
        duration, safe_rate, clamped_pos
    );
    let _ = dioxus::document::eval(&script).await;
}

#[cfg(feature = "web")]
pub async fn setup_action_handlers(audio_id: &str) {
    let audio_id_json = serde_json::to_string(audio_id).unwrap_or_else(|_| "''".to_string());
    let script = format!(
        r#"if ('mediaSession' in navigator) {{
            var audioId = {audio_id_json};
            var getAudio = function() {{ return document.getElementById(audioId); }};
            var emit = function(detail) {{
                window.dispatchEvent(new CustomEvent('mediaaction', {{ detail: detail }}));
            }};
            var bind = function(action, handler) {{
                try {{ navigator.mediaSession.setActionHandler(action, handler); }} catch (_) {{}}
            }};
            bind('play', function() {{
                var a = getAudio();
                if (a && a.paused) {{
                    try {{ var p = a.play(); if (p && p.catch) p.catch(function() {{}}); }} catch (_) {{}}
                }}
                emit({{ action: 'play' }});
            }});
            bind('pause', function() {{
                var a = getAudio();
                if (a && !a.paused) {{ a.pause(); }}
                emit({{ action: 'pause' }});
            }});
            bind('seekto', function(details) {{
                if (details && typeof details.seekTime === 'number' && isFinite(details.seekTime)) {{
                    var a = getAudio();
                    if (a) {{ a.currentTime = details.seekTime; }}
                    emit({{ action: 'seekto', seekTime: details.seekTime }});
                }}
            }});
            bind('seekbackward', function(details) {{
                var offset = (details && typeof details.seekOffset === 'number' && isFinite(details.seekOffset)) ? details.seekOffset : null;
                emit({{ action: 'seekbackward', seekOffset: offset }});
            }});
            bind('seekforward', function(details) {{
                var offset = (details && typeof details.seekOffset === 'number' && isFinite(details.seekOffset)) ? details.seekOffset : null;
                emit({{ action: 'seekforward', seekOffset: offset }});
            }});
            bind('nexttrack', function() {{
                emit({{ action: 'nexttrack' }});
            }});
            bind('previoustrack', function() {{
                emit({{ action: 'previoustrack' }});
            }});
        }}"#
    );
    let _ = dioxus::document::eval(&script).await;
}

#[cfg(not(feature = "web"))]
pub async fn update_metadata(_: &str, _: &str, _: &str, _: Option<&str>) {}
#[cfg(not(feature = "web"))]
pub async fn set_playback_state(_: bool) {}
#[cfg(not(feature = "web"))]
pub async fn set_position_state(_: f64, _: f64, _: f64) {}
#[cfg(not(feature = "web"))]
pub async fn setup_action_handlers(_: &str) {}
