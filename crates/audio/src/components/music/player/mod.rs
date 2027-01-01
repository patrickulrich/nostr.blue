pub mod audio_controls_sheet;
pub mod clip_maker_sheet;
pub mod expanded_seek_bar;
pub mod player_bar;
pub mod player_expanded;
pub mod player_floating;
pub mod queue_drawer;
pub mod sleep_timer_sheet;

#[cfg(not(feature = "mobile_platform"))]
use crate::stores::music_player::AudioDspStatus;
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, PlayerViewMode, MUSIC_PLAYER,
};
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
    if !seconds.is_finite() || seconds < 0.0 {
        return "0:00".to_string();
    }
    let total_secs = seconds.floor() as u64;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{}:{:02}", mins, secs)
    }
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
    let mut dsp_lane = use_signal(|| false);
    #[cfg(not(feature = "mobile_platform"))]
    let dsp_sync_guard = use_stale_guard();
    #[cfg(not(feature = "mobile_platform"))]
    let mut last_synced_time = use_signal(|| 0.0f64);
    let audio_id: &'static str = "global-music-player-audio";

    // Mirror field-granular playback state into `nostrblue_core::lifecycle::PLAYBACK_SNAPSHOT`
    // so non-audio verticals (e.g. `crates/faith`) can follow active verses/ayahs
    // without importing `music_player` or subscribing root views to 4 Hz time ticks.
    {
        let track_id = current_track.as_ref().map(|t| t.id.clone());
        let source_meta = match current_track.as_ref().map(|t| &t.source) {
            Some(crate::stores::audio::nostr_music::TrackSource::Bible {
                translation,
                book,
                chapter,
                reader,
            }) => nostrblue_core::lifecycle::AudioSourceMeta::Bible {
                translation: translation.clone(),
                book: book.clone(),
                chapter: *chapter,
                reader: reader.clone(),
            },
            Some(crate::stores::audio::nostr_music::TrackSource::Quran {
                surah,
                ayah,
                reciter,
            }) => nostrblue_core::lifecycle::AudioSourceMeta::Quran {
                surah: *surah,
                ayah: ayah.unwrap_or(1),
                reciter: reciter.clone(),
            },
            _ => nostrblue_core::lifecycle::AudioSourceMeta::Generic,
        };
        let playing = *store.is_playing().read();
        let buffering = *store.is_buffering().read();
        let dur = *store.duration().read();
        use_effect(use_reactive(
            (&track_id, &source_meta, &playing, &buffering, &dur),
            move |(tid, src, is_p, is_b, d)| {
                use nostrblue_core::lifecycle::{PlaybackSnapshotStoreExt, PLAYBACK_SNAPSHOT};
                let snap = PLAYBACK_SNAPSHOT.resolve();
                if *snap.current_track_id().peek() != tid {
                    snap.current_track_id().set(tid);
                }
                if *snap.current_source().peek() != src {
                    snap.current_source().set(src);
                }
                if *snap.is_playing().peek() != is_p {
                    snap.is_playing().set(is_p);
                }
                if *snap.is_buffering().peek() != is_b {
                    snap.is_buffering().set(is_b);
                }
                if (*snap.duration().peek() - d).abs() > f64::EPSILON {
                    snap.duration().set(d);
                }
            },
        ));
    }
    use_effect(move || {
        use nostrblue_core::lifecycle::{PlaybackSnapshotStoreExt, PLAYBACK_SNAPSHOT};
        let t = *MUSIC_PLAYER.resolve().current_time().read();
        let mut snap_time = PLAYBACK_SNAPSHOT.resolve().current_time();
        if (*snap_time.peek() - t).abs() > f64::EPSILON {
            snap_time.set(t);
        }
    });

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

    // Opt-in audible-gated V4V Streaming Sats heartbeat (peeks only — zero root subscriptions).
    {
        use_future(move || async move {
            let mut last_track_id: Option<String> = None;
            let mut last_pos_f64: f64 = 0.0;
            loop {
                crate::platform::timer::sleep_ms(15_000).await;
                let snapshot = {
                    let s = MUSIC_PLAYER.peek();
                    s.current_track.clone().map(|track| {
                        (
                            track,
                            s.is_playing,
                            s.is_buffering,
                            s.is_muted,
                            s.volume,
                            s.playback_error.is_some(),
                            s.current_time.max(0.0),
                        )
                    })
                };
                if let Some((
                    track,
                    is_playing,
                    is_buffering,
                    is_muted,
                    volume,
                    has_error,
                    pos_f64,
                )) = snapshot
                {
                    let same_track = last_track_id.as_deref() == Some(track.id.as_str());
                    let has_progressed = same_track && pos_f64 > last_pos_f64 + 0.5;
                    last_track_id = Some(track.id.clone());
                    last_pos_f64 = pos_f64;
                    if track.value_block.is_some() {
                        crate::stores::audio::v4v_stream::tick_audible_stream(
                            &track,
                            15,
                            is_playing,
                            is_buffering,
                            has_progressed,
                            is_muted,
                            volume,
                            has_error,
                            pos_f64.floor() as u64,
                        )
                        .await;
                    }
                } else {
                    last_track_id = None;
                    last_pos_f64 = 0.0;
                }
            }
        });
    }

    // 1-second sleep timer & 30-second live stream stalled-start detector (peeks only).
    {
        use_future(move || async move {
            let mut live_stall_track_id: Option<String> = None;
            let mut live_stall_secs: u32 = 0;
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                music_player::tick_sleep_timer();

                let live_snap = {
                    let s = MUSIC_PLAYER.peek();
                    s.current_track.as_ref().and_then(|t| {
                        t.is_live_stream.then(|| {
                            (
                                t.id.clone(),
                                s.is_playing,
                                s.is_buffering,
                                s.current_time,
                                s.playback_error.is_some(),
                            )
                        })
                    })
                };
                if let Some((id, is_playing, is_buffering, cur_time, has_err)) = live_snap {
                    if is_playing && !has_err && (is_buffering || cur_time <= 0.1) {
                        if live_stall_track_id.as_deref() == Some(id.as_str()) {
                            live_stall_secs = live_stall_secs.saturating_add(1);
                        } else {
                            live_stall_track_id = Some(id);
                            live_stall_secs = 1;
                        }
                        if live_stall_secs == 30 {
                            #[cfg(feature = "mobile_platform")]
                            let switched = music_player::try_next_stream_mobile();
                            #[cfg(not(feature = "mobile_platform"))]
                            let switched = music_player::try_next_stream();
                            if !switched {
                                music_player::set_playback_error(Some(
                                    "Stream stalled — tap Go Live to reconnect".to_string(),
                                ));
                            }
                            live_stall_secs = 0;
                        }
                    } else {
                        live_stall_secs = 0;
                    }
                } else {
                    live_stall_track_id = None;
                    live_stall_secs = 0;
                }
            }
        });
    }

    // Automatic podcast JSON chapters loader -> populates unified `MUSIC_PLAYER.active_markers`.
    #[cfg(feature = "podcasts")]
    {
        let chapters_key = store.current_track().cloned().and_then(|t| {
            t.chapters_url.map(|u| (t.id, u))
        });
        let chapters_guard = use_stale_guard();
        use_effect(use_reactive((&chapters_key,), move |(key_opt,)| {
            let Some((track_id, url)) = key_opt else {
                return;
            };
            let stamp = chapters_guard.bump();
            spawn(async move {
                // Try offline SQLite chapters bundle first on native builds.
                #[cfg(feature = "native")]
                let offline_json: Option<String> =
                    crate::stores::downloads::db::get_offline_bundle(&track_id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|b| b.chapters_json);
                #[cfg(not(feature = "native"))]
                let offline_json: Option<String> = None;

                let parsed = if let Some(json_str) = offline_json {
                    serde_json::from_str::<nostrblue_protocol::audio::podcast::ChaptersFile>(&json_str).ok()
                } else {
                    match crate::services::podcast_rss::fetch_chapters(&url).await {
                        Ok(file) => Some(file),
                        Err(_) => crate::services::podcast_index::fetch_chapters_proxied(&url)
                            .await
                            .ok(),
                    }
                };
                if chapters_guard.is_stale(stamp) {
                    return;
                }
                if let Some(chapters_file) = parsed {
                    let markers: Vec<music_player::PlayerMarker> = chapters_file
                        .chapters
                        .into_iter()
                        .map(|c| music_player::PlayerMarker {
                            start_time: c.start_time,
                            end_time: c.end_time,
                            title: c.title.unwrap_or_else(|| format_time(c.start_time)),
                            img: c.img,
                            url: c.url,
                            is_verse: false,
                            toc: c.toc.unwrap_or(true),
                        })
                        .collect();
                    if !markers.is_empty() {
                        music_player::set_active_markers(track_id, markers);
                    }
                }
            });
        }));
    }

    // Source-bind `use_effect` MUST be declared BEFORE the Web Audio DSP
    // `use_effect` below so toggling `dsp_lane` resets `native_source_bound`
    // before the DSP effect runs on the freshly mounted `<audio>` element.
    #[cfg(not(feature = "mobile_platform"))]
    {
        let current_track_for_bind = store.current_track().cloned();
        let is_playing_for_bind = store.is_playing().cloned();
        let is_visible_for_bind = store.is_visible().cloned();
        let replay_seq_for_bind = store.replay_seq().cloned();
        let dsp_lane_for_bind = *dsp_lane.read();
        let mut last_replay_seq = use_signal(|| replay_seq_for_bind);
        use_effect(use_reactive(
            (
                &current_track_for_bind,
                &is_playing_for_bind,
                &is_visible_for_bind,
                &replay_seq_for_bind,
                &dsp_lane_for_bind,
            ),
            move |(current_track, is_playing, is_visible, replay_seq, _lane)| {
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
                            if (window.podcastStorage && audio.dataset.opfsId) {{
                                window.podcastStorage.revokeBlobUrl(audio.dataset.opfsId);
                                delete audio.dataset.opfsId;
                            }}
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
            let is_live_stream = track.is_live_stream;
            let is_hls = music_player::current_stream_is_hls()
                || crate::utils::radio::StreamFormat::from_url(&media_url).is_hls();
            #[cfg(feature = "web")]
            let web_opfs_id = if !is_live_stream && !is_hls {
                crate::stores::downloads::store::completed_download_id_for_track(track)
            } else {
                None
            };
            let effective_speed = music_player::effective_playback_speed(
                Some(track),
                *MUSIC_PLAYER.resolve().playback_speed().peek(),
            );
            let pending_seek = music_player::take_pending_seek();
            let pending_seek_js = pending_seek
                .filter(|s| s.is_finite() && *s > 0.0 && !is_live_stream)
                .map(|s| format!("{s:.3}"))
                .unwrap_or_else(|| "null".to_string());
            let force_replay_literal = if force_replay { "true" } else { "false" };
            let hls_mode_literal = if is_live_stream { "\"radio\"" } else { "\"vod\"" };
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
                #[cfg(feature = "web")]
                let (effective_media_url, resolved_opfs_id): (String, Option<String>) =
                    if let Some(ref dl_id) = web_opfs_id {
                        match crate::stores::downloads::web_media::resolve_blob_url(dl_id).await {
                            Some(blob_url) => (blob_url, Some(dl_id.clone())),
                            None => (media_url.clone(), None),
                        }
                    } else {
                        (media_url.clone(), None)
                    };
                #[cfg(not(feature = "web"))]
                let (effective_media_url, resolved_opfs_id): (String, Option<String>) =
                    (media_url.clone(), None);
                let audio_id_json = serde_json::to_string(&audio_id)
                    .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                let media_url_json = serde_json::to_string(&effective_media_url)
                    .unwrap_or_else(|_| "\"\"".to_string());
                let opfs_id_json = match &resolved_opfs_id {
                    Some(id) => serde_json::to_string(id).unwrap_or_else(|_| "null".to_string()),
                    None => "null".to_string(),
                };
                let is_playing_literal = if is_playing { "true" } else { "false" };
                let script = if is_hls {
                    format!(
                        r#"
                            return (async function() {{
                                try {{
                                    let audio = document.getElementById({audio_id});
                                    if (!audio) return "missing";
                                    audio.dataset.isPlaying = {is_playing};
                                    audio.playbackRate = {effective_speed};
                                    if (audio.dataset.currentUrl === {media_url}) {{
                                        audio.dataset.bindToken = "{bind_token}";
                                        if ({force_replay}) {{
                                            try {{ audio.currentTime = 0; }} catch (_) {{}}
                                            try {{ await audio.play(); }} catch (e) {{
                                                audio.dataset.isPlaying = 'false';
                                                console.log('Play failed:', e);
                                                return "play_rejected:" + (e.name || e.message || 'blocked');
                                            }}
                                        }} else if ({pending_seek} !== null) {{
                                            try {{ audio.currentTime = {pending_seek}; }} catch (_) {{}}
                                            if ({is_playing} && audio.paused) {{
                                                try {{ await audio.play(); }} catch (e) {{
                                                    audio.dataset.isPlaying = 'false';
                                                    console.log('Play failed:', e);
                                                    return "play_rejected:" + (e.name || e.message || 'blocked');
                                                }}
                                            }}
                                        }} else if ({is_playing} && audio.paused) {{
                                            try {{ await audio.play(); }} catch (e) {{
                                                audio.dataset.isPlaying = 'false';
                                                console.log('Play failed:', e);
                                                return "play_rejected:" + (e.name || e.message || 'blocked');
                                            }}
                                        }} else if (!{is_playing} && !audio.paused) {{
                                            audio.pause();
                                        }}
                                        return "bound:" + audio.dataset.currentUrl;
                                    }}
                                    if (!window.hlsManager) {{
                                        return "error:HLS manager unavailable";
                                    }}
                                    const result = await window.hlsManager.attachToMedia(
                                        {audio_id},
                                        {media_url},
                                        {{ forceHls: true, mode: {hls_mode} }}
                                    );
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
                                    audio.playbackRate = {effective_speed};
                                    if ({pending_seek} !== null) {{
                                        try {{ audio.currentTime = {pending_seek}; }} catch (_) {{}}
                                    }}
                                    if ({is_playing}) {{
                                        try {{ await audio.play(); }} catch (e) {{
                                            audio.dataset.isPlaying = 'false';
                                            console.log('Play failed:', e);
                                            return "play_rejected:" + (e.name || e.message || 'blocked');
                                        }}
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
                        effective_speed = effective_speed,
                        pending_seek = pending_seek_js,
                        hls_mode = hls_mode_literal,
                    )
                } else {
                    format!(
                        r#"
                            return (async function() {{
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
                                if (audio._nostrBlueOnLoadedMeta) {{
                                    audio.removeEventListener('loadedmetadata', audio._nostrBlueOnLoadedMeta);
                                    audio._nostrBlueOnLoadedMeta = null;
                                }}
                                const seekTarget = {pending_seek};
                                const nextOpfsId = {opfs_id};
                                if (urlChanged) {{
                                    if (window.podcastStorage && audio.dataset.opfsId && audio.dataset.opfsId !== nextOpfsId) {{
                                        window.podcastStorage.revokeBlobUrl(audio.dataset.opfsId);
                                    }}
                                    if (nextOpfsId) {{
                                        audio.dataset.opfsId = nextOpfsId;
                                    }} else {{
                                        delete audio.dataset.opfsId;
                                    }}
                                    audio.dataset.currentUrl = {media_url};
                                    audio.dataset.bindToken = "{bind_token}";
                                    audio.src = {media_url};
                                    audio.playbackRate = {effective_speed};
                                    const onLoadedMeta = function() {{
                                        if (audio.dataset.currentUrl !== {media_url}) return;
                                        audio.removeEventListener('loadedmetadata', onLoadedMeta);
                                        audio._nostrBlueOnLoadedMeta = null;
                                        audio.playbackRate = {effective_speed};
                                        if (seekTarget !== null) {{
                                            try {{ audio.currentTime = seekTarget; }} catch (_) {{}}
                                        }}
                                    }};
                                    audio._nostrBlueOnLoadedMeta = onLoadedMeta;
                                    audio.addEventListener('loadedmetadata', onLoadedMeta);
                                    if ({is_playing}) {{
                                        const onCanPlay = function() {{
                                            if (audio.dataset.currentUrl !== {media_url}) return;
                                            if (audio.dataset.currentUrl !== audio.dataset.pendingUrl) return;
                                            if (audio.dataset.isPlaying !== 'true') return;
                                            audio.removeEventListener('canplay', onCanPlay);
                                            audio._nostrBlueOnCanPlay = null;
                                            audio.playbackRate = {effective_speed};
                                            if (seekTarget !== null && audio.currentTime < 1.0) {{
                                                try {{ audio.currentTime = seekTarget; }} catch (_) {{}}
                                            }}
                                            audio.play().catch(e => {{
                                                audio.dataset.isPlaying = 'false';
                                                console.log('Play failed:', e.name, e.message);
                                                audio.dispatchEvent(new Event('pause'));
                                            }});
                                        }};
                                        audio._nostrBlueOnCanPlay = onCanPlay;
                                        audio.dataset.pendingUrl = {media_url};
                                        audio.addEventListener('canplay', onCanPlay);
                                        audio.load();
                                    }}
                                }} else {{
                                    audio.dataset.bindToken = "{bind_token}";
                                    audio.playbackRate = {effective_speed};
                                    if ({force_replay}) {{
                                        try {{ audio.currentTime = 0; }} catch (_) {{}}
                                        try {{ await audio.play(); }} catch (e) {{
                                            audio.dataset.isPlaying = 'false';
                                            console.log('Play failed:', e.name, e.message);
                                            return "play_rejected:" + (e.name || e.message || 'blocked');
                                        }}
                                    }} else if (seekTarget !== null) {{
                                        try {{ audio.currentTime = seekTarget; }} catch (_) {{}}
                                        if ({is_playing} && audio.paused) {{
                                            try {{ await audio.play(); }} catch (e) {{
                                                audio.dataset.isPlaying = 'false';
                                                console.log('Play failed:', e.name, e.message);
                                                return "play_rejected:" + (e.name || e.message || 'blocked');
                                            }}
                                        }}
                                    }} else if ({is_playing} && audio.paused) {{
                                        try {{ await audio.play(); }} catch (e) {{
                                            audio.dataset.isPlaying = 'false';
                                            console.log('Play failed:', e.name, e.message);
                                            return "play_rejected:" + (e.name || e.message || 'blocked');
                                        }}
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
                        effective_speed = effective_speed,
                        pending_seek = pending_seek_js,
                        opfs_id = opfs_id_json,
                    )
                };
                match document::eval(&script).await {
                    Ok(val) => {
                        let result = parse_audio_bind_result(val);
                        if native_bind_token.current() == bind_token {
                            if result == format!("bound:{}", effective_media_url) {
                                native_source_bound.set(true);
                                music_player::set_playback_error(None);
                            } else if result.starts_with("play_rejected:") {
                                // Clear `is_playing` when browser autoplay or audio.play() rejects
                                // so V4V streaming and UI state never think stalled audio is playing.
                                native_source_bound.set(true);
                                music_player::pause_if_playing();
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

    // Unified Web/Desktop Web Audio DSP graph (Voice Boost + Skip Silence) with
    // two-lane `<audio key="audio-{dsp_lane}">` isolation so opaque cross-origin
    // streams NEVER get permanently muted by a prior `createMediaElementSource`.
    #[cfg(not(feature = "mobile_platform"))]
    {
        let voice_boost_active = use_memo(move || {
            let store = MUSIC_PLAYER.resolve();
            let enabled = *store.voice_boost().read();
            let supports = store
                .current_track()
                .cloned()
                .is_some_and(|t| t.capabilities().supports_voice_boost);
            enabled && supports
        });
        let skip_silence_active = use_memo(move || {
            let store = MUSIC_PLAYER.resolve();
            let enabled = *store.skip_silence().read();
            let supports = store.current_track().cloned().is_some_and(|t| {
                t.capabilities().supports_skip_silence && !t.is_live_stream
            });
            enabled && supports
        });
        let track_url_for_dsp = use_memo(move || {
            MUSIC_PLAYER
                .resolve()
                .current_track()
                .cloned()
                .map(|t| (t.id, t.media_url, t.is_live_stream))
        });
        let is_playing_for_dsp = use_memo(move || *MUSIC_PLAYER.resolve().is_playing().read());

        use_effect(move || {
            let vb = *voice_boost_active.read();
            let ss = *skip_silence_active.read();
            let track_info = track_url_for_dsp.read().clone();
            let playing = *is_playing_for_dsp.read();
            let lane_is_dsp = *dsp_lane.read();
            let source_bound = *native_source_bound.read();

            let Some((_tid, _media_url, is_live_stream)) = track_info else {
                music_player::set_audio_dsp_status(AudioDspStatus::Inactive);
                if lane_is_dsp {
                    dsp_lane.set(false);
                }
                return;
            };
            if !source_bound {
                return;
            }

            let stamp = dsp_sync_guard.bump();
            let audio_id_json = serde_json::to_string(&audio_id)
                .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
            let vb_lit = if vb { "true" } else { "false" };
            let ss_lit = if ss { "true" } else { "false" };
            let playing_lit = if playing { "true" } else { "false" };
            let lane_lit = if lane_is_dsp { "true" } else { "false" };
            let base_speed = music_player::effective_playback_speed(
                MUSIC_PLAYER.peek().current_track.as_ref(),
                *MUSIC_PLAYER.resolve().playback_speed().peek(),
            );

            spawn(async move {
                let script = format!(
                    r#"
                    return (async function() {{
                        const audio = document.getElementById({audio_id});
                        if (!audio) return "inactive";
                        const src = audio.currentSrc || audio.src || audio.dataset.currentUrl || '';
                        if (!src) return "inactive";
                        audio._nbBasePlaybackRate = {base_speed};

                        function stopSkipLoop(dsp) {{
                            if (dsp && dsp.skipTimer) {{
                                clearInterval(dsp.skipTimer);
                                dsp.skipTimer = null;
                            }}
                            if (dsp && dsp.inSilence) {{
                                dsp.inSilence = false;
                                dsp.silentFrames = 0;
                                try {{ audio.playbackRate = audio._nbBasePlaybackRate || {base_speed}; }} catch (_) {{}}
                            }}
                        }}

                        function teardownDsp() {{
                            const dsp = audio._nbDsp;
                            if (!dsp) return;
                            stopSkipLoop(dsp);
                            try {{ dsp.ctx && dsp.ctx.close && dsp.ctx.close().catch(() => {{}}); }} catch (_) {{}}
                            audio._nbDsp = null;
                        }}

                        function cacheKeyFor(u) {{
                            try {{
                                const parsed = new URL(u, window.location.href);
                                return parsed.origin + parsed.pathname;
                            }} catch (_) {{
                                return u;
                            }}
                        }}

                        function isAlwaysSafeOrigin(u) {{
                            if (!u) return false;
                            if (u.startsWith('blob:') || u.startsWith('http://127.0.0.1') || u.startsWith('http://localhost')) {{
                                return true;
                            }}
                            try {{
                                return new URL(u, window.location.href).origin === window.location.origin;
                            }} catch (_) {{
                                return false;
                            }}
                        }}

                        const alwaysSafe = isAlwaysSafeOrigin(src);
                        const wantDsp = {vb} || {ss};

                        // If we are on the DSP lane (which may already have captured `<audio>`
                        // via `createMediaElementSource`), NEVER allow an unverified remote
                        // source to stay on it — switch back to the plain lane immediately.
                        if (!wantDsp) {{
                            if (audio._nbDsp) {{
                                const dsp = audio._nbDsp;
                                stopSkipLoop(dsp);
                                dsp.presence.gain.value = 0;
                                dsp.comp.threshold.value = 0;
                                dsp.comp.knee.value = 0;
                                dsp.comp.ratio.value = 1;
                                dsp.makeup.gain.value = 1.0;
                            }}
                            if ({lane} && !alwaysSafe) {{
                                const cache = window.__nbAudioCorsCache;
                                const key = cacheKeyFor(src);
                                if (!cache || cache.get(key) !== true) {{
                                    teardownDsp();
                                    return "need_plain_lane";
                                }}
                            }}
                            return "inactive";
                        }}

                        const Ctx = window.AudioContext || window.webkitAudioContext;
                        if (!Ctx) {{
                            return "unsupported";
                        }}

                        let corsOk = alwaysSafe;
                        if (!corsOk) {{
                            window.__nbAudioCorsCache = window.__nbAudioCorsCache || new Map();
                            const cache = window.__nbAudioCorsCache;
                            const key = cacheKeyFor(src);
                            if (cache.has(key)) {{
                                corsOk = cache.get(key) === true;
                            }} else {{
                                const ctrl = new AbortController();
                                const tid = setTimeout(() => ctrl.abort(), 2000);
                                try {{
                                    const resp = await fetch(src, {{
                                        method: 'GET',
                                        mode: 'cors',
                                        credentials: 'omit',
                                        signal: ctrl.signal,
                                    }});
                                    corsOk = Boolean(resp && resp.ok && resp.type === 'cors');
                                }} catch (_) {{
                                    corsOk = false;
                                }} finally {{
                                    clearTimeout(tid);
                                    try {{ ctrl.abort(); }} catch (_) {{}}
                                }}
                                if (cache.size >= 128) {{
                                    const oldest = cache.keys().next().value;
                                    if (oldest !== undefined) cache.delete(oldest);
                                }}
                                cache.set(key, corsOk);
                            }}
                        }}

                        if (!corsOk) {{
                            if ({lane}) {{
                                teardownDsp();
                                return "cors_need_plain_lane";
                            }}
                            return "cors_restricted";
                        }}

                        // CORS is confirmed (or Class A local/blob). Ensure we are mounted on
                        // the dedicated DSP `<audio crossorigin="anonymous">` lane before
                        // attaching `createMediaElementSource`.
                        if (!{lane}) {{
                            return "need_dsp_lane";
                        }}

                        try {{
                            if (!audio._nbDsp) {{
                                const ctx = new Ctx();
                                const source = ctx.createMediaElementSource(audio);

                                // Voice Boost chain: 80Hz high-pass -> +2.5dB 2.5kHz presence ->
                                // dynamic compressor -> makeup gain -> brickwall limiter.
                                const hp = ctx.createBiquadFilter();
                                hp.type = 'highpass';
                                hp.frequency.value = 80;

                                const presence = ctx.createBiquadFilter();
                                presence.type = 'peaking';
                                presence.frequency.value = 2500;
                                presence.Q.value = 0.8;
                                presence.gain.value = 0;

                                const comp = ctx.createDynamicsCompressor();
                                comp.threshold.value = 0;
                                comp.knee.value = 0;
                                comp.ratio.value = 1;
                                comp.attack.value = 0.005;
                                comp.release.value = 0.15;

                                const makeup = ctx.createGain();
                                makeup.gain.value = 1.0;

                                const limiter = ctx.createDynamicsCompressor();
                                limiter.threshold.value = -1.5;
                                limiter.knee.value = 0;
                                limiter.ratio.value = 20;
                                limiter.attack.value = 0.001;
                                limiter.release.value = 0.05;

                                // Parallel pre-compressor AnalyserNode so Voice Boost makeup gain
                                // never skews Skip Silence loudness measurements.
                                const analyser = ctx.createAnalyser();
                                analyser.fftSize = 2048;
                                analyser.smoothingTimeConstant = 0.0;

                                source.connect(hp);
                                hp.connect(presence);
                                presence.connect(comp);
                                comp.connect(makeup);
                                makeup.connect(limiter);
                                limiter.connect(ctx.destination);
                                source.connect(analyser);

                                audio._nbDsp = {{
                                    ctx,
                                    source,
                                    hp,
                                    presence,
                                    comp,
                                    makeup,
                                    limiter,
                                    analyser,
                                    buf: new Float32Array(analyser.fftSize),
                                    byteBuf: new Uint8Array(analyser.fftSize),
                                    skipTimer: null,
                                    silentFrames: 0,
                                    inSilence: false,
                                }};
                            }}

                            const dsp = audio._nbDsp;
                            if (dsp.ctx.state === 'suspended') {{
                                dsp.ctx.resume().catch(() => {{}});
                            }}

                            if ({vb}) {{
                                dsp.presence.gain.value = 2.5;
                                dsp.comp.threshold.value = -24;
                                dsp.comp.knee.value = 18;
                                dsp.comp.ratio.value = 4;
                                dsp.makeup.gain.value = 1.45;
                            }} else {{
                                dsp.presence.gain.value = 0;
                                dsp.comp.threshold.value = 0;
                                dsp.comp.knee.value = 0;
                                dsp.comp.ratio.value = 1;
                                dsp.makeup.gain.value = 1.0;
                            }}

                            if ({ss} && {playing}) {{
                                try {{
                                    if ('preservesPitch' in audio) audio.preservesPitch = true;
                                    if ('webkitPreservesPitch' in audio) audio.webkitPreservesPitch = true;
                                }} catch (_) {{}}
                                if (!dsp.skipTimer) {{
                                    dsp.skipTimer = setInterval(function() {{
                                        if (!audio.isConnected || audio.paused || audio.ended || audio.readyState < 2) {{
                                            if (dsp.inSilence) {{
                                                dsp.inSilence = false;
                                                dsp.silentFrames = 0;
                                                try {{ audio.playbackRate = audio._nbBasePlaybackRate || 1.0; }} catch (_) {{}}
                                            }}
                                            return;
                                        }}
                                        let sumSq = 0;
                                        const n = dsp.analyser.fftSize;
                                        if (typeof dsp.analyser.getFloatTimeDomainData === 'function') {{
                                            dsp.analyser.getFloatTimeDomainData(dsp.buf);
                                            for (let i = 0; i < n; i++) {{
                                                const v = dsp.buf[i];
                                                sumSq += v * v;
                                            }}
                                        }} else {{
                                            dsp.analyser.getByteTimeDomainData(dsp.byteBuf);
                                            for (let i = 0; i < n; i++) {{
                                                const v = (dsp.byteBuf[i] - 128) / 128.0;
                                                sumSq += v * v;
                                            }}
                                        }}
                                        const rms = Math.sqrt(sumSq / n);
                                        const baseRate = audio._nbBasePlaybackRate || 1.0;
                                        // Hysteresis: enter after 5 consecutive 50ms frames (250ms) < -38 dBFS (~0.0125);
                                        // exit immediately on first frame > -34 dBFS (~0.02).
                                        if (rms < 0.0125) {{
                                            dsp.silentFrames++;
                                            if (!dsp.inSilence && dsp.silentFrames >= 5) {{
                                                dsp.inSilence = true;
                                                const fastRate = Math.min(Math.max(baseRate * 2.2, 2.5), 3.5);
                                                try {{ audio.playbackRate = fastRate; }} catch (_) {{}}
                                            }}
                                        }} else if (rms > 0.02) {{
                                            dsp.silentFrames = 0;
                                            if (dsp.inSilence) {{
                                                dsp.inSilence = false;
                                                try {{ audio.playbackRate = baseRate; }} catch (_) {{}}
                                            }}
                                        }}
                                    }}, 50);
                                }}
                            }} else {{
                                stopSkipLoop(dsp);
                            }}

                            return "active";
                        }} catch (e) {{
                            console.warn('[Audio DSP] Web Audio setup failed:', e);
                            return "unsupported";
                        }}
                    }})();
                    "#,
                    audio_id = audio_id_json,
                    vb = vb_lit,
                    ss = ss_lit,
                    playing = playing_lit,
                    lane = lane_lit,
                    base_speed = base_speed,
                );
                let result = document::eval(&script)
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| "inactive".to_string());
                if dsp_sync_guard.is_stale(stamp) {
                    return;
                }
                match result.as_str() {
                    "active" => music_player::set_audio_dsp_status(AudioDspStatus::WebAudioActive),
                    "cors_restricted" => {
                        music_player::set_audio_dsp_status(AudioDspStatus::CrossOriginRestricted);
                    }
                    "unsupported" => {
                        music_player::set_audio_dsp_status(AudioDspStatus::Unsupported);
                    }
                    "need_dsp_lane" => {
                        if !is_live_stream {
                            let cur = *MUSIC_PLAYER.resolve().current_time().peek();
                            if cur > 0.5 {
                                music_player::set_pending_seek(cur);
                            }
                        }
                        dsp_lane.set(true);
                    }
                    "need_plain_lane" => {
                        if !is_live_stream {
                            let cur = *MUSIC_PLAYER.resolve().current_time().peek();
                            if cur > 0.5 {
                                music_player::set_pending_seek(cur);
                            }
                        }
                        music_player::set_audio_dsp_status(AudioDspStatus::Inactive);
                        dsp_lane.set(false);
                    }
                    "cors_need_plain_lane" => {
                        if !is_live_stream {
                            let cur = *MUSIC_PLAYER.resolve().current_time().peek();
                            if cur > 0.5 {
                                music_player::set_pending_seek(cur);
                            }
                        }
                        music_player::set_audio_dsp_status(AudioDspStatus::CrossOriginRestricted);
                        dsp_lane.set(false);
                    }
                    _ => {
                        music_player::set_audio_dsp_status(AudioDspStatus::Inactive);
                    }
                }
            });
        });

        use_drop(move || {
            let _ = document::eval(
                r#"
                (function() {
                    const audio = document.getElementById("global-music-player-audio");
                    if (audio && audio._nbDsp) {
                        if (audio._nbDsp.skipTimer) clearInterval(audio._nbDsp.skipTimer);
                        try { audio._nbDsp.ctx && audio._nbDsp.ctx.close && audio._nbDsp.ctx.close().catch(() => {}); } catch (_) {}
                        audio._nbDsp = null;
                    }
                })();
                "#,
            );
        });
    }

    // Web/Desktop profile-scoped keyboard shortcuts (ignored inside editable inputs).
    // Push-based `document::eval` loop (zero polling): JS pushes recognized key
    // commands via `dioxus.send(cmd)` and exits cleanly when `use_drop` sends `"stop"`,
    // releasing both Web `globalThis.__channels` and Desktop `Slab` entries.
    #[cfg(not(feature = "mobile_platform"))]
    {
        type KeyEvalSlot = std::rc::Rc<std::cell::RefCell<Option<document::Eval>>>;
        let key_eval_slot: KeyEvalSlot =
            use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None)));
        let key_eval_for_future = key_eval_slot.clone();
        let key_eval_for_effect = key_eval_slot.clone();
        let key_eval_for_drop = key_eval_slot;

        use_future(move || {
            let slot = key_eval_for_future.clone();
            async move {
                let eval = document::eval(
                    r#"
                    (async function() {
                        let active = false;
                        const handler = function(e) {
                            if (!active) return;
                            if (e.defaultPrevented) return;
                            if (e.ctrlKey || e.metaKey || e.altKey) return;
                            const t = e.target;
                            if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable)) return;
                            const activeEl = document.activeElement;
                            const inScopedMedia = function(el) {
                                return !!(el && el.closest && (el.closest('[data-verts-stage]') || el.closest('[data-keyboard-scope="media"]')));
                            };
                            if (inScopedMedia(t) || inScopedMedia(activeEl)) return;
                            const k = e.key;
                            let cmd = null;
                            if (k === ' ') cmd = 'space';
                            else if (k === 'j' || k === 'J') cmd = 'back';
                            else if (k === 'l' || k === 'L') cmd = 'fwd';
                            else if (k === 'ArrowLeft') cmd = e.shiftKey ? 'prev' : 'back';
                            else if (k === 'ArrowRight') cmd = e.shiftKey ? 'next' : 'fwd';
                            else if (k === '[') cmd = 'slower';
                            else if (k === ']') cmd = 'faster';
                            else if (k === 'm' || k === 'M') cmd = 'mute';
                            else if (k === 'b' || k === 'B') cmd = 'boost';
                            if (cmd) {
                                if (cmd === 'space') e.preventDefault();
                                dioxus.send(cmd);
                            }
                        };
                        window.addEventListener('keydown', handler, { passive: false });
                        try {
                            while (true) {
                                const msg = await dioxus.recv();
                                if (msg === 'stop') break;
                                active = !!msg;
                            }
                        } finally {
                            window.removeEventListener('keydown', handler);
                        }
                    })();
                    "#,
                );
                let initial_active =
                    MUSIC_PLAYER.peek().is_visible && MUSIC_PLAYER.peek().current_track.is_some();
                let _ = eval.send(initial_active);
                *slot.borrow_mut() = Some(eval);

                loop {
                    let next_cmd = {
                        let mut eval_opt = *slot.borrow();
                        let Some(ref mut handle) = eval_opt else {
                            break;
                        };
                        handle.recv::<String>().await
                    };
                    let Ok(cmd) = next_cmd else {
                        break;
                    };
                    let track_opt = MUSIC_PLAYER.peek().current_track.clone();
                    let Some(track) = track_opt else { continue };
                    let caps = track.capabilities();
                    match cmd.as_str() {
                        "space" => music_player::toggle_play(),
                        "back" => {
                            if caps.supports_skip_buttons {
                                music_player::skip_backward(caps.skip_back_secs);
                            } else if caps.supports_seek {
                                music_player::skip_backward(10.0);
                            }
                        }
                        "fwd" => {
                            if caps.supports_skip_buttons {
                                music_player::skip_forward(caps.skip_forward_secs);
                            } else if caps.supports_seek {
                                music_player::skip_forward(10.0);
                            }
                        }
                        "prev" => {
                            if !MUSIC_PLAYER.peek().active_markers.is_empty() {
                                music_player::jump_prev_marker();
                            } else {
                                music_player::previous_track();
                            }
                        }
                        "next" => {
                            if !MUSIC_PLAYER.peek().active_markers.is_empty() {
                                music_player::jump_next_marker();
                            } else {
                                music_player::next_track();
                            }
                        }
                        "slower" if caps.supports_variable_speed => {
                            let cur = *MUSIC_PLAYER.resolve().playback_speed().peek();
                            music_player::set_playback_speed((cur - 0.25).clamp(0.5, 3.0));
                        }
                        "faster" if caps.supports_variable_speed => {
                            let cur = *MUSIC_PLAYER.resolve().playback_speed().peek();
                            music_player::set_playback_speed((cur + 0.25).clamp(0.5, 3.0));
                        }
                        "mute" => music_player::toggle_mute(),
                        "boost" if caps.supports_monetization => music_player::show_zap_dialog(),
                        _ => {}
                    }
                }
            }
        });

        use_effect(move || {
            let active = {
                let s = MUSIC_PLAYER.read();
                s.is_visible && s.current_track.is_some()
            };
            if let Some(eval) = *key_eval_for_effect.borrow() {
                let _ = eval.send(active);
            }
        });

        use_drop(move || {
            if let Some(eval) = key_eval_for_drop.borrow_mut().take() {
                let _ = eval.send("stop");
            }
        });
    }

    // Web Media Session `mediaaction` event bridge: handles OS lockscreen,
    // hardware media keys, and browser media controls dispatched by
    // `platform::media_session::setup_action_handlers`.
    #[cfg(feature = "web")]
    {
        #[derive(serde::Deserialize)]
        struct WebMediaAction {
            action: String,
            #[serde(rename = "seekOffset")]
            seek_offset: Option<f64>,
            #[serde(rename = "seekTime")]
            seek_time: Option<f64>,
        }

        type MediaEvalSlot = std::rc::Rc<std::cell::RefCell<Option<document::Eval>>>;
        let media_eval_slot: MediaEvalSlot =
            use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None)));
        let media_eval_for_future = media_eval_slot.clone();
        let media_eval_for_drop = media_eval_slot;

        use_future(move || {
            let slot = media_eval_for_future.clone();
            async move {
                let eval = document::eval(
                    r#"
                    (async function() {
                        const handler = function(e) {
                            const d = e && e.detail;
                            if (!d) return;
                            if (typeof d === 'string') {
                                dioxus.send(JSON.stringify({ action: d }));
                            } else if (typeof d === 'object' && typeof d.action === 'string') {
                                dioxus.send(JSON.stringify(d));
                            }
                        };
                        window.addEventListener('mediaaction', handler);
                        try {
                            while (true) {
                                const msg = await dioxus.recv();
                                if (msg === 'stop') break;
                            }
                        } finally {
                            window.removeEventListener('mediaaction', handler);
                        }
                    })();
                    "#,
                );
                *slot.borrow_mut() = Some(eval);

                loop {
                    let next_raw = {
                        let mut eval_opt = *slot.borrow();
                        let Some(ref mut handle) = eval_opt else {
                            break;
                        };
                        handle.recv::<String>().await
                    };
                    let Ok(raw) = next_raw else {
                        break;
                    };
                    let Ok(evt) = serde_json::from_str::<WebMediaAction>(&raw) else {
                        continue;
                    };
                    let track_opt = MUSIC_PLAYER.peek().current_track.clone();
                    let Some(track) = track_opt else { continue };
                    let caps = track.capabilities();
                    match evt.action.as_str() {
                        "play" => music_player::play_if_paused(),
                        "pause" => music_player::pause_if_playing(),
                        "nexttrack" | "next" => music_player::next_track(),
                        "previoustrack" | "previous" => music_player::previous_track(),
                        "seekbackward" if caps.supports_seek => {
                            let default_secs = if caps.supports_skip_buttons {
                                caps.skip_back_secs
                            } else {
                                15.0
                            };
                            let secs = evt
                                .seek_offset
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .unwrap_or(default_secs);
                            music_player::skip_backward(secs);
                        }
                        "seekforward" if caps.supports_seek => {
                            let default_secs = if caps.supports_skip_buttons {
                                caps.skip_forward_secs
                            } else {
                                30.0
                            };
                            let secs = evt
                                .seek_offset
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .unwrap_or(default_secs);
                            music_player::skip_forward(secs);
                        }
                        "seekto" if caps.supports_seek => {
                            if let Some(pos) = evt.seek_time.filter(|v| v.is_finite() && *v >= 0.0)
                            {
                                let dur = *MUSIC_PLAYER.resolve().duration().peek();
                                let clamped = if dur.is_finite() && dur > 0.0 {
                                    pos.min(dur)
                                } else {
                                    pos
                                };
                                music_player::seek_to(clamped);
                            }
                        }
                        _ => {}
                    }
                }
            }
        });

        use_drop(move || {
            if let Some(eval) = media_eval_for_drop.borrow_mut().take() {
                let _ = eval.send("stop");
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
                    use crate::platform::mpris::MediaEvent;
                    use music_player::{LoopMode, TransportCommand};
                    let command = match event {
                        MediaEvent::Play => Some(TransportCommand::Play),
                        MediaEvent::Pause => Some(TransportCommand::Pause),
                        MediaEvent::Toggle => Some(TransportCommand::Toggle),
                        MediaEvent::Next => {
                            music_player::next_track();
                            None
                        }
                        MediaEvent::Prev => {
                            music_player::previous_track();
                            None
                        }
                        MediaEvent::Seek(offset_us) => {
                            let (can_seek, cur, dur) = {
                                let s = MUSIC_PLAYER.peek();
                                (
                                    s.current_track
                                        .as_ref()
                                        .is_some_and(|t| t.capabilities().supports_seek),
                                    s.current_time,
                                    s.duration,
                                )
                            };
                            if can_seek {
                                let mut target = (cur + offset_us as f64 / 1_000_000.0).max(0.0);
                                if dur.is_finite() && dur > 0.0 {
                                    target = target.min(dur);
                                }
                                music_player::seek_to(target);
                            }
                            None
                        }
                        MediaEvent::SetPosition(pos_us) => {
                            let (can_seek, dur) = {
                                let s = MUSIC_PLAYER.peek();
                                (
                                    s.current_track
                                        .as_ref()
                                        .is_some_and(|t| t.capabilities().supports_seek),
                                    s.duration,
                                )
                            };
                            if can_seek {
                                let mut target = (pos_us as f64 / 1_000_000.0).max(0.0);
                                if dur.is_finite() && dur > 0.0 {
                                    target = target.min(dur);
                                }
                                music_player::seek_to(target);
                            }
                            None
                        }
                        MediaEvent::SetLoopStatus(status) => {
                            let mode = match status.as_str() {
                                "Track" => LoopMode::Track,
                                "Playlist" => LoopMode::Queue,
                                _ => LoopMode::None,
                            };
                            music_player::set_loop_mode(mode);
                            None
                        }
                        MediaEvent::SetShuffle(enabled) => {
                            music_player::set_shuffle_enabled(enabled);
                            None
                        }
                        MediaEvent::SetVolume(vol) => {
                            if vol > 0.0 && MUSIC_PLAYER.peek().is_muted {
                                music_player::toggle_mute();
                            }
                            music_player::set_volume(vol);
                            None
                        }
                        MediaEvent::SetRate(rate) => {
                            let supports_speed = MUSIC_PLAYER
                                .peek()
                                .current_track
                                .as_ref()
                                .is_some_and(|t| t.capabilities().supports_variable_speed);
                            if supports_speed {
                                music_player::set_playback_speed(rate);
                            } else {
                                music_player::sync_mpris_controls();
                            }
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
                let rate = {
                    let cur = store.current_track().peek().clone();
                    let speed = *store.playback_speed().peek();
                    music_player::effective_playback_speed(cur.as_ref(), speed)
                };
                if should_publish_position(is_playing, was_playing, pos, dur, published) {
                    crate::platform::mpris::update_position(pos);
                    crate::platform::media_session::set_position_state(dur, pos, rate).await;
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
            let _lane = *dsp_lane.read();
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
        let last_time = *last_synced_time.peek();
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
        use_future(move || async move {
            loop {
                crate::platform::timer::sleep_ms(250).await;
                if !*MUSIC_PLAYER.resolve().is_playing().peek() || *is_seeking.peek() {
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
    let effective_speed_memo = use_memo(move || {
        let store = MUSIC_PLAYER.resolve();
        let track = store.current_track().cloned();
        let desired = store.playback_speed().cloned();
        music_player::effective_playback_speed(track.as_ref(), desired)
    });
    #[cfg(not(feature = "mobile_platform"))]
    use_effect(move || {
        let speed = effective_speed_memo();
        {
            spawn(async move {
                let audio_id_json = serde_json::to_string(&audio_id)
                    .unwrap_or_else(|_| "\"global-music-player-audio\"".to_string());
                let script = format!(
                    r#"
                    (function() {{
                        let audio = document.getElementById({audio_id});
                        if (audio) {{
                            audio._nbBasePlaybackRate = {speed};
                            if (!audio._nbDsp || !audio._nbDsp.inSilence) {{
                                audio.playbackRate = {speed};
                            }}
                        }}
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
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep_ms(1000).await;
            if *is_seeking.peek() {
                continue;
            }
            // The snapshot JNI must run OFF the main thread: dioxus tasks
            // are polled on the main event-loop thread on mobile, and a
            // synchronous JNI call there stalls event dispatch and wry's
            // global android mutex — the UI freezes while audio keeps
            // playing. Awaiting the handle inside the loop also keeps
            // snapshots ordered.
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
    use_future(move || async move {
        let mut last_hls_error_seq: u64 = 0;
        loop {
            crate::platform::timer::sleep_ms(1500).await;
            let live_now = MUSIC_PLAYER
                .peek()
                .current_track
                .as_ref()
                .is_some_and(|t| t.is_live_stream);
            let result = document::eval(
                r#"
                if (!window.hlsManager) return null;
                return JSON.stringify({
                    nowPlaying: window.hlsManager.nowPlaying || null,
                    lastError: window.hlsManager.lastError || null
                });
                "#,
            )
            .await;
            if let Ok(json_val) = result
                && let Some(json_str) = json_val.as_str()
                && let Ok(payload) = serde_json::from_str::<serde_json::Value>(json_str)
            {
                if live_now
                    && let Some(np_val) = payload.get("nowPlaying")
                    && !np_val.is_null()
                    && let Ok(now_playing) = serde_json::from_value::<NowPlaying>(np_val.clone())
                    && now_playing.has_data()
                {
                    music_player::set_now_playing(Some(now_playing));
                }
                if let Some(err_obj) = payload.get("lastError").and_then(|v| v.as_object()) {
                    let elem_ok = err_obj
                        .get("elementId")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| id == audio_id);
                    let seq = err_obj.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
                    if elem_ok && seq > last_hls_error_seq {
                        last_hls_error_seq = seq;
                        let err_detail = err_obj
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("HLS stream failed");
                        log::warn!("[Radio] Mid-stream fatal HLS error: {err_detail}");
                        if !music_player::try_next_stream() {
                            music_player::set_playback_error(Some(format!(
                                "Stream interrupted: {err_detail}"
                            )));
                        }
                    }
                }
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
                // Automatic safety net: if the dedicated CORS DSP `<audio crossorigin="anonymous">`
                // lane fails on a remote stream (e.g. CDN dropped ACAO on a byte-range hop),
                // mark it CORS-incompatible and seamlessly retry on the plain uncaptured `<audio>`
                // lane before falling through to `try_next_stream()` / playback error.
                if *dsp_lane.peek() {
                    let cur_track = MUSIC_PLAYER.peek().current_track.clone();
                    let cur_url = cur_track
                        .as_ref()
                        .map(|t| t.media_url.clone())
                        .unwrap_or_default();
                    let is_remote =
                        cur_url.starts_with("http://") || cur_url.starts_with("https://");
                    let is_loopback = cur_url.starts_with("http://127.0.0.1")
                        || cur_url.starts_with("http://localhost");
                    if is_remote && !is_loopback {
                        let url_json = serde_json::to_string(&cur_url)
                            .unwrap_or_else(|_| "\"\"".to_string());
                        let _ = document::eval(&format!(
                            r#"
                            (function() {{
                                window.__nbAudioCorsCache = window.__nbAudioCorsCache || new Map();
                                try {{
                                    const parsed = new URL({u}, window.location.href);
                                    window.__nbAudioCorsCache.set(parsed.origin + parsed.pathname, false);
                                }} catch (_) {{
                                    window.__nbAudioCorsCache.set({u}, false);
                                }}
                                const audio = document.getElementById("global-music-player-audio");
                                if (audio && audio._nbDsp) {{
                                    if (audio._nbDsp.skipTimer) clearInterval(audio._nbDsp.skipTimer);
                                    try {{ audio._nbDsp.ctx && audio._nbDsp.ctx.close && audio._nbDsp.ctx.close().catch(() => {{}}); }} catch (_) {{}}
                                    audio._nbDsp = null;
                                }}
                            }})();
                            "#,
                            u = url_json,
                        ));
                        let is_live = cur_track.as_ref().is_some_and(|t| t.is_live_stream);
                        if !is_live {
                            let cur = *MUSIC_PLAYER.resolve().current_time().peek();
                            if cur > 0.5 {
                                music_player::set_pending_seek(cur);
                            }
                        }
                        music_player::set_audio_dsp_status(AudioDspStatus::CrossOriginRestricted);
                        dsp_lane.set(false);
                        return;
                    }
                }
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
                                    let rate = audio.playback_rate();
                                    if !dur.is_nan() && dur > 0.0 {
                                        spawn(async move {
                                            crate::platform::media_session::set_position_state(dur, current_time, rate).await;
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
                                let rate = audio.playback_rate();
                                spawn(async move {
                                    crate::platform::media_session::set_position_state(duration, pos, rate).await;
                                });
                            }
                        }
                },
                onended: move |_| {
                    music_player::next_track();
                },
                onplay: move |_| {
                    music_player::play_if_paused();
                },
            }
        };
    }

    let Some(track) = current_track.as_ref() else {
        return rsx! {};
    };

    rsx! {
        if cfg!(not(feature = "mobile_platform")) {
            {
                #[cfg(not(feature = "mobile_platform"))]
                let lane_key = if *dsp_lane.read() { "audio-dsp" } else { "audio-plain" };
                #[cfg(feature = "mobile_platform")]
                let lane_key = "audio-plain";
                #[cfg(not(feature = "mobile_platform"))]
                let cors_attr = if *dsp_lane.read() { Some("anonymous") } else { None };
                #[cfg(feature = "mobile_platform")]
                let cors_attr: Option<&str> = None;
                rsx! {
                    for lane in [lane_key] {
                        audio {
                            key: "{lane}",
                            id: "{audio_id}",
                            crossorigin: cors_attr,
                            preload: if track.is_live_stream { "none" } else { "metadata" },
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
                                    let rate = audio.playback_rate();
                                    if !dur.is_nan() && dur > 0.0 {
                                        spawn(async move {
                                            crate::platform::media_session::set_position_state(dur, current_time, rate).await;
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
                                let rate = audio.playback_rate();
                                spawn(async move {
                                    crate::platform::media_session::set_position_state(duration, pos, rate).await;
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
                onplay: move |_| {
                    music_player::play_if_paused();
                },
                        onpause: move |_| {
                            music_player::pause_if_playing();
                        },
                        }
                    }
                }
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
        match *store.active_sheet().read() {
            ActivePlayerSheet::SleepTimer => rsx! { sleep_timer_sheet::SleepTimerSheet {} },
            ActivePlayerSheet::AudioControls => rsx! { audio_controls_sheet::AudioControlsSheet {} },
            ActivePlayerSheet::Queue => rsx! { queue_drawer::QueueSheet {} },
            ActivePlayerSheet::ClipMaker => rsx! { clip_maker_sheet::ClipMakerSheet {} },
            ActivePlayerSheet::None
            | ActivePlayerSheet::SpeedPopover
            | ActivePlayerSheet::AlternateEnclosures => rsx! {},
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

    #[test]
    fn format_time_handles_hours_and_edge_values() {
        assert_eq!(super::format_time(f64::NAN), "0:00");
        assert_eq!(super::format_time(-5.0), "0:00");
        assert_eq!(super::format_time(0.0), "0:00");
        assert_eq!(super::format_time(65.0), "1:05");
        assert_eq!(super::format_time(3661.0), "1:01:01");
        assert_eq!(super::format_time(7322.9), "2:02:02");
    }
}
