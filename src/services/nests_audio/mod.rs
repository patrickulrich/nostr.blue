#![allow(dead_code)]
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

pub use nostrblue_nests_audio::{AudioCapabilities, AudioDeviceInfo, ConnectionState};

#[cfg(feature = "native_audio")]
use nostrblue_nests_audio::native;

#[cfg(all(target_os = "android", feature = "mobile_platform"))]
pub mod android;

pub mod admin;
pub mod reconnect;
pub mod room;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AuthResponse {
    #[serde(alias = "token")]
    jwt: String,
}

#[cfg(not(feature = "native_audio"))]
async fn ensure_nest_audio_js() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        crate::platform::dom::ensure_script_loaded("/moq-nest.js").await?;
    }
    #[cfg(feature = "mobile_platform")]
    {
        let script = r#"
            return (async () => {
                if (typeof window.nestAudioManager !== 'undefined') return true;
                window.__nbScripts = window.__nbScripts || new Map();
                let p = window.__nbScripts.get('/moq-nest.js');
                if (!p) {
                    p = new Promise((resolve, reject) => {
                        const s = document.createElement('script');
                        s.src = '/moq-nest.js';
                        s.async = true;
                        s.onload = () => resolve(true);
                        s.onerror = () => {
                            window.__nbScripts.delete('/moq-nest.js');
                            s.remove();
                            reject(new Error('Failed to load /moq-nest.js'));
                        };
                        (document.head || document.documentElement).appendChild(s);
                    });
                    window.__nbScripts.set('/moq-nest.js', p);
                }
                await p;
                return typeof window.nestAudioManager !== 'undefined';
            })();
        "#;
        let ready = document::eval(script)
            .await
            .map_err(|e| format!("Failed to load moq-nest.js: {}", e))?;
        if !ready.as_bool().unwrap_or(false) {
            return Err("moq-nest.js loaded but window.nestAudioManager is unavailable".to_string());
        }
    }
    Ok(())
}

#[cfg(not(feature = "native_audio"))]
async fn eval_nest_js(expr: &str, error_context: &str) -> Result<(), String> {
    ensure_nest_audio_js().await?;
    let result = document::eval(expr)
        .await
        .map_err(|e| format!("JS eval error: {}", e))?;
    let obj = result.as_object().ok_or("Invalid JS return")?;
    if obj
        .get("type")
        .and_then(|v| v.as_str())
        .map(|s| s == "success")
        .unwrap_or(false)
    {
        Ok(())
    } else {
        Err(obj
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or(error_context)
            .to_string())
    }
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_init(publisher_id: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.init({pid});"),
        "Unknown init error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_connect(
    publisher_id: &str,
    auth_url: &str,
    relay_url: &str,
    namespace: &str,
    jwt: &str,
    my_pubkey: &str,
) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let aurl = serde_json::to_string(auth_url).map_err(|e| e.to_string())?;
    let rurl = serde_json::to_string(relay_url).map_err(|e| e.to_string())?;
    let ns = serde_json::to_string(namespace).map_err(|e| e.to_string())?;
    let j = serde_json::to_string(jwt).map_err(|e| e.to_string())?;
    let mpk = serde_json::to_string(my_pubkey).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.connect({pid}, {aurl}, {rurl}, {ns}, {j}, {mpk});"),
        "Unknown connect error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_publish_audio(publisher_id: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.publishAudio({pid});"),
        "Unknown publish error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_subscribe_audio(publisher_id: &str, participant_pubkey: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let ppk = serde_json::to_string(participant_pubkey).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.subscribeAudio({pid}, {ppk});"),
        "Unknown subscribe error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_unsubscribe_audio(publisher_id: &str, participant_pubkey: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let ppk = serde_json::to_string(participant_pubkey).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.unsubscribeAudio({pid}, {ppk});"),
        "Unknown unsubscribe error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_mute(publisher_id: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.mute({pid});"),
        "Unknown mute error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_unmute(publisher_id: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.unmute({pid});"),
        "Unknown unmute error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_disconnect(publisher_id: &str) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!("return window.nestAudioManager.disconnect({pid});"),
        "Unknown disconnect error",
    )
    .await
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_connection_state(publisher_id: &str) -> ConnectionState {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(e) => return ConnectionState::Error(e.to_string()),
    };
    let result = document::eval(&format!(
        "return window.nestAudioManager ? window.nestAudioManager.getConnectionState({pid}) : 'disconnected';"
    ))
    .await;
    match result {
        Ok(val) => match val.as_str() {
            Some("connecting") => ConnectionState::Connecting,
            Some("authenticating") => ConnectionState::Authenticating,
            Some("connected") => ConnectionState::Connected,
            Some("publishing") => ConnectionState::Publishing,
            Some(s) if s.starts_with("error") => {
                ConnectionState::Error(s.to_string())
            }
            _ => ConnectionState::Disconnected,
        },
        Err(e) => ConnectionState::Error(e.to_string()),
    }
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_participant_tracks(publisher_id: &str) -> Vec<String> {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("Failed to serialize publisher_id: {}", e);
            return Vec::new();
        }
    };
    let result = document::eval(&format!(
        "return JSON.stringify(window.nestAudioManager ? window.nestAudioManager.getParticipantTracks({pid}) : []);"
    ))
    .await;
    match result {
        Ok(val) => val
            .as_str()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .unwrap_or_default(),
        Err(e) => {
            log::warn!("Failed to get participant tracks: {}", e);
            Vec::new()
        }
    }
}

