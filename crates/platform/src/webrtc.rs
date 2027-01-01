//! Cross-platform WebRTC call bridge and native Android call-shell hooks.
//!
//! Keeps heavy WebRTC orchestration out of `main.wasm` by lazily loading
//! `/webrtc-call.js` (`window.__nostrBlueWebRtc`) on Web WASM and injecting
//! the compiled-in script idempotently via `document::eval` on native Desktop
//! WebKitGTK and Android WebView. Every value interpolated into `document::eval`
//! scripts is serialized with `serde_json::to_string`.

use serde::{Deserialize, Serialize};

/// ICE / STUN / TURN server configuration passed into `RTCPeerConnection`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Summary of an audio/video capture or output device from `enumerateDevices()`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDeviceSummary {
    pub device_id: String,
    pub kind: String,
    pub label: String,
}

/// Events queued by `window.__nostrBlueWebRtc` and drained by Rust signaling loops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WebRtcBridgeEvent {
    IceCandidate {
        peer_pubkey: String,
        candidate: String,
        #[serde(default)]
        sdp_mid: Option<String>,
        #[serde(default)]
        sdp_m_line_index: Option<u16>,
    },
    ConnectionState {
        peer_pubkey: String,
        state: String,
    },
    RemoteTrack {
        peer_pubkey: String,
        has_video: bool,
    },
    Quality {
        peer_pubkey: String,
        quality: String,
    },
    RenegotiationNeeded {
        peer_pubkey: String,
        sdp: String,
        sdp_type: String,
    },
    PeerEnded {
        peer_pubkey: String,
    },
    ScreenShareState {
        active: bool,
    },
    Error {
        message: String,
    },
}

fn serialize_js_arg<T: Serialize>(value: &T, label: &str) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| format!("Failed to serialize WebRTC {label}: {e}"))
}

async fn eval_webrtc_call(
    method: &str,
    serialized_args: &[String],
) -> Result<serde_json::Value, String> {
    ensure_webrtc_script_loaded().await?;
    let method_lit = serialize_js_arg(&method, "method")?;
    let args_list = serialized_args.join(", ");
    let script = format!(
        r#"
        try {{
            const api = window.__nostrBlueWebRtc;
            if (!api || typeof api[{method_lit}] !== 'function') {{
                return {{ ok: false, error: 'WebRTC bridge method unavailable: ' + {method_lit} }};
            }}
            const res = await api[{method_lit}]({args_list});
            return res ?? {{ ok: true }};
        }} catch (e) {{
            return {{ ok: false, error: String((e && e.message) || e || 'WebRTC bridge error') }};
        }}
        "#
    );
    let value = dioxus::document::eval(&script)
        .await
        .map_err(|e| format!("WebRTC bridge eval failed ({method}): {e:?}"))?;
    if value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let msg = value
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("WebRTC operation failed");
        return Err(msg.to_string());
    }
    Ok(value)
}

#[cfg(not(feature = "web"))]
const WEBRTC_CALL_INJECT_SCRIPT: &str = concat!(
    "try {\n",
    "  if (window.__nostrBlueWebRtc && window.__nostrBlueWebRtc.__version === 1) {\n",
    "    return { ok: true };\n",
    "  }\n",
    "  if (!window.__nbWebRtcInit) {\n",
    "    const p = (async () => {\n",
    include_str!("../../../public/webrtc-call.js"),
    "\n      return true;\n",
    "    })();\n",
    "    window.__nbWebRtcInit = p;\n",
    "    try {\n",
    "      await p;\n",
    "    } finally {\n",
    "      if (window.__nbWebRtcInit === p) {\n",
    "        window.__nbWebRtcInit = null;\n",
    "      }\n",
    "    }\n",
    "  } else {\n",
    "    await window.__nbWebRtcInit;\n",
    "  }\n",
    "  if (typeof window.__nostrBlueWebRtc === 'undefined') {\n",
    "    return { ok: false, error: 'webrtc-call.js evaluated but window.__nostrBlueWebRtc is unavailable' };\n",
    "  }\n",
    "  return { ok: true };\n",
    "} catch (e) {\n",
    "  return { ok: false, error: String((e && e.message) || e) };\n",
    "}\n",
);

