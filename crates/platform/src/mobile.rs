//! Mobile-specific platform utilities (Android).
//!
//! The JNI mechanics every call needs — the cached VM, the local-reference
//! frame, exception clearing, the null-checked string read, the application
//! context and the `MainActivity` lookup — live in
//! [`super::android_jni`]. This module is the list of Android features the
//! rest of the crate calls.

use base64::Engine;

use crate::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg, call_static_void_method,
    jni_err, main_activity_class, read_optional_java_string, require_java_string,
    with_attached_env,
};

/// Still reached through this module by the code that predates the bridge.
pub use crate::android_jni::{clear_pending_exception, find_app_class, get_jvm};

static ANDROID_BACK_REQUESTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static ANDROID_BACK_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

static ANDROID_SYSTEM_THEME_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static ANDROID_SYSTEM_THEME_DARK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static ANDROID_SYSTEM_THEME_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Monotonic counter incremented each time Android delivers a hardware/gesture
/// back-button press through `MainActivity.handleAndroidBackPressed`.
pub fn android_back_request_count() -> u64 {
    ANDROID_BACK_REQUESTS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Suspend asynchronously until an Android back-button press advances the
/// monotonic counter past `last_seen` (zero idle polling).
pub async fn wait_for_android_back_request(last_seen: u64) -> u64 {
    wait_for_counter_advance(&ANDROID_BACK_REQUESTS, &ANDROID_BACK_NOTIFY, last_seen).await
}

/// Monotonic counter incremented whenever Android delivers a UI-mode night
/// configuration change through `MainActivity.notifySystemThemeChanged`.
pub fn android_system_theme_seq() -> u64 {
    ANDROID_SYSTEM_THEME_SEQ.load(std::sync::atomic::Ordering::SeqCst)
}

/// Suspend asynchronously until Android reports a system dark-mode change via
/// `MainActivity.onConfigurationChanged`, returning `(new_seq, is_dark)`.
pub async fn wait_for_android_system_theme_change(last_seen: u64) -> (u64, bool) {
    let seq =
        wait_for_counter_advance(&ANDROID_SYSTEM_THEME_SEQ, &ANDROID_SYSTEM_THEME_NOTIFY, last_seen)
            .await;
    let is_dark = ANDROID_SYSTEM_THEME_DARK.load(std::sync::atomic::Ordering::SeqCst);
    (seq, is_dark)
}

/// Query Android's authoritative `Configuration.UI_MODE_NIGHT_MASK` via JNI.
///
/// Android WebViews (especially FOSS builds with `forceDarkAllowed="false"`)
/// frequently report `window.matchMedia("(prefers-color-scheme: dark)") == false`
/// even when the OS is in dark mode; querying `MainActivity.isSystemDarkMode`
/// reads the actual Android configuration directly.
pub fn is_system_dark_mode() -> bool {
    use jni::objects::JValue;

    let queried = with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        match env.call_static_method(
            class,
            "isSystemDarkMode",
            "(Landroid/content/Context;)Z",
            &[JValue::Object(context)],
        ) {
            Ok(jni::objects::JValueGen::Bool(is_dark)) => Ok(is_dark != 0),
            Ok(_) => Err("Unexpected isSystemDarkMode return type".to_string()),
            Err(e) => Err(jni_err(env, e)),
        }
    });

    match queried {
        Ok(is_dark) => {
            ANDROID_SYSTEM_THEME_DARK.store(is_dark, std::sync::atomic::Ordering::SeqCst);
            is_dark
        }
        Err(e) => {
            log::debug!("JNI isSystemDarkMode unavailable, using cached state: {e}");
            ANDROID_SYSTEM_THEME_DARK.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
}

async fn wait_for_counter_advance(
    counter: &std::sync::atomic::AtomicU64,
    notify: &tokio::sync::Notify,
    last_seen: u64,
) -> u64 {
    loop {
        // Pin and enable the waiter BEFORE checking the atomic counter so a
        // concurrent JNI `notify_waiters()` arriving between the counter load
        // and `.await` can never be lost.
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();
        let current = counter.load(std::sync::atomic::Ordering::SeqCst);
        if current > last_seen {
            return current;
        }
        notified.await;
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_handleAndroidBackPressed(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    ANDROID_BACK_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    ANDROID_BACK_NOTIFY.notify_waiters();
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifySystemThemeChanged(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    is_dark: jni::sys::jboolean,
) {
    ANDROID_SYSTEM_THEME_DARK.store(is_dark != 0, std::sync::atomic::Ordering::SeqCst);
    ANDROID_SYSTEM_THEME_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    ANDROID_SYSTEM_THEME_NOTIFY.notify_waiters();
}

/// Pure: what one `pollFileResult` answer means for the pick loop.
#[derive(Debug, PartialEq)]
enum PickPoll {
    /// `"none"` / `"picking"` — nothing yet.
    Waiting,
    /// `"error:…"`: the whole status string.
    Failed(String),
    /// `"mime|base64"`, decoded.
    Picked { mime_type: String, bytes: Vec<u8> },
}

fn interpret_pick_poll(poll_result: &str) -> Result<PickPoll, String> {
    if poll_result == "none" || poll_result == "picking" {
        return Ok(PickPoll::Waiting);
    }
    if poll_result.starts_with("error:") {
        return Ok(PickPoll::Failed(poll_result.to_string()));
    }
    match poll_result.split_once('|') {
        Some((mime_type, base64_content)) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(base64_content)
                .map_err(|e| format!("Failed to decode base64: {}", e))?;
            Ok(PickPoll::Picked {
                mime_type: mime_type.to_string(),
                bytes,
            })
        }
        None => Err(format!("Unexpected poll result: {}", poll_result)),
    }
}

pub fn download_file(filename: &str, content: &[u8], mime_type: &str) -> Result<(), String> {
    use jni::objects::JValue;

    let content_base64 = base64::engine::general_purpose::STANDARD.encode(content);

    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let j_filename = env.new_string(filename).map_err(|e| jni_err(env, e))?;
        let j_content_base64 = env
            .new_string(&content_base64)
            .map_err(|e| jni_err(env, e))?;
        let j_mime_type = env
            .new_string(mime_type)
            .map_err(|e| jni_err(env, e))?;

        let result = env
            .call_static_method(
                class,
                "downloadFile",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_filename),
                    JValue::Object(&j_content_base64),
                    JValue::Object(&j_mime_type),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;

        let result_str = read_optional_java_string(env, &result)
            .and_then(|value| require_java_string("downloadFile", value))?;

        if result_str.starts_with("error:") {
            return Err(result_str);
        }

        Ok(())
    })
}

/// Whether the current Android network is metered (e.g. cellular).
/// Used by the downloads engine to honor the "Wi-Fi only" setting.
pub fn is_network_metered() -> bool {
    use jni::objects::JValue;

    with_attached_env(|env, context| {
        let service_name = env
            .new_string("connectivity")
            .map_err(|e| jni_err(env, e))?;
        let connectivity = env
            .call_method(
                context,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&service_name)],
            )
            .map_err(|e| {
                log::error!("JNI: getSystemService call failed: {}", jni_err(env, e));
                "getSystemService failed".to_string()
            })?
            .l()
            .map_err(|e| {
                log::error!("JNI: getSystemService .l() failed: {}", jni_err(env, e));
                "getSystemService result".to_string()
            })?;
        if connectivity.is_null() {
            return Ok(false);
        }
        Ok(match env.call_method(&connectivity, "isActiveNetworkMetered", "()Z", &[]) {
            Ok(jni::objects::JValueGen::Bool(metered)) => metered != 0,
            Ok(_) => false,
            Err(e) => {
                log::error!("JNI: isActiveNetworkMetered failed: {}", jni_err(env, e));
                false
            }
        })
    })
    .unwrap_or(false)
}

