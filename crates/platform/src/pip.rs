//! Picture-in-picture & foreground notification action bridge (JNI, Android).
//!
//! Calls go through the shared JNI bridge (`platform::android_jni`): a
//! local-reference frame per call, no exception left pending behind a failed
//! one, and no null reference reaching `get_string`.
//!
//! Inbound actions from Android PiP controls and `NestForegroundService`
//! notification buttons push typed [`PipEvent`]s onto a thread-safe queue and
//! wake observers via [`pip_notify()`] (`tokio::sync::Notify`) so Rust reacts
//! immediately without polling.

use crate::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg,
    call_static_void_method_with_string_arg, main_activity_class, with_attached_env,
};
use jni::sys::jboolean;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use tokio::sync::Notify;

/// Inbound PiP / notification action delivered from Android JNI callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipEvent {
    ModeChanged(bool),
    ToggleMute,
    LeaveRoom,
}

static PIP_MODE: AtomicBool = AtomicBool::new(false);
static PIP_MUTE_PENDING: AtomicBool = AtomicBool::new(false);
static PIP_EVENT_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);
static PIP_EVENT_QUEUE: LazyLock<Mutex<VecDeque<PipEvent>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn push_pip_event(event: PipEvent) {
    if let Ok(mut queue) = PIP_EVENT_QUEUE.lock() {
        if queue.len() >= 32 {
            queue.pop_front();
        }
        queue.push_back(event);
    }
    PIP_EVENT_NOTIFY.notify_one();
}

/// Reactive notifier woken whenever Android delivers a PiP mode change,
/// mute toggle, or leave action.
pub fn pip_notify() -> &'static Notify {
    &PIP_EVENT_NOTIFY
}

/// Drain all queued inbound [`PipEvent`]s in FIFO order.
pub fn drain_pip_events() -> Vec<PipEvent> {
    let mut queue = PIP_EVENT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue.drain(..).collect()
}

pub fn is_pip_mode() -> bool {
    PIP_MODE.load(Ordering::SeqCst)
}

pub fn consume_pip_mute_toggle() -> bool {
    PIP_MUTE_PENDING.swap(false, Ordering::SeqCst)
}

/// Call a `MainActivity` method that answers with a status string
/// (`enterPipMode`, `isInPip`).
fn call_pip_method(method: &str, arg: Option<&str>) -> Result<String, String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        match arg {
            None => call_static_string_method(env, &class, method),
            Some(arg) => call_static_string_method_with_string_arg(env, &class, method, arg),
        }
    })
}

/// `setNestActive` returns nothing, so it is called with a `void` signature.
pub fn set_nest_active(active: bool) -> Result<(), String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        call_static_void_method_with_string_arg(
            env,
            &class,
            "setNestActive",
            if active { "true" } else { "false" },
        )
    })
}

pub fn enter_pip() -> Result<(), String> {
    expect_ok(call_pip_method("enterPipMode", None)?)
}

pub fn is_pip_supported() -> bool {
    call_pip_method("isInPip", None).is_ok()
}

fn expect_ok(result: String) -> Result<(), String> {
    if let Some(error) = result.strip_prefix("error:") {
        Err(error.to_string())
    } else if result == "no_instance" {
        Err("no_instance".to_string())
    } else {
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyPipModeChanged(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    is_in_pip: jboolean,
) {
    let in_pip = is_in_pip != 0;
    PIP_MODE.store(in_pip, Ordering::SeqCst);
    push_pip_event(PipEvent::ModeChanged(in_pip));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyPipMuteToggled(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    PIP_MUTE_PENDING.store(true, Ordering::SeqCst);
    push_pip_event(PipEvent::ToggleMute);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyPipLeaveRequested(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    push_pip_event(PipEvent::LeaveRoom);
}