/// Ensure `window.__nostrBlueWebRtc` is initialized in the active browser or
/// WebView.
///
/// - On `web`: dynamically loads `/webrtc-call.js` (zero JS bytes in WASM).
/// - On native (Desktop / Android WebView): injects `public/webrtc-call.js`
///   idempotently via `document::eval` so Desktop does not 404 on `public/`.
pub async fn ensure_webrtc_script_loaded() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        crate::dom::ensure_script_loaded("/webrtc-call.js").await
    }
    #[cfg(not(feature = "web"))]
    {
        let ready = dioxus::document::eval(WEBRTC_CALL_INJECT_SCRIPT)
            .await
            .map_err(|e| format!("Failed to load WebRTC call runtime: {e:?}"))?;
        if ready.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            Ok(())
        } else {
            let msg = ready
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("WebRTC call runtime failed to initialize");
            Err(msg.to_string())
        }
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};

static AUDIO_CAPTURE_INTENT_REFS: AtomicUsize = AtomicUsize::new(0);
static VIDEO_CAPTURE_INTENT_REFS: AtomicUsize = AtomicUsize::new(0);
static DEVICE_INFO_INTENT_REFS: AtomicUsize = AtomicUsize::new(0);

/// Scoped RAII guard signaling an active first-party audio capture request
/// (WebRTC call audio, voice recorder) so Linux Desktop WebKitGTK's
/// `UserMediaPermissionRequest` handler permits only explicitly initiated
/// first-party audio capture and denies ambient/subframe requests (`P2-45`).
pub struct AudioCaptureIntentGuard;

