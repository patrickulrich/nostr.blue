//! Nest foreground service & notification bridge (JNI, Android).
//!
//! Calls go through the shared JNI bridge (`platform::android_jni`): a
//! local-reference frame per call, no exception left pending behind a failed
//! one, and no null reference reaching `get_string`.

use crate::platform::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg, main_activity_class,
    with_attached_env,
};

/// Call a `MainActivity` method that answers with a status string.
fn call_nest_method(method: &str, arg: Option<&str>) -> Result<String, String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        match arg {
            None => call_static_string_method(env, &class, method),
            Some(arg) => call_static_string_method_with_string_arg(env, &class, method, arg),
        }
    })
}

fn expect_ok(result: String) -> Result<(), String> {
    if let Some(error) = result.strip_prefix("error:") {
        Err(error.to_string())
    } else {
        Ok(())
    }
}

pub fn start_nest_notification(title: &str) -> Result<(), String> {
    expect_ok(call_nest_method("startNestNotification", Some(title))?)
}

/// Start or update `NestForegroundService` with the active room title, deep-link
/// `naddr`, and microphone publishing / mute state (upgrades to
/// `FOREGROUND_SERVICE_TYPE_MICROPHONE | MEDIA_PLAYBACK` when publishing).
pub fn update_nest_notification(
    title: &str,
    naddr: &str,
    publishing: bool,
    muted: bool,
) -> Result<(), String> {
    let payload = serde_json::json!({
        "title": title,
        "naddr": naddr,
        "publishing": publishing,
        "muted": muted,
    })
    .to_string();
    expect_ok(call_nest_method("startNestNotification", Some(&payload))?)
}

pub fn stop_nest_notification() -> Result<(), String> {
    expect_ok(call_nest_method("stopNestNotification", None)?)
}