pub async fn authenticate_with_nest(
    auth_url: &str,
    namespace: &str,
    publish: bool,
) -> Result<String, String> {
    use crate::platform::http::http_client;
    use crate::utils::nips::nip98::{create_auth_header, AuthResult};
    use nostr::nips::nip98;
    use sha2::Digest;

    let full_url = format!("{}/auth", auth_url.trim_end_matches('/'));
    if !nostrblue_protocol::validation::is_public_media_url(&full_url) {
        return Err("Refusing to send NIP-98 auth to non-public or non-HTTPS Nest auth_url".to_string());
    }

    let body = serde_json::json!({
        "namespace": namespace,
        "publish": publish
    }).to_string();
    let body_bytes = body.as_bytes();
    let payload_hash = nostr::nips::nip98::Sha256Hash::from_byte_array(
        sha2::Sha256::digest(body_bytes).into(),
    );

    let auth: AuthResult =
        create_auth_header(&full_url, nip98::HttpMethod::POST, Some(payload_hash)).await?;

    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .post(&auth.signed_url)
        .header("Authorization", &auth.header)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Auth request failed: {}", e))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("Auth failed {}: {}", status, body));
    }

    let auth_resp: AuthResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse auth response: {}", e))?;

    Ok(auth_resp.jwt)
}

#[cfg(feature = "native_audio")]
fn get_bridge(publisher_id: &str) -> native::NativeBridge {
    native::bridge_or_create(publisher_id)
}

/// Forget the bridge for `publisher_id` (after a disconnect).
#[cfg(feature = "native_audio")]
fn remove_bridge(publisher_id: &str) {
    native::remove_bridge(publisher_id);
}

#[cfg(feature = "native_audio")]
pub async fn js_init(_publisher_id: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(feature = "native_audio")]
pub async fn js_connect(
    publisher_id: &str,
    _auth_url: &str,
    relay_url: &str,
    namespace: &str,
    jwt: &str,
    my_pubkey: &str,
) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.connect(relay_url, namespace, jwt, my_pubkey).await
}

#[cfg(feature = "native_audio")]
pub async fn js_publish_audio(publisher_id: &str) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.start_publishing().await
}

#[cfg(feature = "native_audio")]
pub async fn js_subscribe_audio(
    publisher_id: &str,
    participant_pubkey: &str,
) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.subscribe(participant_pubkey).await
}

#[cfg(feature = "native_audio")]
pub async fn js_unsubscribe_audio(
    publisher_id: &str,
    participant_pubkey: &str,
) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.unsubscribe(participant_pubkey).await
}

#[cfg(feature = "native_audio")]
pub async fn js_mute(publisher_id: &str) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.set_muted(true).await
}

#[cfg(feature = "native_audio")]
pub async fn js_unmute(publisher_id: &str) -> Result<(), String> {
    let bridge = get_bridge(publisher_id);
    bridge.set_muted(false).await
}

#[cfg(feature = "native_audio")]
pub async fn js_disconnect(publisher_id: &str) -> Result<(), String> {
    if let Some(bridge) = native::bridge_or_none(publisher_id) {
        let result = bridge.disconnect().await;
        remove_bridge(publisher_id);
        result
    } else {
        Ok(())
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_get_connection_state(publisher_id: &str) -> ConnectionState {
    // Read-only poll: never creates a bridge (creating one spawns an engine).
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.connection_state())
        .unwrap_or(ConnectionState::Disconnected)
}

#[cfg(feature = "native_audio")]
pub async fn js_get_participant_tracks(publisher_id: &str) -> Vec<String> {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.participant_tracks())
        .unwrap_or_default()
}