impl AudioCaptureIntentGuard {
    pub fn acquire() -> Self {
        AUDIO_CAPTURE_INTENT_REFS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for AudioCaptureIntentGuard {
    fn drop(&mut self) {
        AUDIO_CAPTURE_INTENT_REFS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Scoped RAII guard signaling an active first-party video/display capture
/// request (WebRTC video call, camera toggle, screen share, live QR scan).
pub struct VideoCaptureIntentGuard;

impl VideoCaptureIntentGuard {
    pub fn acquire() -> Self {
        VIDEO_CAPTURE_INTENT_REFS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for VideoCaptureIntentGuard {
    fn drop(&mut self) {
        VIDEO_CAPTURE_INTENT_REFS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Scoped RAII guard signaling an active first-party `enumerateDevices()` call.
pub struct DeviceInfoIntentGuard;

impl DeviceInfoIntentGuard {
    pub fn acquire() -> Self {
        DEVICE_INFO_INTENT_REFS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for DeviceInfoIntentGuard {
    fn drop(&mut self) {
        DEVICE_INFO_INTENT_REFS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Returns `true` strictly while a first-party Rust flow has actively initiated
/// microphone capture (safe to call from off-runtime GTK callbacks).
pub fn is_audio_capture_allowed() -> bool {
    AUDIO_CAPTURE_INTENT_REFS.load(Ordering::SeqCst) > 0
}

/// Returns `true` strictly while a first-party Rust flow has actively initiated
/// camera or screen-share video capture.
pub fn is_video_capture_allowed() -> bool {
    VIDEO_CAPTURE_INTENT_REFS.load(Ordering::SeqCst) > 0
}

/// Returns `true` strictly while a first-party Rust flow has actively initiated
/// media device enumeration or media capture.
pub fn is_device_info_allowed() -> bool {
    DEVICE_INFO_INTENT_REFS.load(Ordering::SeqCst) > 0
        || AUDIO_CAPTURE_INTENT_REFS.load(Ordering::SeqCst) > 0
        || VIDEO_CAPTURE_INTENT_REFS.load(Ordering::SeqCst) > 0
}

pub async fn start_local_media(
    video: bool,
    audio_device_id: Option<&str>,
    video_device_id: Option<&str>,
) -> Result<(), String> {
    let _audio_guard = AudioCaptureIntentGuard::acquire();
    let _video_guard = video.then(VideoCaptureIntentGuard::acquire);
    let _device_guard = DeviceInfoIntentGuard::acquire();
    let args = [
        serialize_js_arg(&video, "video")?,
        serialize_js_arg(&audio_device_id, "audio_device_id")?,
        serialize_js_arg(&video_device_id, "video_device_id")?,
    ];
    let _ = eval_webrtc_call("startLocalMedia", &args).await?;
    Ok(())
}

pub async fn create_offer(
    peer_pubkey: &str,
    ice_servers: &[IceServerConfig],
    relay_only: bool,
) -> Result<String, String> {
    let args = [
        serialize_js_arg(&peer_pubkey, "peer_pubkey")?,
        serialize_js_arg(&ice_servers, "ice_servers")?,
        serialize_js_arg(&relay_only, "relay_only")?,
    ];
    let val = eval_webrtc_call("createOffer", &args).await?;
    val.get("sdp")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| "createOffer returned no SDP".to_string())
}

pub async fn accept_offer_create_answer(
    peer_pubkey: &str,
    remote_sdp: &str,
    ice_servers: &[IceServerConfig],
    relay_only: bool,
) -> Result<String, String> {
    let args = [
        serialize_js_arg(&peer_pubkey, "peer_pubkey")?,
        serialize_js_arg(&remote_sdp, "remote_sdp")?,
        serialize_js_arg(&ice_servers, "ice_servers")?,
        serialize_js_arg(&relay_only, "relay_only")?,
    ];
    let val = eval_webrtc_call("acceptOfferCreateAnswer", &args).await?;
    val.get("sdp")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| "acceptOfferCreateAnswer returned no SDP".to_string())
}

pub async fn apply_remote_answer(peer_pubkey: &str, remote_sdp: &str) -> Result<(), String> {
    let args = [
        serialize_js_arg(&peer_pubkey, "peer_pubkey")?,
        serialize_js_arg(&remote_sdp, "remote_sdp")?,
    ];
    let _ = eval_webrtc_call("applyRemoteAnswer", &args).await?;
    Ok(())
}

pub async fn apply_renegotiate(
    peer_pubkey: &str,
    remote_sdp: &str,
    sdp_type: &str,
    ice_servers: &[IceServerConfig],
    relay_only: bool,
    polite: bool,
) -> Result<Option<String>, String> {
    let args = [
        serialize_js_arg(&peer_pubkey, "peer_pubkey")?,
        serialize_js_arg(&remote_sdp, "remote_sdp")?,
        serialize_js_arg(&sdp_type, "sdp_type")?,
        serialize_js_arg(&ice_servers, "ice_servers")?,
        serialize_js_arg(&relay_only, "relay_only")?,
        serialize_js_arg(&polite, "polite")?,
    ];
    let val = eval_webrtc_call("applyRenegotiate", &args).await?;
    Ok(val
        .get("answer_sdp")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string))
}

pub async fn rollback_local_description(peer_pubkey: &str) -> Result<(), String> {
    let args = [serialize_js_arg(&peer_pubkey, "peer_pubkey")?];
    let _ = eval_webrtc_call("rollbackLocalDescription", &args).await?;
    Ok(())
}

pub async fn add_remote_ice_candidate(
    peer_pubkey: &str,
    candidate: &str,
    sdp_mid: Option<&str>,
    sdp_m_line_index: Option<u16>,
) -> Result<(), String> {
    let args = [
        serialize_js_arg(&peer_pubkey, "peer_pubkey")?,
        serialize_js_arg(&candidate, "candidate")?,
        serialize_js_arg(&sdp_mid, "sdp_mid")?,
        serialize_js_arg(&sdp_m_line_index, "sdp_m_line_index")?,
    ];
    let _ = eval_webrtc_call("addRemoteIceCandidate", &args).await?;
    Ok(())
}

pub async fn set_audio_muted(muted: bool) -> Result<(), String> {
    let args = [serialize_js_arg(&muted, "muted")?];
    let _ = eval_webrtc_call("setAudioMuted", &args).await?;
    Ok(())
}

pub async fn set_video_enabled(enabled: bool) -> Result<(), String> {
    let _video_guard = enabled.then(VideoCaptureIntentGuard::acquire);
    let args = [serialize_js_arg(&enabled, "enabled")?];
    let _ = eval_webrtc_call("setVideoEnabled", &args).await?;
    Ok(())
}

pub async fn set_screen_share(enabled: bool) -> Result<bool, String> {
    let _video_guard = enabled.then(VideoCaptureIntentGuard::acquire);
    let _audio_guard = enabled.then(AudioCaptureIntentGuard::acquire);
    let args = [serialize_js_arg(&enabled, "enabled")?];
    let val = eval_webrtc_call("setScreenShare", &args).await?;
    Ok(val
        .get("active")
        .and_then(|v| v.as_bool())
        .unwrap_or(enabled))
}

pub async fn switch_media_device(kind: &str, device_id: &str) -> Result<(), String> {
    let _audio_guard = (kind == "audioinput").then(AudioCaptureIntentGuard::acquire);
    let _video_guard = (kind == "videoinput").then(VideoCaptureIntentGuard::acquire);
    let _device_guard = DeviceInfoIntentGuard::acquire();
    let args = [
        serialize_js_arg(&kind, "kind")?,
        serialize_js_arg(&device_id, "device_id")?,
    ];
    let _ = eval_webrtc_call("switchMediaDevice", &args).await?;
    Ok(())
}

pub async fn list_media_devices() -> Result<Vec<MediaDeviceSummary>, String> {
    let _device_guard = DeviceInfoIntentGuard::acquire();
    let val = eval_webrtc_call("listMediaDevices", &[]).await?;
    let Some(raw) = val.get("devices").cloned() else {
        return Ok(Vec::new());
    };
    serde_json::from_value(raw).map_err(|e| format!("Failed to parse media devices: {e}"))
}

pub async fn attach_media_elements(
    local_element_id: &str,
    remote_peer_element_ids: &[(String, String)],
) -> Result<(), String> {
    let args = [
        serialize_js_arg(&local_element_id, "local_element_id")?,
        serialize_js_arg(&remote_peer_element_ids, "remote_peer_element_ids")?,
    ];
    let _ = eval_webrtc_call("attachMediaElements", &args).await?;
    Ok(())
}

pub async fn drain_bridge_events() -> Vec<WebRtcBridgeEvent> {
    let script = r#"
        if (!window.__nostrBlueWebRtc || typeof window.__nostrBlueWebRtc.drainEvents !== 'function') {
            return [];
        }
        return window.__nostrBlueWebRtc.drainEvents();
    "#;
    let Ok(val) = dioxus::document::eval(script).await else {
        return Vec::new();
    };
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match serde_json::from_value::<WebRtcBridgeEvent>(item.clone()) {
            Ok(ev) => out.push(ev),
            Err(e) => {
                log::warn!("Dropped unrecognized WebRTC bridge event: {e}");
            }
        }
    }
    out
}

pub async fn close_peer(peer_pubkey: &str) {
    let Ok(peer_lit) = serialize_js_arg(&peer_pubkey, "peer_pubkey") else {
        return;
    };
    let script = format!(
        "if (window.__nostrBlueWebRtc && typeof window.__nostrBlueWebRtc.closePeer === 'function') {{ window.__nostrBlueWebRtc.closePeer({peer_lit}); }}"
    );
    let _ = dioxus::document::eval(&script).await;
}

pub async fn teardown_all_calls() {
    let script = "if (window.__nostrBlueWebRtc && typeof window.__nostrBlueWebRtc.teardownAll === 'function') { window.__nostrBlueWebRtc.teardownAll(); }";
    let _ = dioxus::document::eval(script).await;
}

// ─── Native Android call shell JNI hooks (no-op on Web & Desktop) ───────

#[cfg(feature = "mobile_platform")]
mod native_call_queue {
    use std::collections::VecDeque;
    use std::sync::{LazyLock, Mutex};

    static ACTIONS: LazyLock<Mutex<VecDeque<(String, String)>>> =
        LazyLock::new(|| Mutex::new(VecDeque::new()));

    pub fn push(action: String, call_id: String) {
        if let Ok(mut q) = ACTIONS.lock() {
            if q.len() >= 32 {
                q.pop_front();
            }
            q.push_back((action, call_id));
        }
    }

    pub fn drain() -> Vec<(String, String)> {
        let mut q = ACTIONS.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }
}

/// Drain any queued Android notification call actions (`("accept" | "decline" | "hangup", call_id)`).
pub fn drain_native_call_actions() -> Vec<(String, String)> {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, read_optional_java_string, with_attached_env};

        let mut actions = native_call_queue::drain();
        if let Ok(Some(json_str)) = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let obj = env
                .call_static_method(cls, "takePendingNativeCallActions", "()Ljava/lang/String;", &[])
                .map_err(|e| jni_err(env, e))?
                .l()
                .map_err(|e| jni_err(env, e))?;
            read_optional_java_string(env, &obj)
        }) && let Ok(parsed) = serde_json::from_str::<Vec<(String, String)>>(&json_str)
        {
            actions.extend(parsed);
        }
        actions
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        Vec::new()
    }
}

#[cfg(feature = "mobile_platform")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyNativeCallAction(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    action: jni::objects::JString,
    call_id: jni::objects::JString,
) {
    if action.is_null() {
        return;
    }
    let Ok(action_str) = env.get_string(&action) else {
        return;
    };
    let action_owned: String = action_str.into();
    let call_id_owned: String = if call_id.is_null() {
        String::new()
    } else {
        env.get_string(&call_id)
            .map(Into::into)
            .unwrap_or_default()
    };
    native_call_queue::push(action_owned, call_id_owned);
}

pub fn notify_native_call_ringing(call_id: &str, caller_name: &str, is_video: bool) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, with_attached_env};
        use jni::objects::JValue;

        let res = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_call_id = env.new_string(call_id).map_err(|e| jni_err(env, e))?;
            let j_caller = env.new_string(caller_name).map_err(|e| jni_err(env, e))?;
            env.call_static_method(
                cls,
                "notifyNativeCallRinging",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Z)V",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_call_id),
                    JValue::Object(&j_caller),
                    JValue::Bool(if is_video { 1 } else { 0 }),
                ],
            )
            .map_err(|e| jni_err(env, e))?;
            Ok(())
        });
        if let Err(e) = res {
            log::debug!("Android notifyNativeCallRinging skipped: {e}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = (call_id, caller_name, is_video);
    }
}

