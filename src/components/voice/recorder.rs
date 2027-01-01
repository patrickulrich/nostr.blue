//! Cross-platform Voice Recorder with live microphone visualizer and built-in
//! client-side WSOLA Voice Privacy Anonymizer (`Original`, `Deep`, `High`,
//! `Neutral`). Works identically across Web WASM, Linux Desktop (WebKitGTK),
//! and Android WebView via `dioxus::document::eval`.
use super::waveform::VoiceWaveform;
use crate::components::icons::{
    CheckCircleIcon, MicrophoneIcon, PauseIcon, PlayIcon, RefreshIcon, ShieldIcon, TrashIcon,
};
use crate::hooks::use_stale_guard;
use crate::stores::voice_messages_store;
use crate::utils::format::format_bytes;
use base64::Engine as _;
use dioxus::prelude::*;
use serde::Deserialize;

const MAX_DURATION_SECONDS: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoicePrivacyPreset {
    Original,
    Deep,
    High,
    Neutral,
}

impl VoicePrivacyPreset {
    const ALL: &'static [VoicePrivacyPreset] = &[
        VoicePrivacyPreset::Original,
        VoicePrivacyPreset::Deep,
        VoicePrivacyPreset::High,
        VoicePrivacyPreset::Neutral,
    ];

    fn as_js(self) -> &'static str {
        match self {
            VoicePrivacyPreset::Original => "original",
            VoicePrivacyPreset::Deep => "deep",
            VoicePrivacyPreset::High => "high",
            VoicePrivacyPreset::Neutral => "neutral",
        }
    }

    fn label(self) -> &'static str {
        match self {
            VoicePrivacyPreset::Original => "Original",
            VoicePrivacyPreset::Deep => "Deep",
            VoicePrivacyPreset::High => "High",
            VoicePrivacyPreset::Neutral => "Neutral",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RecorderState {
    Idle,
    Recording,
    Processing,
    Ready {
        duration: f64,
        size_bytes: usize,
        mime_type: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Deserialize)]
struct JsStartStop {
    success: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JsRecorderStatus {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    success: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    waveform: Vec<u8>,
    #[serde(default, rename = "mimeType")]
    mime_type: String,
    #[serde(default, rename = "sizeBytes")]
    size_bytes: usize,
    #[serde(default, rename = "previewUrl")]
    preview_url: String,
}

#[derive(Debug, Deserialize)]
struct JsBase64Export {
    success: bool,
    #[serde(default)]
    base64: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    waveform: Vec<u8>,
    #[serde(default, rename = "mimeType")]
    mime_type: String,
    #[serde(default)]
    error: Option<String>,
}

#[cfg(not(feature = "web"))]
const VOICE_RECORDER_INJECT_SCRIPT: &str = concat!(
    "try {\n",
    "  if (window.voiceRecorderManager) {\n",
    "    return { ok: true };\n",
    "  }\n",
    "  if (!window.__nbVoiceRecorderInit) {\n",
    "    const p = (async () => {\n",
    include_str!("../../../public/voice-recorder.js"),
    "\n      if (typeof VoiceRecorderManager !== 'undefined') {\n",
    "        window.VoiceRecorderManager = VoiceRecorderManager;\n",
    "      }\n",
    "      if (!window.voiceRecorderManager && typeof VoiceRecorderManager !== 'undefined') {\n",
    "        window.voiceRecorderManager = new VoiceRecorderManager();\n",
    "      }\n",
    "      return true;\n",
    "    })();\n",
    "    window.__nbVoiceRecorderInit = p;\n",
    "    try {\n",
    "      await p;\n",
    "    } finally {\n",
    "      if (window.__nbVoiceRecorderInit === p) {\n",
    "        window.__nbVoiceRecorderInit = null;\n",
    "      }\n",
    "    }\n",
    "  } else {\n",
    "    await window.__nbVoiceRecorderInit;\n",
    "  }\n",
    "  if (typeof window.voiceRecorderManager === 'undefined') {\n",
    "    return { ok: false, error: 'voice-recorder.js evaluated but window.voiceRecorderManager is unavailable' };\n",
    "  }\n",
    "  return { ok: true };\n",
    "} catch (e) {\n",
    "  return { ok: false, error: String((e && e.message) || e) };\n",
    "}\n",
);

/// Ensure `window.voiceRecorderManager` is loaded in the active browser/WebView.
///
/// - On `web`: dynamically loads `/voice-recorder.js` (zero JS bytes in WASM).
/// - On native (Desktop / Android WebView): injects `public/voice-recorder.js`
///   idempotently via a single-flight IIFE so Desktop does not 404 on `public/`.
async fn ensure_voice_recorder_js() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        crate::platform::dom::ensure_script_loaded("/voice-recorder.js").await
    }
    #[cfg(not(feature = "web"))]
    {
        let ready = document::eval(VOICE_RECORDER_INJECT_SCRIPT)
            .await
            .map_err(|e| format!("Failed to load voice recorder runtime: {e:?}"))?;
        if ready.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            Ok(())
        } else {
            let msg = ready
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Voice recorder runtime failed to initialize");
            Err(msg.to_string())
        }
    }
}

