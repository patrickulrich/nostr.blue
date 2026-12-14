//! Android `ConnectivityManager` and Activity foreground/background JNI bridge.
//!
//! `MainActivity` registers a `ConnectivityManager.NetworkCallback` and pushes
//! network transitions (`online`, `network_handle`, `metered`) and `onStart` /
//! `onStop` lifecycle changes into lock-free `tokio::sync::watch` channels so
//! Rust code can react immediately without polling or touching Dioxus signals
//! from JNI threads.

use jni::sys::{jboolean, jlong};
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

#[no_mangle]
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

#[no_mangle]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyAppForegroundChanged(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    in_foreground: jboolean,
) {
    let _ = FOREGROUND_WATCH.0.send(in_foreground != 0);
}