/// Read the local microphone peak level (0.0–1.0) for Phase 1.5 speaking
/// detection. On native (desktop), reads from the encoding thread's shared
/// AtomicU32. On web/mobile, calls `moq-nest.js`'s `getMicLevel`.
#[cfg(feature = "native_audio")]
pub async fn js_get_mic_level(publisher_id: &str) -> f32 {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.get_mic_level())
        .unwrap_or(0.0)
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_mic_level(publisher_id: &str) -> f32 {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(_) => return 0.0,
    };
    let result = document::eval(&format!(
        "return window.nestAudioManager ? window.nestAudioManager.getMicLevel({pid}) : 0.0;"
    ))
    .await;
    match result {
        Ok(val) => val.as_f64().unwrap_or(0.0) as f32,
        Err(_) => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Phase 4.1: MoQ ANNOUNCE-based participant discovery.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "native_audio"))]
pub async fn js_poll_announced_participants(publisher_id: &str) -> Vec<String> {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    let result = document::eval(&format!(
        "return JSON.stringify(window.nestAudioManager && window.nestAudioManager.pollAnnouncedParticipants ? window.nestAudioManager.pollAnnouncedParticipants({pid}) : []);"
    ))
    .await;
    match result {
        Ok(val) => val
            .as_str()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_poll_announced_participants(publisher_id: &str) -> Vec<String> {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.poll_announced_participants())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Phase 3.2: Per-speaker volume (local hush), master volume, deafen, devices.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "native_audio"))]
pub async fn js_set_volume(
    publisher_id: &str,
    participant_pubkey: &str,
    volume: f32,
) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let ppk = serde_json::to_string(participant_pubkey).map_err(|e| e.to_string())?;
    let vol = if volume.is_finite() { volume.clamp(0.0, 2.0) } else { 1.0 };
    eval_nest_js(
        &format!(
            "return window.nestAudioManager && window.nestAudioManager.setVolume ? window.nestAudioManager.setVolume({pid}, {ppk}, {vol}) : {{ type: 'error', error: 'Audio manager not loaded' }};"
        ),
        "Unknown setVolume error",
    )
    .await
}

#[cfg(feature = "native_audio")]
pub async fn js_set_volume(
    publisher_id: &str,
    participant_pubkey: &str,
    volume: f32,
) -> Result<(), String> {
    if let Some(bridge) = native::bridge_or_none(publisher_id) {
        bridge.set_participant_volume(participant_pubkey, volume);
    }
    Ok(())
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_set_master_volume(publisher_id: &str, volume: f32) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let vol = if volume.is_finite() { volume.clamp(0.0, 1.5) } else { 1.0 };
    eval_nest_js(
        &format!(
            "return window.nestAudioManager && window.nestAudioManager.setMasterVolume ? window.nestAudioManager.setMasterVolume({pid}, {vol}) : {{ type: 'success' }};"
        ),
        "Unknown setMasterVolume error",
    )
    .await
}

#[cfg(feature = "native_audio")]
pub async fn js_set_master_volume(publisher_id: &str, volume: f32) -> Result<(), String> {
    if let Some(bridge) = native::bridge_or_none(publisher_id) {
        bridge.set_master_volume(volume);
    }
    Ok(())
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_set_deafened(publisher_id: &str, deafened: bool) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let flag = if deafened { "true" } else { "false" };
    eval_nest_js(
        &format!(
            "return window.nestAudioManager && window.nestAudioManager.setDeafened ? window.nestAudioManager.setDeafened({pid}, {flag}) : {{ type: 'success' }};"
        ),
        "Unknown setDeafened error",
    )
    .await
}

#[cfg(feature = "native_audio")]
pub async fn js_set_deafened(publisher_id: &str, deafened: bool) -> Result<(), String> {
    if let Some(bridge) = native::bridge_or_none(publisher_id) {
        bridge.set_deafened(deafened);
    }
    Ok(())
}