pub fn notify_native_call_connected(call_id: &str, peer_name: &str, is_video: bool) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, with_attached_env};
        use jni::objects::JValue;

        let res = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_call_id = env.new_string(call_id).map_err(|e| jni_err(env, e))?;
            let j_peer = env.new_string(peer_name).map_err(|e| jni_err(env, e))?;
            env.call_static_method(
                cls,
                "notifyNativeCallConnected",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Z)V",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_call_id),
                    JValue::Object(&j_peer),
                    JValue::Bool(if is_video { 1 } else { 0 }),
                ],
            )
            .map_err(|e| jni_err(env, e))?;
            Ok(())
        });
        if let Err(e) = res {
            log::debug!("Android notifyNativeCallConnected skipped: {e}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = (call_id, peer_name, is_video);
    }
}

pub fn notify_native_call_ended() {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{call_static_void_method, main_activity_class, with_attached_env};

        let res = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            call_static_void_method(env, &cls, "notifyNativeCallEnded")
        });
        if let Err(e) = res {
            log::debug!("Android notifyNativeCallEnded skipped: {e}");
        }
    }
}

pub fn set_native_audio_route(route: &str) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{
            call_static_void_method_with_string_arg, main_activity_class, with_attached_env,
        };

        let res = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            call_static_void_method_with_string_arg(env, &cls, "setNativeAudioRoute", route)
        });
        if let Err(e) = res {
            log::debug!("Android setNativeAudioRoute skipped: {e}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = route;
    }
}

