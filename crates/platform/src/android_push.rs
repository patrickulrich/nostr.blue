//! Cross-platform Android push transport, notification action, and window
//! security (`FLAG_SECURE`) JNI bridge.
//!
//! Strictly enforces `AGENTS.md` Rule 7 flavor isolation:
//! - UnifiedPush registration/endpoint/unregister JNI calls are compiled ONLY
//!   under `#[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]`.
//! - Silent-wake FCM registration/token/rollback JNI calls are compiled ONLY
//!   under `#[cfg(all(feature = "mobile_platform", feature = "play_services"))]`.
//! - Non-Android targets (`web`, `desktop`) compile to lightweight no-ops.

use serde::Deserialize;

/// A pending notification-shade action queued by `NotificationActionReceiver`
/// (`quick_reply` from `RemoteInput` or `mark_read`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AndroidNotificationAction {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub action_type: String,
    #[serde(default)]
    pub channel_type: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub reply_text: Option<String>,
    #[serde(default)]
    pub notification_id: Option<i32>,
    #[serde(default)]
    pub queued_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct RawPendingPushWake {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    payload: Option<String>,
}

/// Parse the JSON array returned by `MainActivity.drainPendingNotificationActionsJson`.
pub fn parse_pending_notification_actions_json(raw: &str) -> Vec<AndroidNotificationAction> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<AndroidNotificationAction>>(trimmed).unwrap_or_default()
}

/// Parse the JSON array returned by `MainActivity.drainPendingPushWakesJson` into
/// raw wake payload strings (or serialized wake entries when no nested payload exists).
pub fn parse_pending_push_wakes_json(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(trimmed) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some(s) = item.as_str() {
            let s = s.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
            continue;
        }
        if let Ok(parsed) = serde_json::from_value::<RawPendingPushWake>(item.clone()) {
            if let Some(payload) = parsed.payload.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                out.push(payload.to_string());
            } else if !parsed.reason.trim().is_empty() {
                out.push(item.to_string());
            }
        }
    }
    out
}

#[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
mod unifiedpush_jni {
    use crate::android_jni;

    pub fn register_transport() -> Result<Option<String>, String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let ep = android_jni::call_static_string_method(env, &cls, "registerPushTransport")?;
            let trimmed = ep.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        })
    }

    pub fn get_stored_endpoint() -> Option<String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let ep = android_jni::call_static_string_method(env, &cls, "getStoredPushEndpoint")?;
            let trimmed = ep.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        })
        .ok()
        .flatten()
    }

    pub fn unregister_transport() -> Result<(), String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            android_jni::call_static_void_method(env, &cls, "unregisterPushTransport")
        })
    }
}

#[cfg(all(feature = "mobile_platform", feature = "play_services"))]
mod fcm_jni {
    use crate::android_jni;

    pub fn register_transport() -> Result<Option<String>, String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let tok = android_jni::call_static_string_method(env, &cls, "registerPushTransport")?;
            let trimmed = tok.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        })
    }

    pub fn get_stored_token() -> Option<String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let tok = android_jni::call_static_string_method(env, &cls, "getStoredPushEndpoint")?;
            let trimmed = tok.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        })
        .ok()
        .flatten()
    }

    pub fn unregister_transport() -> Result<(), String> {
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            android_jni::call_static_void_method(env, &cls, "unregisterPushTransport")
        })
    }
}

/// Trigger flavor-appropriate push transport registration on Android:
/// - FOSS `mobile` (`not(play_services)`): registers default UnifiedPush distributor
///   and returns the normalized endpoint URL if already assigned.
/// - Play Store (`play_services`): enables silent-wake FCM registration and returns
///   the FCM registration token if available.
/// - Web / Desktop: no-op (`Ok(None)`).
pub fn register_android_push_transport() -> Result<Option<String>, String> {
    #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
    {
        unifiedpush_jni::register_transport()
    }
    #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
    {
        fcm_jni::register_transport()
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        Ok(None)
    }
}

/// Read the currently stored Android push endpoint (FOSS UnifiedPush URL) or
/// registration token (Play Store silent-wake FCM).
pub fn get_stored_android_push_endpoint() -> Option<String> {
    #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
    {
        unifiedpush_jni::get_stored_endpoint()
    }
    #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
    {
        fcm_jni::get_stored_token()
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        None
    }
}

/// Unregister the active Android push transport (UnifiedPush unregister on FOSS,
/// race-safe FCM disable + token deletion rollback on Play Store).
pub fn unregister_android_push_transport() -> Result<(), String> {
    #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
    {
        unifiedpush_jni::unregister_transport()
    }
    #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
    {
        fcm_jni::unregister_transport()
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        Ok(())
    }
}

/// Enable or disable periodic + immediate `NotificationCatchUpWorker` scheduling on Android.
pub fn set_android_push_catchup_enabled(enabled: bool) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;

        if let Err(err) = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            env.call_static_method(
                &cls,
                "schedulePushCatchUp",
                "(Landroid/content/Context;Z)V",
                &[JValue::Object(context), JValue::Bool(u8::from(enabled))],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        }) {
            log::debug!("Android schedulePushCatchUp({enabled}) skipped: {err}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = enabled;
    }
}

