//! Android `ConnectivityManager` and Activity foreground/background JNI bridge.
//!
//! `MainActivity` registers a `ConnectivityManager.NetworkCallback` and pushes
//! network transitions (`online`, `network_handle`, `metered`) and `onStart` /
//! `onStop` lifecycle changes into lock-free `tokio::sync::watch` channels so
//! Rust code can react immediately without polling or touching Dioxus signals
//! from JNI threads.

use jni::objects::JString;
use jni::sys::{jboolean, jint, jlong};
use std::sync::LazyLock;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AndroidNetworkState {
    pub online: bool,
    pub network_handle: i64,
    pub metered: bool,
}

impl Default for AndroidNetworkState {
    fn default() -> Self {
        Self {
            online: true,
            network_handle: 0,
            metered: false,
        }
    }
}

static NETWORK_WATCH: LazyLock<(
    watch::Sender<AndroidNetworkState>,
    watch::Receiver<AndroidNetworkState>,
)> = LazyLock::new(|| watch::channel(AndroidNetworkState::default()));

static FOREGROUND_WATCH: LazyLock<(watch::Sender<bool>, watch::Receiver<bool>)> =
    LazyLock::new(|| watch::channel(true));

type NotificationRouteChannel = (
    watch::Sender<Option<String>>,
    watch::Receiver<Option<String>>,
);

static NOTIFICATION_ROUTE_WATCH: LazyLock<NotificationRouteChannel> =
    LazyLock::new(|| watch::channel(None));

pub fn current_connectivity() -> AndroidNetworkState {
    *NETWORK_WATCH.1.borrow()
}

pub fn subscribe_connectivity() -> watch::Receiver<AndroidNetworkState> {
    NETWORK_WATCH.1.clone()
}

pub fn is_app_in_foreground() -> bool {
    *FOREGROUND_WATCH.1.borrow()
}

pub fn subscribe_foreground() -> watch::Receiver<bool> {
    FOREGROUND_WATCH.1.clone()
}

/// Subscribe to routes delivered when the user taps an Android local notification.
pub fn subscribe_notification_route() -> watch::Receiver<Option<String>> {
    NOTIFICATION_ROUTE_WATCH.1.clone()
}

/// Drain any cold-start notification route captured in `MainActivity.onCreate`
/// before the native library was initialized.
pub fn take_pending_notification_route() -> Option<String> {
    if let Some(route) = NOTIFICATION_ROUTE_WATCH.1.borrow().clone() {
        let _ = NOTIFICATION_ROUTE_WATCH.0.send(None);
        return Some(route);
    }
    let res = crate::android_jni::with_attached_env(|env, context| {
        let cls = crate::android_jni::find_app_class(
            env,
            context,
            crate::android_jni::MAIN_ACTIVITY_CLASS,
        )
        .ok_or_else(|| "MainActivity class not found".to_string())?;
        let obj = env
            .call_static_method(
                cls,
                "takePendingNotificationRoute",
                "()Ljava/lang/String;",
                &[],
            )
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .l()
            .map_err(|e| crate::android_jni::jni_err(env, e))?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = JString::from(obj);
        let route: String = env
            .get_string(&jstr)
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .into();
        Ok(sanitize_internal_route(&route))
    });
    res.ok().flatten()
}

fn sanitize_internal_route(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyNetworkStateChanged(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    online: jboolean,
    network_handle: jlong,
    metered: jboolean,
) {
    let next = AndroidNetworkState {
        online: online != 0,
        network_handle,
        metered: metered != 0,
    };
    let _ = NETWORK_WATCH.0.send(next);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyAppForegroundChanged(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    in_foreground: jboolean,
) {
    let _ = FOREGROUND_WATCH.0.send(in_foreground != 0);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyNotificationRoute(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    route: JString,
) {
    if route.is_null() {
        return;
    }
    if let Ok(raw) = env.get_string(&route) {
        let s: String = raw.into();
        if let Some(clean) = sanitize_internal_route(&s) {
            let _ = NOTIFICATION_ROUTE_WATCH.0.send(Some(clean));
        }
    }
}

/// Called from `MainActivity.onTrimMemory(level)` on the Android UI thread.
/// Maps Android's `ComponentCallbacks2::TRIM_MEMORY_*` constants onto
/// runtime-free [`crate::memory_pressure`] levels so the Dioxus runtime task
/// can trim caches safely on the UI runtime thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyTrimMemory(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    android_level: jint,
) {
    // ComponentCallbacks2 constants:
    // TRIM_MEMORY_RUNNING_MODERATE = 5, RUNNING_LOW = 10, RUNNING_CRITICAL = 15,
    // TRIM_MEMORY_UI_HIDDEN = 20, BACKGROUND = 40, MODERATE = 60, COMPLETE = 80.
    let level = if android_level == 15 || android_level >= 60 {
        crate::memory_pressure::TRIM_CRITICAL
    } else if android_level >= 10 {
        crate::memory_pressure::TRIM_MODERATE
    } else {
        crate::memory_pressure::TRIM_NONE
    };
    crate::memory_pressure::notify_memory_pressure(level);
}
