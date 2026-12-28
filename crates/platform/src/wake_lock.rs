//! Cross-platform screen wake lock abstraction.
//!
//! - **Web (`feature = "web"`)**: Uses the Screen Wake Lock API (`navigator.wakeLock`),
//!   re-acquiring automatically on `visibilitychange` while active and releasing cleanly
//!   in [`release_sync`] (safe to call from `use_drop`).
//! - **Android (`feature = "mobile_platform"`)**: Pure AOSP `WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON`
//!   via `MainActivity.setKeepScreenOn` (zero GMS; shared across `mobile` and `playstore`).
//! - **Desktop (`feature = "desktop"`)**: Reports unsupported cleanly so UI hides/disables
//!   the toggle instead of pretending to work.

/// Whether keeping the screen awake is supported on the current platform/browser.
pub async fn is_supported() -> bool {
    #[cfg(feature = "web")]
    {
        match dioxus::document::eval("return Boolean(navigator && navigator.wakeLock);").await {
            Ok(v) => v.as_bool().unwrap_or(false),
            Err(_) => false,
        }
    }
    #[cfg(feature = "mobile_platform")]
    {
        true
    }
    #[cfg(feature = "desktop")]
    {
        false
    }
}

/// Enable or disable screen wake lock, returning `Ok(true)` when the lock is
/// actively held and `Ok(false)` when released.
pub async fn set_keep_screen_on(enabled: bool) -> Result<bool, String> {
    #[cfg(feature = "web")]
    {
        let script = if enabled {
            r#"
            return (async function() {
                if (!navigator || !navigator.wakeLock) {
                    return "error:Screen wake lock is not supported in this browser";
                }
                try {
                    if (window.__nbWakeLock) {
                        try { await window.__nbWakeLock.release(); } catch (_) {}
                        window.__nbWakeLock = null;
                    }
                    window.__nbWakeLockWanted = true;
                    const sentinel = await navigator.wakeLock.request('screen');
                    window.__nbWakeLock = sentinel;
                    if (!window.__nbWakeLockVisHandler) {
                        window.__nbWakeLockVisHandler = async function() {
                            if (document.visibilityState === 'visible' && window.__nbWakeLockWanted && !window.__nbWakeLock) {
                                try {
                                    window.__nbWakeLock = await navigator.wakeLock.request('screen');
                                } catch (_) {}
                            }
                        };
                        document.addEventListener('visibilitychange', window.__nbWakeLockVisHandler);
                    }
                    sentinel.addEventListener('release', function() {
                        if (window.__nbWakeLock === sentinel) {
                            window.__nbWakeLock = null;
                        }
                    });
                    return "ok:on";
                } catch (e) {
                    window.__nbWakeLockWanted = false;
                    return "error:" + (e && e.message ? e.message : "Wake lock request denied");
                }
            })();
            "#
        } else {
            r#"
            return (async function() {
                window.__nbWakeLockWanted = false;
                if (window.__nbWakeLockVisHandler) {
                    document.removeEventListener('visibilitychange', window.__nbWakeLockVisHandler);
                    window.__nbWakeLockVisHandler = null;
                }
                if (window.__nbWakeLock) {
                    try { await window.__nbWakeLock.release(); } catch (_) {}
                    window.__nbWakeLock = null;
                }
                return "ok:off";
            })();
            "#
        };
        match dioxus::document::eval(script).await {
            Ok(val) => {
                let s = val.as_str().unwrap_or("");
                if s == "ok:on" {
                    Ok(true)
                } else if s == "ok:off" {
                    Ok(false)
                } else if let Some(msg) = s.strip_prefix("error:") {
                    Err(msg.to_string())
                } else {
                    Err("Unexpected wake lock response".to_string())
                }
            }
            Err(e) => Err(format!("Wake lock eval failed: {e:?}")),
        }
    }
    #[cfg(feature = "mobile_platform")]
    {
        android_set_keep_screen_on(enabled)?;
        Ok(enabled)
    }
    #[cfg(feature = "desktop")]
    {
        let _ = enabled;
        Err("Screen wake lock is not supported on this platform".to_string())
    }
}

/// Synchronously release any active screen wake lock.
///
/// Safe to invoke directly inside Dioxus `use_drop` (no scope-bound `spawn`).
pub fn release_sync() {
    #[cfg(feature = "web")]
    {
        let _ = dioxus::document::eval(
            r#"
            (function() {
                window.__nbWakeLockWanted = false;
                if (window.__nbWakeLockVisHandler) {
                    document.removeEventListener('visibilitychange', window.__nbWakeLockVisHandler);
                    window.__nbWakeLockVisHandler = null;
                }
                if (window.__nbWakeLock) {
                    try { window.__nbWakeLock.release().catch(function() {}); } catch (_) {}
                    window.__nbWakeLock = null;
                }
            })();
            "#,
        );
    }
    #[cfg(feature = "mobile_platform")]
    {
        let _ = android_set_keep_screen_on(false);
    }
}

#[cfg(feature = "mobile_platform")]
fn android_set_keep_screen_on(enabled: bool) -> Result<(), String> {
    use crate::android_jni::{jni_err, main_activity_class, read_java_string, with_attached_env};
    use jni::objects::JValue;

    let res = with_attached_env(|env, context| {
        let cls = main_activity_class(env, context)?;
        let obj = env
            .call_static_method(
                cls,
                "setKeepScreenOn",
                "(Landroid/content/Context;Z)Ljava/lang/String;",
                &[JValue::Object(context), JValue::Bool(if enabled { 1 } else { 0 })],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "setKeepScreenOn", &obj)
    })?;
    if res == "ok" {
        Ok(())
    } else if let Some(msg) = res.strip_prefix("error:") {
        Err(msg.to_string())
    } else {
        Err(format!("Unexpected setKeepScreenOn response: {res}"))
    }
}