/// Drain and clear pending silent push wake payloads queued by `NotificationCatchUpWorker`.
pub fn drain_android_pending_push_wakes() -> Vec<String> {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        match android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            android_jni::call_static_string_method(env, &cls, "drainPendingPushWakesJson")
        }) {
            Ok(raw) => parse_pending_push_wakes_json(&raw),
            Err(err) => {
                log::debug!("Android drainPendingPushWakesJson skipped: {err}");
                Vec::new()
            }
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        Vec::new()
    }
}

/// Drain and clear pending notification-shade actions (`quick_reply`, `mark_read`)
/// queued by `NotificationActionReceiver`.
pub fn drain_android_pending_notification_actions() -> Vec<AndroidNotificationAction> {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        match android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            android_jni::call_static_string_method(env, &cls, "drainPendingNotificationActionsJson")
        }) {
            Ok(raw) => parse_pending_notification_actions_json(&raw),
            Err(err) => {
                log::debug!("Android drainPendingNotificationActionsJson skipped: {err}");
                Vec::new()
            }
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        Vec::new()
    }
}

/// Report the result of publishing a notification-shade `RemoteInput` quick-reply
/// back to Android so `NotificationActionReceiver` finishes its `goAsync()` handle
/// and transitions the notification to `"Sent"` or `"Failed"` (with Retry).
pub fn notify_android_quick_reply_result(
    action_id: &str,
    conversation_key: &str,
    success: bool,
    error: Option<&str>,
) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::{JObject, JValue};

        if let Err(err) = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let j_action = env
                .new_string(action_id)
                .map_err(|e| android_jni::jni_err(env, e))?;
            let j_convo = env
                .new_string(conversation_key)
                .map_err(|e| android_jni::jni_err(env, e))?;
            let j_err: JObject = match error {
                Some(msg) if !msg.trim().is_empty() => env
                    .new_string(msg.trim())
                    .map_err(|e| android_jni::jni_err(env, e))?
                    .into(),
                _ => JObject::null(),
            };
            env.call_static_method(
                &cls,
                "notifyQuickReplyResult",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;ZLjava/lang/String;)V",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_action),
                    JValue::Object(&j_convo),
                    JValue::Bool(u8::from(success)),
                    JValue::Object(&j_err),
                ],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        }) {
            log::debug!("Android notifyQuickReplyResult skipped: {err}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = (action_id, conversation_key, success, error);
    }
}

/// Read the monotonic Android pending notification/wake counter so the active
/// Rust runtime can cheaply detect new shade actions or wakes without polling JSON.
pub fn pending_android_notification_signal_version() -> u64 {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            let v = env
                .call_static_method(&cls, "getPendingNotificationSignalVersion", "()J", &[])
                .map_err(|e| android_jni::jni_err(env, e))?
                .j()
                .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(v.max(0) as u64)
        })
        .unwrap_or(0)
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        0
    }
}

/// Toggle Android `WindowManager.LayoutParams.FLAG_SECURE` on the active window
/// (e.g. while viewing encrypted Close Friends stories). No-op on non-Android.
pub fn set_android_secure_screen(enabled: bool) {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;

        if let Err(err) = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::main_activity_class(env, context)?;
            env.call_static_method(
                &cls,
                "setSecureScreen",
                "(Z)V",
                &[JValue::Bool(u8::from(enabled))],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        }) {
            log::debug!("Android setSecureScreen({enabled}) skipped: {err}");
        }
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = enabled;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pending_notification_actions_handles_quick_reply_and_mark_read() {
        let raw = r#"[
            {"id":"a1","type":"quick_reply","channel_type":"dm","conversation_id":"deadbeef","reply_text":"hello","notification_id":20001,"queued_at_ms":1234},
            {"id":"a2","type":"mark_read","channel_type":"marmot","conversation_id":"cafe01","event_id":"ev99","queued_at_ms":1235}
        ]"#;
        let actions = parse_pending_notification_actions_json(raw);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].id, "a1");
        assert_eq!(actions[0].action_type, "quick_reply");
        assert_eq!(actions[0].reply_text.as_deref(), Some("hello"));
        assert_eq!(actions[1].action_type, "mark_read");
        assert_eq!(actions[1].channel_type, "marmot");
        assert_eq!(actions[1].event_id.as_deref(), Some("ev99"));
        assert!(parse_pending_notification_actions_json("[]").is_empty());
        assert!(parse_pending_notification_actions_json("not-json").is_empty());
    }

    #[test]
    fn parse_pending_push_wakes_extracts_payloads_and_fallback_entries() {
        let raw = r#"[
            {"id":"w1","reason":"unifiedpush_wake","payload":"{\"kind\":1059}","received_at_ms":1000},
            {"id":"w2","reason":"fcm_silent_wake","received_at_ms":1001}
        ]"#;
        let wakes = parse_pending_push_wakes_json(raw);
        assert_eq!(wakes.len(), 2);
        assert_eq!(wakes[0], r#"{"kind":1059}"#);
        assert!(wakes[1].contains("fcm_silent_wake"));
    }
}