fn js_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

async fn js_cleanup(recorder_id: &str) {
    let id_lit = js_str(recorder_id);
    let script = format!(
        "if (window.voiceRecorderManager) {{ window.voiceRecorderManager.cleanup({id_lit}); }}"
    );
    let _ = document::eval(&script).await;
}

#[component]
pub fn VoiceRecorder(
    on_recording_complete: EventHandler<(Vec<u8>, f64, Vec<u8>, String)>,
) -> Element {
    let recorder_id = use_hook(|| format!("voice-rec-{}", uuid::Uuid::new_v4()));
    let preview_audio_id = use_hook(|| format!("voice-preview-{}", uuid::Uuid::new_v4()));

    let mut state = use_signal(|| RecorderState::Idle);
    let mut current_time = use_signal(|| 0.0f64);
    let mut live_levels = use_signal(|| vec![16u8; 32]);
    let mut preview_url = use_signal(String::new);
    let mut preview_waveform = use_signal(Vec::<u8>::new);
    let mut preview_playing = use_signal(|| false);
    let mut preview_time = use_signal(|| 0.0f64);
    let mut preview_duration = use_signal(|| 0.0f64);
    let mut active_preset = use_signal(|| VoicePrivacyPreset::Original);
    let mut applying_preset = use_signal(|| false);
    let mut exporting = use_signal(|| false);
    let session_guard = use_stale_guard();

    // Lazy preload voice-recorder.js on mount.
    use_effect(move || {
        spawn(async move {
            if let Err(e) = ensure_voice_recorder_js().await {
                log::warn!("Voice recorder preload skipped: {e}");
            }
        });
    });

    // Clean up MediaRecorder tracks and preview Blob URLs safely on unmount.
    let drop_id = recorder_id.clone();
    use_drop(move || {
        let id = drop_id.clone();
        crate::platform::spawn::spawn_forever_catch_unwind("voice_recorder_unmount", async move {
            js_cleanup(&id).await;
        });
    });

    let rec_id_for_stop = recorder_id.clone();
    let stop_recording = use_callback(move |_: ()| {
        if !matches!(*state.peek(), RecorderState::Recording) {
            return;
        }
        let stamp = session_guard.current();
        let rec_id = rec_id_for_stop.clone();
        state.set(RecorderState::Processing);
        spawn(async move {
            let id_lit = js_str(&rec_id);
            let stop_js = format!(
                "return window.voiceRecorderManager ? window.voiceRecorderManager.stopRecording({id_lit}) : {{success:false,error:'Not ready'}};"
            );
            let _ = document::eval(&stop_js).await;

            // Poll until MediaRecorder `onstop` finishes decoding waveform (~50–400 ms).
            for _ in 0..80 {
                crate::platform::timer::sleep_ms(60).await;
                if session_guard.is_stale(stamp) {
                    return;
                }
                let poll_js = format!(
                    "return window.voiceRecorderManager ? window.voiceRecorderManager.getStatus({id_lit}) : {{ready:false}};"
                );
                if let Ok(val) = document::eval(&poll_js).await
                    && let Ok(status) = serde_json::from_value::<JsRecorderStatus>(val)
                    && status.ready
                {
                    if status.success {
                        preview_url.set(status.preview_url);
                        preview_waveform.set(status.waveform);
                        preview_duration.set(status.duration);
                        preview_time.set(0.0);
                        preview_playing.set(false);
                        active_preset.set(VoicePrivacyPreset::Original);
                        state.set(RecorderState::Ready {
                            duration: status.duration,
                            size_bytes: status.size_bytes,
                            mime_type: status.mime_type,
                        });
                    } else {
                        state.set(RecorderState::Error {
                            message: status
                                .error
                                .unwrap_or_else(|| "Recording failed".to_string()),
                        });
                    }
                    return;
                }
            }
            if !session_guard.is_stale(stamp) {
                state.set(RecorderState::Error {
                    message: "Timed out finalizing audio recording".to_string(),
                });
            }
        });
    });

    let rec_id_for_start = recorder_id.clone();
    let start_recording = use_callback(move |_: ()| {
        // Pause any playing music or voice feed item before capturing mic audio.
        if let Some(port) = nostrblue_core::lifecycle::playback_port() {
            port.pause();
        }
        voice_messages_store::pause_voice_message();

        let stamp = session_guard.bump();
        let rec_id = rec_id_for_start.clone();
        current_time.set(0.0);
        preview_playing.set(false);
        preview_time.set(0.0);
        applying_preset.set(false);
        active_preset.set(VoicePrivacyPreset::Original);

        spawn(async move {
            if let Err(e) = ensure_voice_recorder_js().await {
                if !session_guard.is_stale(stamp) {
                    state.set(RecorderState::Error { message: e });
                }
                return;
            }
            let _audio_intent = crate::platform::webrtc::AudioCaptureIntentGuard::acquire();
            let id_lit = js_str(&rec_id);
            let start_js = format!(
                "return await window.voiceRecorderManager.startRecording({id_lit});"
            );
            let res = document::eval(&start_js).await;
            drop(_audio_intent);
            if session_guard.is_stale(stamp) {
                js_cleanup(&rec_id).await;
                return;
            }
            match res
                .ok()
                .and_then(|v| serde_json::from_value::<JsStartStop>(v).ok())
            {
                Some(ok) if ok.success => {
                    state.set(RecorderState::Recording);
                    let started_ms = crate::platform::timestamp::now_millis();
                    // Live 30fps AnalyserNode polling + 60s max cap loop.
                    loop {
                        crate::platform::timer::sleep_ms(50).await;
                        if session_guard.is_stale(stamp)
                            || !matches!(*state.peek(), RecorderState::Recording)
                        {
                            break;
                        }
                        let elapsed =
                            (crate::platform::timestamp::now_millis().saturating_sub(started_ms))
                                as f64
                                / 1000.0;
                        current_time.set(elapsed);
                        if elapsed >= MAX_DURATION_SECONDS {
                            stop_recording.call(());
                            break;
                        }
                        let lvl_js = format!(
                            "return window.voiceRecorderManager ? window.voiceRecorderManager.getLiveLevels({id_lit}, 32) : null;"
                        );
                        if let Ok(val) = document::eval(&lvl_js).await
                            && let Ok(levels) = serde_json::from_value::<Vec<u8>>(val)
                            && !levels.is_empty()
                        {
                            live_levels.set(levels);
                        }
                    }
                }
                Some(err) => {
                    state.set(RecorderState::Error {
                        message: err
                            .error
                            .unwrap_or_else(|| "Microphone permission denied".to_string()),
                    });
                }
                None => {
                    state.set(RecorderState::Error {
                        message: "Could not start microphone recording".to_string(),
                    });
                }
            }
        });
    });

    // Sync preview playback progress while preview is playing (StaleGuard-protected).
    let preview_poll_guard = use_stale_guard();
    let audio_id_poll = preview_audio_id.clone();
    use_effect(move || {
        let playing = *preview_playing.read();
        let poll_stamp = preview_poll_guard.bump();
        if !playing {
            return;
        }
        let aid = audio_id_poll.clone();
        spawn(async move {
            let aid_lit = js_str(&aid);
            while *preview_playing.peek() && !preview_poll_guard.is_stale(poll_stamp) {
                crate::platform::timer::sleep_ms(100).await;
                if preview_poll_guard.is_stale(poll_stamp) || !*preview_playing.peek() {
                    break;
                }
                let js = format!(
                    "const a=document.getElementById({aid_lit});if(!a)return null;return [a.currentTime||0,a.duration||0,a.ended,a.paused];"
                );
                match document::eval(&js).await {
                    Ok(val) if !val.is_null() => {
                        if preview_poll_guard.is_stale(poll_stamp) {
                            break;
                        }
                        if let Some(arr) = val.as_array() {
                            let t = arr.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let d = arr.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let ended = arr.get(2).and_then(|v| v.as_bool()).unwrap_or(false);
                            let paused = arr.get(3).and_then(|v| v.as_bool()).unwrap_or(false);
                            if t.is_finite() {
                                preview_time.set(t);
                            }
                            if d.is_finite() && d > 0.0 {
                                preview_duration.set(d);
                            }
                            if ended || paused {
                                if ended {
                                    preview_time.set(0.0);
                                }
                                preview_playing.set(false);
                                break;
                            }
                        }
                    }
                    _ => {
                        // Audio element unmounted or eval unavailable: stop polling cleanly.
                        if !preview_poll_guard.is_stale(poll_stamp) {
                            preview_playing.set(false);
                        }
                        break;
                    }
                }
            }
        });
    });

    let audio_id_toggle = preview_audio_id.clone();
    let toggle_preview = move |_| {
        let aid = audio_id_toggle.clone();
        let next_play = !*preview_playing.peek();
        if next_play {
            if let Some(port) = nostrblue_core::lifecycle::playback_port() {
                port.pause();
            }
            voice_messages_store::pause_voice_message();
        }
        preview_playing.set(next_play);
        spawn(async move {
            let aid_lit = js_str(&aid);
            let js = if next_play {
                format!(
                    "const a=document.getElementById({aid_lit});if(a){{a.play().catch(()=>{{}});}}"
                )
            } else {
                format!("const a=document.getElementById({aid_lit});if(a){{a.pause();}}")
            };
            let _ = document::eval(&js).await;
        });
    };

    let audio_id_seek = preview_audio_id.clone();
    let handle_preview_seek = use_callback(move |frac: f64| {
        let dur = *preview_duration.peek();
        if dur <= 0.0 {
            return;
        }
        let target = (frac.clamp(0.0, 1.0)) * dur;
        preview_time.set(target);
        let aid = audio_id_seek.clone();
        spawn(async move {
            let aid_lit = js_str(&aid);
            let target_json = serde_json::to_string(&target).unwrap_or_else(|_| "0".to_string());
            let js = format!(
                "const a=document.getElementById({aid_lit});if(a && isFinite(a.duration) && a.duration>0){{a.currentTime={target_json};}}"
            );
            let _ = document::eval(&js).await;
        });
    });

    let rec_id_preset = recorder_id.clone();
    let audio_id_preset = preview_audio_id.clone();
    let apply_privacy_preset = use_callback(move |preset: VoicePrivacyPreset| {
        if *applying_preset.peek() || *active_preset.peek() == preset {
            return;
        }
        let rec_id = rec_id_preset.clone();
        let aid = audio_id_preset.clone();
        let stamp = session_guard.current();
        applying_preset.set(true);
        preview_playing.set(false);
        spawn(async move {
            let aid_lit = js_str(&aid);
            let _ = document::eval(&format!(
                "const a=document.getElementById({aid_lit});if(a){{a.pause();a.currentTime=0;}}"
            ))
            .await;

            let id_lit = js_str(&rec_id);
            let preset_lit = js_str(preset.as_js());
            let js = format!(
                "return await window.voiceRecorderManager.applyPreset({id_lit}, {preset_lit});"
            );
            let res = document::eval(&js).await;
            if session_guard.is_stale(stamp) {
                return;
            }
            if let Ok(val) = res
                && let Ok(status) = serde_json::from_value::<JsRecorderStatus>(val)
                && status.success
            {
                active_preset.set(preset);
                preview_url.set(status.preview_url);
                preview_waveform.set(status.waveform);
                preview_time.set(0.0);
                preview_duration.set(status.duration);
                state.set(RecorderState::Ready {
                    duration: status.duration,
                    size_bytes: status.size_bytes,
                    mime_type: status.mime_type,
                });
            }
            applying_preset.set(false);
        });
    });

    let rec_id_discard = recorder_id.clone();
    let discard_recording = use_callback(move |_: ()| {
        let _ = session_guard.bump();
        let rec_id = rec_id_discard.clone();
        preview_playing.set(false);
        applying_preset.set(false);
        preview_url.set(String::new());
        preview_waveform.set(Vec::new());
        current_time.set(0.0);
        active_preset.set(VoicePrivacyPreset::Original);
        state.set(RecorderState::Idle);
        spawn(async move {
            js_cleanup(&rec_id).await;
        });
    });

    let rec_id_use = recorder_id.clone();
    let use_recording = move |_| {
        if *exporting.peek() || !matches!(*state.peek(), RecorderState::Ready { .. }) {
            return;
        }
        let rec_id = rec_id_use.clone();
        exporting.set(true);
        spawn(async move {
            let id_lit = js_str(&rec_id);
            let js = format!(
                "return window.voiceRecorderManager ? window.voiceRecorderManager.getResultBase64({id_lit}) : {{success:false,error:'Not ready'}};"
            );
            match document::eval(&js)
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<JsBase64Export>(v).ok())
            {
                Some(export) if export.success => {
                    match base64::engine::general_purpose::STANDARD.decode(&export.base64) {
                        Ok(bytes) => {
                            let wf = if export.waveform.is_empty() {
                                vec![25u8; 48]
                            } else {
                                export.waveform
                            };
                            let mime = if export.mime_type.is_empty() {
                                "audio/webm".to_string()
                            } else {
                                export.mime_type
                            };
                            on_recording_complete.call((bytes, export.duration, wf, mime));
                        }
                        Err(e) => {
                            state.set(RecorderState::Error {
                                message: format!("Failed to decode recorded audio: {e}"),
                            });
                        }
                    }
                }
                Some(err) => {
                    state.set(RecorderState::Error {
                        message: err
                            .error
                            .unwrap_or_else(|| "Failed to read recorded audio".to_string()),
                    });
                }
                None => {
                    state.set(RecorderState::Error {
                        message: "Failed to export recorded audio".to_string(),
                    });
                }
            }
            exporting.set(false);
        });
    };

    let elapsed = *current_time.read();
    let remaining = (MAX_DURATION_SECONDS - elapsed).max(0.0);
    let progress_pct = (elapsed / MAX_DURATION_SECONDS * 100.0).clamp(0.0, 100.0);
    let cur_state = state.read().clone();
    let cur_preset = *active_preset.read();
    let cur_preview_url = preview_url.read().clone();
    let p_dur = *preview_duration.read();
    let p_frac = if p_dur > 0.0 {
        (*preview_time.read() / p_dur).clamp(0.0, 1.0)
    } else {
        0.0
    };

    rsx! {
        div { class: "rounded-2xl bg-muted/35 border border-border/70 p-4 sm:p-5 space-y-4",
            match cur_state {
                RecorderState::Idle => rsx! {
                    div { class: "flex flex-col items-center justify-center py-4 space-y-3",
                        button {
                            r#type: "button",
                            class: "w-16 h-16 rounded-full bg-gradient-to-br from-red-500 to-rose-600 hover:opacity-95 text-white flex items-center justify-center shadow-lg shadow-red-500/25 transition active:scale-95 cursor-pointer",
                            aria_label: "Start recording",
                            onclick: move |_| start_recording.call(()),
                            MicrophoneIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "text-center space-y-0.5",
                            p { class: "text-sm font-semibold text-foreground", "Tap to record" }
                            p { class: "text-xs text-muted-foreground", "Up to 60s · Includes on-device voice privacy filter" }
                        }
                    }
                },
                RecorderState::Recording => rsx! {
                    div { class: "space-y-4",
                        div { class: "flex items-center justify-between",
                            div { class: "inline-flex items-center gap-2 text-xs font-bold text-red-500 uppercase tracking-wider",
                                span { class: "w-2.5 h-2.5 rounded-full bg-red-500 animate-pulse" }
                                "Recording"
                            }
                            div { class: "text-sm font-mono font-semibold tabular-nums text-foreground",
                                "{voice_messages_store::format_time(elapsed)} / {voice_messages_store::format_time(MAX_DURATION_SECONDS)}"
                            }
                        }

                        // Live microphone AnalyserNode bar visualizer
                        div { class: "h-16 px-3 rounded-xl bg-card/70 border border-border/60 flex items-center gap-1",
                            for (idx, lvl) in live_levels.read().iter().enumerate() {
                                div {
                                    key: "live-{idx}",
                                    class: "flex-1 rounded-full bg-gradient-to-t from-blue-500 to-sky-400 transition-all duration-75",
                                    style: "height: {(*lvl).clamp(12, 100)}%;",
                                }
                            }
                        }

                        div { class: "w-full h-1.5 bg-muted rounded-full overflow-hidden",
                            div {
                                class: "h-full bg-red-500 transition-all duration-75",
                                style: "width: {progress_pct:.1}%;",
                            }
                        }

                        div { class: "flex items-center justify-between",
                            span { class: "text-xs text-muted-foreground tabular-nums",
                                "{remaining.ceil() as u32}s left"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full bg-foreground text-background text-xs font-bold hover:opacity-90 transition cursor-pointer",
                                aria_label: "Stop recording",
                                onclick: move |_| stop_recording.call(()),
                                span { class: "w-3 h-3 rounded-xs bg-red-500" }
                                "Stop"
                            }
                        }
                    }
                },
                RecorderState::Processing => rsx! {
                    div { class: "py-8 flex flex-col items-center justify-center gap-2.5 text-muted-foreground",
                        span { class: "w-6 h-6 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                        span { class: "text-xs font-medium", "Processing audio waveform..." }
                    }
                },
                RecorderState::Error { message } => rsx! {
                    div { class: "py-4 text-center space-y-3",
                        p { class: "text-sm text-destructive font-medium", "{message}" }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                            onclick: move |_| start_recording.call(()),
                            MicrophoneIcon { class: "w-4 h-4".to_string() }
                            "Try Again"
                        }
                    }
                },
                RecorderState::Ready { duration, size_bytes, mime_type } => rsx! {
                    audio {
                        id: "{preview_audio_id}",
                        src: "{cur_preview_url}",
                        preload: "metadata",
                        style: "display: none;",
                    }

                    // Preview player with scrubbable waveform
                    div { class: "flex items-center gap-3 p-3 rounded-xl bg-card border border-border/70",
                        button {
                            r#type: "button",
                            class: "w-10 h-10 rounded-full bg-blue-500 hover:bg-blue-600 text-white flex items-center justify-center shrink-0 transition cursor-pointer disabled:opacity-50",
                            disabled: *applying_preset.read(),
                            aria_label: if *preview_playing.read() { "Pause preview" } else { "Play preview" },
                            onclick: toggle_preview,
                            if *preview_playing.read() {
                                PauseIcon { class: "w-4 h-4".to_string() }
                            } else {
                                PlayIcon { class: "w-4 h-4 ml-0.5".to_string() }
                            }
                        }
                        div { class: "flex-1 min-w-0 space-y-1",
                            VoiceWaveform {
                                samples: preview_waveform.read().clone(),
                                progress: p_frac,
                                bar_count: 38,
                                active: *preview_playing.read(),
                                on_seek: Some(handle_preview_seek),
                            }
                            div { class: "flex items-center justify-between text-[11px] text-muted-foreground tabular-nums",
                                span { "{voice_messages_store::format_time(*preview_time.read())} / {voice_messages_store::format_time(duration)}" }
                                span { "{format_bytes(size_bytes)} · {mime_type}" }
                            }
                        }
                    }

                    // Client-side WSOLA Voice Privacy Anonymizer controls
                    div { class: "space-y-2 pt-1",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                                ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                "Voice Privacy Filter"
                            }
                            if *applying_preset.read() {
                                span { class: "text-[11px] text-blue-500 font-medium animate-pulse",
                                    "Shifting pitch locally..."
                                }
                            } else if cur_preset != VoicePrivacyPreset::Original {
                                span { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-medium",
                                    "Altered on-device"
                                }
                            }
                        }
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/80 border border-border/60 w-full",
                            for preset in VoicePrivacyPreset::ALL.iter().copied() {
                                {
                                    let active = cur_preset == preset;
                                    rsx! {
                                        button {
                                            key: "vp-{preset.as_js()}",
                                            r#type: "button",
                                            class: if active {
                                                "flex-1 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                            } else {
                                                "flex-1 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50"
                                            },
                                            disabled: *applying_preset.read(),
                                            onclick: move |_| apply_privacy_preset.call(preset),
                                            "{preset.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Action row
                    div { class: "flex flex-wrap items-center justify-between gap-2 pt-1",
                        div { class: "flex items-center gap-1.5",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                                onclick: move |_| start_recording.call(()),
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Re-record"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                onclick: move |_| discard_recording.call(()),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Discard"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                            disabled: *applying_preset.read() || *exporting.read(),
                            onclick: use_recording,
                            CheckCircleIcon { class: "w-4 h-4".to_string() }
                            if *exporting.read() { "Preparing..." } else { "Use Recording" }
                        }
                    }
                },
            }
        }
    }
}