pub fn finish_app() -> Result<(), String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        call_static_void_method(env, &class, "finishApp")
    })
}

pub fn open_uri(uri: &str) -> Result<(), String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let result = call_static_string_method_with_string_arg(env, &class, "openUri", uri)?;

        if result.starts_with("error:") {
            return Err(result);
        }

        if result != "launched" {
            return Err(format!("Unexpected payment open result: {result}"));
        }

        Ok(())
    })
}

pub fn open_lightning_uri(uri: &str) -> Result<(), String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let result =
            call_static_string_method_with_string_arg(env, &class, "openLightningUri", uri)?;

        if result.starts_with("error:") {
            return Err(result);
        }

        if result != "launched" {
            return Err(format!("Unexpected lightning open result: {result}"));
        }

        Ok(())
    })
}

pub fn copy_to_clipboard_native(text: &str) -> Result<(), String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let result =
            call_static_string_method_with_string_arg(env, &class, "copyToClipboard", text)?;

        if result == "success" {
            Ok(())
        } else if result.starts_with("error:") {
            Err(result)
        } else {
            Err(format!("Unexpected clipboard result: {result}"))
        }
    })
}

pub fn read_text_from_clipboard_native() -> Result<String, String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let result = call_static_string_method(env, &class, "readFromClipboard")?;

        if result == "empty" {
            Err("No text in clipboard".to_string())
        } else if result.starts_with("error:") {
            Err(result)
        } else {
            Ok(result)
        }
    })
}

