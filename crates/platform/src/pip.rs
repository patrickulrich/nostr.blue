//! Picture-in-picture bridge (JNI, Android).
//!
//! Calls go through the shared JNI bridge (`platform::android_jni`): a
//! local-reference frame per call, no exception left pending behind a failed
//! one, and no null reference reaching `get_string`.

use crate::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg,
    call_static_void_method_with_string_arg, main_activity_class, with_attached_env,
};
use jni::sys::jboolean;
use std::sync::atomic::{AtomicBool, Ordering};

static PIP_MODE: AtomicBool = AtomicBool::new(false);
static PIP_MUTE_PENDING: AtomicBool = AtomicBool::new(false);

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
/// It used to be declared as returning a `String` and the "result" was read
/// as one, which is undefined in JNI; the call only looked like it worked
/// because a null result defaulted to an empty status.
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
    PIP_MODE.store(is_in_pip != 0, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyPipMuteToggled(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    PIP_MUTE_PENDING.store(true, Ordering::SeqCst);
}