pub fn enter_native_call_pip() -> bool {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, with_attached_env};
        use jni::objects::JValue;

        with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            env.call_static_method(
                cls,
                "enterNativeCallPip",
                "(Landroid/content/Context;)Z",
                &[JValue::Object(context)],
            )
            .map_err(|e| jni_err(env, e))?
            .z()
            .map_err(|e| jni_err(env, e))
        })
        .unwrap_or(false)
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ice_server_config_omits_absent_credentials() {
        let cfg = IceServerConfig {
            urls: vec!["turns:turn.example.com:5349".to_string()],
            username: None,
            credential: None,
        };
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("username").is_none());
        assert!(json.get("credential").is_none());
        assert_eq!(json["urls"][0], "turns:turn.example.com:5349");
    }

    #[test]
    fn bridge_events_round_trip_snake_case_tagged_json() {
        let samples = [
            WebRtcBridgeEvent::IceCandidate {
                peer_pubkey: "abcd".to_string(),
                candidate: "candidate:1 1 udp 2122260223 192.0.2.1 54321 typ host".to_string(),
                sdp_mid: Some("0".to_string()),
                sdp_m_line_index: Some(0),
            },
            WebRtcBridgeEvent::ConnectionState {
                peer_pubkey: "abcd".to_string(),
                state: "connected".to_string(),
            },
            WebRtcBridgeEvent::RemoteTrack {
                peer_pubkey: "abcd".to_string(),
                has_video: true,
            },
            WebRtcBridgeEvent::Quality {
                peer_pubkey: "abcd".to_string(),
                quality: "good".to_string(),
            },
            WebRtcBridgeEvent::RenegotiationNeeded {
                peer_pubkey: "abcd".to_string(),
                sdp: "v=0\r\n".to_string(),
                sdp_type: "offer".to_string(),
            },
            WebRtcBridgeEvent::PeerEnded {
                peer_pubkey: "abcd".to_string(),
            },
            WebRtcBridgeEvent::ScreenShareState { active: false },
            WebRtcBridgeEvent::Error {
                message: "permission denied".to_string(),
            },
        ];

        for event in samples {
            let serialized = serde_json::to_string(&event).unwrap();
            let decoded: WebRtcBridgeEvent = serde_json::from_str(&serialized).unwrap();
            assert_eq!(decoded, event);
        }
    }
}