/// Sync Android status/navigation bar icon appearance to match the active light/dark theme.
pub fn set_system_bars_theme(is_dark: bool) -> Result<(), String> {
    use crate::android_jni::read_java_string;
    use jni::objects::JValue;

    let result = with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        let obj = env
            .call_static_method(
                class,
                "setSystemBarsTheme",
                "(Landroid/content/Context;Z)Ljava/lang/String;",
                &[
                    JValue::Object(context),
                    JValue::Bool(if is_dark { 1 } else { 0 }),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_java_string(env, "setSystemBarsTheme", &obj)
    })?;
    if result == "ok" {
        Ok(())
    } else if let Some(msg) = result.strip_prefix("error:") {
        Err(msg.to_string())
    } else {
        Err(format!("Unexpected setSystemBarsTheme response: {result}"))
    }
}

pub async fn pick_file() -> Result<(Vec<u8>, String), String> {
    pick_from_android("pickFile", "pollFileResult").await
}

pub async fn pick_image() -> Result<(Vec<u8>, String), String> {
    pick_from_android("pickImage", "pollFileResult").await
}

async fn pick_from_android(
    pick_method: &str,
    poll_method: &str,
) -> Result<(Vec<u8>, String), String> {
    // Launch the picker in a scoped JNI frame so no JNIEnv or local
    // references are ever held across an `.await` point.
    let result = with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        call_static_string_method(env, &class, pick_method)
    })?;

    if result.starts_with("error:") {
        return Err(result);
    }

    if result != "picking" {
        return Err(format!("Unexpected pick result: {}", result));
    }

    // Poll for result with timeout; attach per poll so each iteration gets a
    // clean local-reference frame and drops JNI state before sleeping.
    let max_attempts = 300; // 30 seconds at 100ms intervals
    for _ in 0..max_attempts {
        crate::timer::sleep_ms(100).await;

        let poll_result = with_attached_env(|env, context| {
            let class = main_activity_class(env, context)?;
            call_static_string_method(env, &class, poll_method)
        })?;

        match interpret_pick_poll(&poll_result)? {
            PickPoll::Waiting => continue,
            PickPoll::Failed(err) => return Err(err),
            PickPoll::Picked { mime_type, bytes } => return Ok((bytes, mime_type)),
        }
    }

    Err("File pick timed out".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_poll_waits_on_pending_states() {
        assert_eq!(interpret_pick_poll("none"), Ok(PickPoll::Waiting));
        assert_eq!(interpret_pick_poll("picking"), Ok(PickPoll::Waiting));
    }

    #[test]
    fn pick_poll_surfaces_errors_and_the_unexpected() {
        assert_eq!(
            interpret_pick_poll("error:cancelled"),
            Ok(PickPoll::Failed("error:cancelled".to_string()))
        );
        let err = interpret_pick_poll("gibberish").expect_err("no mime separator");
        assert!(err.contains("Unexpected poll result"), "{err}");
        assert!(interpret_pick_poll("text/plain|not base64!").is_err());
    }

    #[test]
    fn pick_poll_decodes_mime_and_content() {
        let encoded = base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3]);
        assert_eq!(
            interpret_pick_poll(&format!("image/png|{encoded}")),
            Ok(PickPoll::Picked {
                mime_type: "image/png".to_string(),
                bytes: vec![1, 2, 3],
            })
        );
    }

    #[tokio::test]
    async fn wait_for_counter_advance_never_loses_wakeup() {
        use std::future::Future;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};
        use std::time::Duration;

        struct NoopWaker;
        impl Wake for NoopWaker {
            fn wake(self: Arc<Self>) {}
        }

        let counter = AtomicU64::new(0);
        let notify = tokio::sync::Notify::new();

        // 1. Pre-advanced counter resolves immediately.
        counter.store(1, Ordering::SeqCst);
        let immediate = tokio::time::timeout(
            Duration::from_millis(200),
            wait_for_counter_advance(&counter, &notify, 0),
        )
        .await
        .expect("pre-advanced counter must resolve immediately");
        assert_eq!(immediate, 1);

        // 2. Back press arriving after waiter registers must wake without losing signal.
        let mut fut = std::pin::pin!(wait_for_counter_advance(&counter, &notify, 1));
        let waker = Waker::from(Arc::new(NoopWaker));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));

        counter.fetch_add(1, Ordering::SeqCst);
        notify.notify_waiters();

        let next = tokio::time::timeout(Duration::from_millis(200), fut)
            .await
            .expect("wakeup must not be lost");
        assert_eq!(next, 2);

        // 3. Enabled `Notified` observes `notify_waiters()` fired before first poll.
        let mut enabled_notified = std::pin::pin!(notify.notified());
        enabled_notified.as_mut().enable();
        notify.notify_waiters();
        tokio::time::timeout(Duration::from_millis(200), enabled_notified)
            .await
            .expect("enabled notified future must observe prior notify_waiters()");
    }
}
