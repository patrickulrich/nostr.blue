//! Android native audio bridge (JNI, mobile only).
//!
//! Every call goes through the shared JNI bridge (`platform::android_jni`):
//! a local-reference frame per call, no exception left pending behind a
//! failed one, and no null reference reaching `get_string`. The `MainActivity`
//! `@JvmStatic` methods answer with a status string — `"ok"`, or
//! `"error:<message>"`.

use crate::platform::android_jni::{
    call_static_string_method, jni_err, main_activity_class, read_java_string, with_attached_env,
};
use jni::objects::{JClass, JObject, JValue};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AndroidPlaybackSnapshot {
    #[serde(default)]
    pub queue_len: usize,
    #[serde(default)]
    pub current_index: usize,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub is_buffering: bool,
    #[serde(default)]
    pub current_time: f64,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub playback_error: Option<String>,
}

/// What the native player is told about one track.
///
/// The field names are the wire contract with `NativeAudioBridge.parseQueue`
/// (Kotlin), which reads exactly these nine and nothing else. An absent
/// optional is omitted rather than sent as `null`: the Kotlin reader treats a
/// missing key as empty on every Android version, where a JSON `null` depends
/// on how `optString` renders `JSONObject.NULL`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NativeQueueItem {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    pub media_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_art_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u32>,
    #[serde(default)]
    pub is_live_stream: bool,
    #[serde(default)]
    pub is_podcast: bool,
}

/// Attach, open a frame, look up `MainActivity`, and run `f` with the env,
/// the application `Context` and the class.
fn with_activity_class<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce(&mut jni::JNIEnv<'_>, &JObject<'_>, JClass<'_>) -> Result<R, String>,
{
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        f(env, context, class)
    })
}

fn expect_ok(result: String) -> Result<(), String> {
    if let Some(error) = result.strip_prefix("error:") {
        Err(error.to_string())
    } else {
        Ok(())
    }
}

fn expect_ok_string(result: String) -> Result<String, String> {
    expect_ok(result.clone())?;
    Ok(result)
}

fn call_context_only(method_name: &str) -> Result<String, String> {
    with_activity_class(|env, _context, class| {
        call_static_string_method(env, &class, method_name)
    })
}

pub fn set_queue(
    queue: &[NativeQueueItem],
    current_index: usize,
    play_when_ready: bool,
) -> Result<(), String> {
    let queue_json = serde_json::to_string(queue).map_err(|e| e.to_string())?;
    let result = with_activity_class(|env, context, class| {
        let j_queue = env
            .new_string(&queue_json)
            .map_err(|e| jni_err(env, e))?;
        let result = env
            .call_static_method(
                class,
                "setPlaybackQueue",
                "(Landroid/content/Context;Ljava/lang/String;IZ)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_queue),
                    JValue::Int(current_index as i32),
                    JValue::Bool(if play_when_ready { 1 } else { 0 }),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "setPlaybackQueue", &result)
    })?;
    expect_ok(result)
}

pub fn play() -> Result<(), String> {
    expect_ok(call_context_only("playNativeAudio")?)
}

pub fn pause() -> Result<(), String> {
    expect_ok(call_context_only("pauseNativeAudio")?)
}

pub fn next_track() -> Result<(), String> {
    expect_ok(call_context_only("nextNativeTrack")?)
}

pub fn previous_track() -> Result<(), String> {
    expect_ok(call_context_only("previousNativeTrack")?)
}

pub fn stop() -> Result<(), String> {
    expect_ok(call_context_only("stopNativeAudio")?)
}

pub fn clear_queue() -> Result<(), String> {
    expect_ok(call_context_only("clearNativeAudioQueue")?)
}

pub fn set_volume(volume: f64) -> Result<(), String> {
    let result = with_activity_class(|env, context, class| {
        let result = env
            .call_static_method(
                class,
                "setNativeVolume",
                "(Landroid/content/Context;F)Ljava/lang/String;",
                &[JValue::Object(context), JValue::Float(volume as f32)],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "setNativeVolume", &result)
    })?;
    expect_ok(result)
}

pub fn set_playback_speed(speed: f64) -> Result<(), String> {
    let result = with_activity_class(|env, context, class| {
        let result = env
            .call_static_method(
                class,
                "setNativePlaybackSpeed",
                "(Landroid/content/Context;F)Ljava/lang/String;",
                &[JValue::Object(context), JValue::Float(speed as f32)],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "setNativePlaybackSpeed", &result)
    })?;
    expect_ok(result)
}

pub fn seek_to(position_seconds: f64) -> Result<(), String> {
    let result = with_activity_class(|env, context, class| {
        let result = env
            .call_static_method(
                class,
                "seekNativeAudio",
                "(Landroid/content/Context;J)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Long((position_seconds.max(0.0) * 1000.0) as i64),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "seekNativeAudio", &result)
    })?;
    expect_ok(result)
}

pub fn snapshot() -> Result<AndroidPlaybackSnapshot, String> {
    let json = expect_ok_string(call_context_only("getNativePlaybackSnapshot")?)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

pub fn save_browse_cache(key: &str, json: &str) -> Result<(), String> {
    let result = with_activity_class(|env, context, class| {
        let j_key = env.new_string(key).map_err(|e| jni_err(env, e))?;
        let j_json = env.new_string(json).map_err(|e| jni_err(env, e))?;
        let result = env
            .call_static_method(
                class,
                "saveBrowseCache",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_key),
                    JValue::Object(&j_json),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "saveBrowseCache", &result)
    })?;
    expect_ok(result)
}

pub fn save_browse_position(media_id: &str, position_ms: u64) -> Result<(), String> {
    let result = with_activity_class(|env, context, class| {
        let j_id = env
            .new_string(media_id)
            .map_err(|e| jni_err(env, e))?;
        let result = env
            .call_static_method(
                class,
                "saveBrowsePosition",
                "(Landroid/content/Context;Ljava/lang/String;J)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_id),
                    JValue::Long(position_ms as i64),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "saveBrowsePosition", &result)
    })?;
    expect_ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON is read field-by-field by `NativeAudioBridge.parseQueue`:
    /// the nine names must stay as they are, and an absent optional must be
    /// omitted, not sent as `null`.
    #[test]
    fn queue_item_serializes_the_fields_the_kotlin_player_reads() {
        let full = NativeQueueItem {
            id: "id".to_string(),
            title: "Title".to_string(),
            artist: "Artist".to_string(),
            album: Some("Album".to_string()),
            media_url: "https://example/track.mp3".to_string(),
            album_art_url: Some("https://example/art.jpg".to_string()),
            duration: Some(181),
            is_live_stream: false,
            is_podcast: true,
        };
        let json = serde_json::to_value(&full).unwrap();
        // Compared as sets: a JSON object's key order is not part of the
        // contract (and serde_json sorts its keys).
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected = vec![
            "id",
            "title",
            "artist",
            "album",
            "media_url",
            "album_art_url",
            "duration",
            "is_live_stream",
            "is_podcast",
        ];
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert_eq!(json["duration"], 181);
        assert_eq!(json["is_podcast"], true);

        let bare = NativeQueueItem {
            album: None,
            album_art_url: None,
            duration: None,
            ..full
        };
        let json = serde_json::to_value(&bare).unwrap();
        for absent in ["album", "album_art_url", "duration"] {
            assert!(json.get(absent).is_none(), "{absent} must be omitted, not null");
        }
        assert_eq!(json["is_live_stream"], false);
        assert_eq!(json["is_podcast"], true);
    }
}