#[cfg(not(feature = "native_audio"))]
#[derive(Deserialize)]
struct JsAudioDevice {
    #[serde(rename = "deviceId", alias = "device_id")]
    device_id: String,
    label: String,
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_list_input_devices() -> Vec<AudioDeviceInfo> {
    if ensure_nest_audio_js().await.is_err() {
        return Vec::new();
    }
    let result = document::eval(
        "return (async () => { if (!window.nestAudioManager || !window.nestAudioManager.listAudioInputDevices) return '[]'; const list = await window.nestAudioManager.listAudioInputDevices(); return JSON.stringify(list || []); })();",
    )
    .await;
    match result {
        Ok(val) => val
            .as_str()
            .and_then(|s| serde_json::from_str::<Vec<JsAudioDevice>>(s).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|d| AudioDeviceInfo {
                device_id: d.device_id,
                label: d.label,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_list_input_devices() -> Vec<AudioDeviceInfo> {
    native::list_input_devices()
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_set_input_device(
    publisher_id: &str,
    device_id: Option<&str>,
) -> Result<(), String> {
    let pid = serde_json::to_string(publisher_id).map_err(|e| e.to_string())?;
    let dev = serde_json::to_string(&device_id).map_err(|e| e.to_string())?;
    eval_nest_js(
        &format!(
            "return window.nestAudioManager && window.nestAudioManager.setInputDevice ? window.nestAudioManager.setInputDevice({pid}, {dev}) : {{ type: 'success' }};"
        ),
        "Unknown setInputDevice error",
    )
    .await
}

#[cfg(feature = "native_audio")]
pub async fn js_set_input_device(
    publisher_id: &str,
    device_id: Option<&str>,
) -> Result<(), String> {
    if let Some(bridge) = native::bridge_or_none(publisher_id) {
        bridge.set_input_device(device_id).await?;
    }
    Ok(())
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_last_frame_ms(publisher_id: &str, participant_pubkey: &str) -> f64 {
    let (Ok(pid), Ok(ppk)) = (
        serde_json::to_string(publisher_id),
        serde_json::to_string(participant_pubkey),
    ) else {
        return 0.0;
    };
    let result = document::eval(&format!(
        "return window.nestAudioManager && window.nestAudioManager.getLastFrameMs ? window.nestAudioManager.getLastFrameMs({pid}, {ppk}) : 0;"
    ))
    .await;
    match result {
        Ok(val) => val.as_f64().unwrap_or(0.0),
        Err(_) => 0.0,
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_get_last_frame_ms(publisher_id: &str, participant_pubkey: &str) -> f64 {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.get_last_frame_ms(participant_pubkey))
        .unwrap_or(0.0)
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_all_last_frame_ms(publisher_id: &str) -> std::collections::HashMap<String, f64> {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(_) => return std::collections::HashMap::new(),
    };
    let result = document::eval(&format!(
        "return JSON.stringify(window.nestAudioManager && window.nestAudioManager.getAllLastFrameMs ? window.nestAudioManager.getAllLastFrameMs({pid}) : {{}});"
    ))
    .await;
    match result {
        Ok(val) => val
            .as_str()
            .and_then(|s| serde_json::from_str::<std::collections::HashMap<String, f64>>(s).ok())
            .unwrap_or_default(),
        Err(_) => std::collections::HashMap::new(),
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_get_all_last_frame_ms(publisher_id: &str) -> std::collections::HashMap<String, f64> {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.get_all_last_frame_ms())
        .unwrap_or_default()
}

#[cfg(not(feature = "native_audio"))]
pub async fn js_check_audio_capabilities() -> AudioCapabilities {
    let result = document::eval(
        "return JSON.stringify({ can_listen: typeof window.AudioDecoder === 'function', can_speak: typeof window.AudioEncoder === 'function' && !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia) });",
    )
    .await;
    match result {
        Ok(val) => {
            #[derive(Deserialize)]
            struct JsCaps {
                can_listen: bool,
                can_speak: bool,
            }
            val.as_str()
                .and_then(|s| serde_json::from_str::<JsCaps>(s).ok())
                .map(|c| AudioCapabilities {
                    can_listen: c.can_listen,
                    can_speak: c.can_speak,
                })
                .unwrap_or_default()
        }
        Err(_) => AudioCapabilities::default(),
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_check_audio_capabilities() -> AudioCapabilities {
    AudioCapabilities::default()
}

// ---------------------------------------------------------------------------
// Phase 3.7: Remote speaking detection (batch per-participant levels).
// ---------------------------------------------------------------------------

#[cfg(not(feature = "native_audio"))]
pub async fn js_get_all_participant_levels(
    publisher_id: &str,
) -> std::collections::HashMap<String, f32> {
    let pid = match serde_json::to_string(publisher_id) {
        Ok(p) => p,
        Err(_) => return std::collections::HashMap::new(),
    };
    let result = document::eval(&format!(
        "return JSON.stringify(window.nestAudioManager && window.nestAudioManager.getAllParticipantLevels ? window.nestAudioManager.getAllParticipantLevels({pid}) : {{}});"
    ))
    .await;
    match result {
        Ok(val) => val
            .as_str()
            .and_then(|s| serde_json::from_str::<std::collections::HashMap<String, f32>>(s).ok())
            .unwrap_or_default(),
        Err(_) => std::collections::HashMap::new(),
    }
}

#[cfg(feature = "native_audio")]
pub async fn js_get_all_participant_levels(
    publisher_id: &str,
) -> std::collections::HashMap<String, f32> {
    native::bridge_or_none(publisher_id)
        .map(|bridge| bridge.get_all_participant_levels())
        .unwrap_or_default()
}
