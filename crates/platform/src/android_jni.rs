//! Shared JNI bridge (Android).
//!
//! One implementation of what every JNI call site in this crate needs, and of
//! the three rules a call into the JVM from a thread that stays attached has
//! to keep:
//!
//! * **A local-reference frame per call.** Every JNI call leaves local
//!   references behind; on a thread that is never detached they pile up until
//!   the reference table overflows, which aborts the process.
//! * **No pending exception left behind.** The jni crate hands back
//!   `Err(JavaException)` (or `Err(MethodNotFound)` with a pending
//!   `NoSuchMethodError`) *without* clearing it, and every JNI call made while
//!   an exception is pending is undefined (an abort under checkJNI). Every
//!   error path here clears it.
//! * **A null reference never reaches `get_string`.** The check is explicit
//!   rather than left to whatever the JNI crate does with it.
//!
//! Call sites go through [`with_attached_env`], which attaches the thread,
//! opens the frame, and clears anything left pending on the way out. The
//! application `Context` and the `MainActivity` lookup live here too, so no
//! module keeps its own copy of either.
//!
//! This code only runs on a device; `cargo check --target
//! aarch64-linux-android` is what compiles it for the Android-only pieces.

use jni::objects::{GlobalRef, JClass, JObject, JValue};
use std::sync::OnceLock;

/// Local references one bridge call may create (a class lookup, the context,
/// one string per argument, the returned string). Loops that call into the
/// JVM run each iteration inside a frame of this size, so references never
/// pile up on a thread that stays attached.
pub const LOCAL_FRAME_CAPACITY: i32 = 16;

/// The class hosting the Kotlin side of every bridge in this crate. Each call
/// goes through one of its `@JvmStatic` methods.
pub const MAIN_ACTIVITY_CLASS: &str = "dev.dioxus.main.MainActivity";

#[cfg(target_os = "android")]
static JNI_VM: OnceLock<Result<jni::JavaVM, jni::errors::Error>> = OnceLock::new();
static APP_CONTEXT_GLOBAL: OnceLock<GlobalRef> = OnceLock::new();

/// The process's Java VM, resolved once from `ndk-context`.
pub fn get_jvm() -> Option<&'static jni::JavaVM> {
    #[cfg(not(target_os = "android"))]
    {
        None
    }
    #[cfg(target_os = "android")]
    JNI_VM
        .get_or_init(|| unsafe {
            let ctx = ndk_context::android_context();
            jni::JavaVM::from_raw(ctx.vm().cast() as *mut _)
        })
        .as_ref()
        .ok()
}

/// Ensure a process-lifetime JNI `GlobalRef` to `context.getApplicationContext()`
/// is cached so background services (`MediaPlaybackService`, `NotificationRelayService`,
/// `NestForegroundService`) never dereference a destroyed `Activity` `GlobalRef`
/// during the `onDestroy` -> `onCreate` recreation window.
pub fn ensure_app_context_cached(env: &mut jni::JNIEnv<'_>) {
    if APP_CONTEXT_GLOBAL.get().is_some() {
        return;
    }
    let raw_ctx = ndk_context::android_context().context();
    if raw_ctx.is_null() {
        return;
    }
    let _ = env.with_local_frame(8, |env| -> Result<(), jni::errors::Error> {
        let activity_or_ctx = unsafe { JObject::from_raw(raw_ctx.cast()) };
        match env.call_method(
            &activity_or_ctx,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        ) {
            Ok(val) => {
                if let Ok(app_obj) = val.l()
                    && !app_obj.is_null()
                    && let Ok(global_ref) = env.new_global_ref(&app_obj)
                {
                    let _ = APP_CONTEXT_GLOBAL.set(global_ref);
                }
            }
            Err(_) => {
                clear_pending_exception(env);
            }
        }
        Ok(())
    });
}

/// The application `Context` handed to every `MainActivity` method.
///
/// Prefers the independently owned process-lifetime `Application` `GlobalRef`
/// once cached (surviving Activity destruction/recreation), falling back to the
/// latest refreshed `ndk-context` handle during earliest startup.
pub fn app_context() -> JObject<'static> {
    if let Some(global_ref) = APP_CONTEXT_GLOBAL.get() {
        // SAFETY: `APP_CONTEXT_GLOBAL` is a static `OnceLock<GlobalRef>` that
        // lives for the entire process; callers only borrow it, never delete it.
        return unsafe { JObject::from_raw(global_ref.as_raw()) };
    }
    // SAFETY: `ndk_context` refreshes its handle on every Activity `onCreate`;
    // `with_attached_env` promotes it to `APP_CONTEXT_GLOBAL` on first attach.
    unsafe { JObject::from_raw(ndk_context::android_context().context().cast()) }
}

/// Clear a Java exception left pending by a failed JNI call, and report
/// whether there was one.
///
/// The jni crate hands back `Err(JavaException)` (or `Err(MethodNotFound)`
/// with a pending `NoSuchMethodError`) *without* clearing the exception.
/// These helpers run on threads that stay attached to the VM — the UI task
/// thread, reused blocking-pool threads — and every JNI call made on such a
/// thread while an exception is pending is undefined (an abort under
/// checkJNI). Every error path must clear before it returns.
pub fn clear_pending_exception(env: &jni::JNIEnv<'_>) -> bool {
    let pending = env.exception_check().unwrap_or(false);
    if pending
        && let Err(e) = env.exception_clear() {
            log::error!("JNI: exception_clear failed: {}", e);
        }
    pending
}

/// Map a JNI error to a `String` after clearing any exception it left
/// pending (see [`clear_pending_exception`]).
pub fn jni_err(env: &jni::JNIEnv<'_>, e: jni::errors::Error) -> String {
    clear_pending_exception(env);
    e.to_string()
}

/// Attach the calling thread to the JVM, run `body` inside a local-reference
/// frame sized for one bridge call, and leave no exception pending.
///
/// `body` receives the env and the application `Context`, and must return
/// only owned data: every local reference dies with the frame. The attach is
/// scoped the same way — unless the thread was already attached, in which
/// case it is a no-op.
pub fn with_attached_env<T>(
    body: impl for<'a> FnOnce(&mut jni::JNIEnv<'a>, &JObject<'a>) -> Result<T, String>,
) -> Result<T, String> {
    let vm = get_jvm().ok_or("JavaVM not available")?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("JNI attach failed: {}", e))?;
    ensure_app_context_cached(&mut env);
    let context = app_context();

    // The frame call itself fails only when the frame cannot be pushed (a
    // pending `OutOfMemoryError`); the pop is safe with an exception pending.
    let outcome: Result<Result<T, String>, jni::errors::Error> = env.with_local_frame(
        LOCAL_FRAME_CAPACITY,
        |env| Ok(body(env, &context)),
    );
    let result = outcome.map_err(|e| jni_err(&env, e))?;
    // Unconditional backstop: clear any Java exception left pending on this
    // attached thread before returning, even when `body` returned `Ok(...)`.
    if clear_pending_exception(&env) && result.is_ok() {
        log::warn!("JNI: cleared unexpected pending Java exception after Ok bridge result");
    }
    result
}

/// Find an app class using the app classloader (works from native threads).
///
/// `env.find_class()` uses the system classloader on native threads, which
/// can't see app classes. Instead, we call `Context.getClassLoader()` directly
/// on the Android `Context` instance and use `loadClass()`.
///
/// IMPORTANT: Call `getClassLoader()` on `context` itself
/// (`android.content.Context.getClassLoader()`), NEVER on
/// `env.get_object_class(context)` (`java.lang.Class.getClassLoader()`).
/// Because [`app_context`] caches `context.getApplicationContext()` — a plain
/// `android.app.Application` framework instance when no custom `android:name`
/// `Application` subclass is declared — `Application.class.getClassLoader()`
/// returns `BootClassLoader`, which cannot load APK classes like
/// `dev.dioxus.main.MainActivity`.
pub fn find_app_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    context: &JObject<'a>,
    class_name: &str,
) -> Option<JClass<'a>> {
    if context.is_null() {
        log::error!("JNI: find_app_class('{}') called with null Context", class_name);
        return None;
    }
    let class_loader = match env.call_method(
        context,
        "getClassLoader",
        "()Ljava/lang/ClassLoader;",
        &[],
    ) {
        Ok(v) => match v.l() {
            Ok(l) => l,
            Err(e) => {
                log::error!("JNI: Context.getClassLoader .l() failed: {}", jni_err(env, e));
                return None;
            }
        },
        Err(e) => {
            log::error!("JNI: Context.getClassLoader call failed: {}", jni_err(env, e));
            return None;
        }
    };
    if class_loader.is_null() {
        log::error!(
            "JNI: Context.getClassLoader() returned null for '{}'",
            class_name
        );
        return None;
    }

    let j_name = match env.new_string(class_name) {
        Ok(s) => s,
        Err(e) => {
            let err = jni_err(env, e);
            let _ = env.delete_local_ref(class_loader);
            log::error!("JNI: new_string('{}') failed: {}", class_name, err);
            return None;
        }
    };
    let loaded = match env.call_method(
        &class_loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[JValue::Object(&j_name)],
    ) {
        Ok(v) => match v.l() {
            Ok(l) => l,
            Err(e) => {
                let err = jni_err(env, e);
                let _ = env.delete_local_ref(class_loader);
                let _ = env.delete_local_ref(j_name);
                log::error!("JNI: loadClass .l() failed for '{}': {}", class_name, err);
                return None;
            }
        },
        Err(e) => {
            let err = jni_err(env, e);
            let _ = env.delete_local_ref(class_loader);
            let _ = env.delete_local_ref(j_name);
            log::error!("JNI: loadClass('{}') failed: {}", class_name, err);
            return None;
        }
    };
    // The lookup is done with these two; free them so the frame only ever
    // holds the class this returns.
    let _ = env.delete_local_ref(class_loader);
    let _ = env.delete_local_ref(j_name);
    if loaded.is_null() {
        log::error!("JNI: loadClass('{}') returned null", class_name);
        return None;
    }

    Some(loaded.into())
}

/// [`find_app_class`] for [`MAIN_ACTIVITY_CLASS`], as a `Result`.
pub fn main_activity_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    context: &JObject<'a>,
) -> Result<JClass<'a>, String> {
    find_app_class(env, context, MAIN_ACTIVITY_CLASS)
        .ok_or_else(|| format!("Failed to find {MAIN_ACTIVITY_CLASS}"))
}

/// Read a Java `String?` return value: `Ok(None)` when Java returned null.
///
/// A null reference must never reach `get_string` — the check is explicit
/// rather than left to whatever the JNI crate does with it.
pub fn read_optional_java_string(
    env: &mut jni::JNIEnv<'_>,
    value: &JObject<'_>,
) -> Result<Option<String>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let jstr: &jni::objects::JString = value.into();
    match env.get_string(jstr) {
        Ok(s) => Ok(Some(s.to_string_lossy().into_owned())),
        Err(e) => Err(jni_err(env, e)),
    }
}

/// Pure: the answer of a method that returns a non-null `String` by
/// contract — a null return is an error naming the method.
pub fn require_java_string(method: &str, value: Option<String>) -> Result<String, String> {
    value.ok_or_else(|| format!("{} returned null", method))
}

/// Read the `String` a method returned by contract; a null return is an
/// error naming the method.
pub fn read_java_string(
    env: &mut jni::JNIEnv<'_>,
    method: &str,
    value: &JObject<'_>,
) -> Result<String, String> {
    read_optional_java_string(env, value).and_then(|value| require_java_string(method, value))
}

/// Call a `static String m(Context)` method and read its non-null result.
pub fn call_static_string_method(
    env: &mut jni::JNIEnv,
    class: &JClass,
    method_name: &str,
) -> Result<String, String> {
    let context = app_context();

    let result = env
        .call_static_method(
            class,
            method_name,
            "(Landroid/content/Context;)Ljava/lang/String;",
            &[JValue::Object(&context)],
        )
        .map_err(|e| jni_err(env, e))?
        .l()
        .map_err(|e| jni_err(env, e))?;

    read_optional_java_string(env, &result)
        .and_then(|value| require_java_string(method_name, value))
}

/// Call a `static String m(Context, String)` method and read its non-null
/// result.
pub fn call_static_string_method_with_string_arg(
    env: &mut jni::JNIEnv,
    class: &JClass,
    method_name: &str,
    arg: &str,
) -> Result<String, String> {
    let context = app_context();
    let j_arg = env.new_string(arg).map_err(|e| jni_err(env, e))?;

    let result = env
        .call_static_method(
            class,
            method_name,
            "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&context), JValue::Object(&j_arg)],
        )
        .map_err(|e| jni_err(env, e))?
        .l()
        .map_err(|e| jni_err(env, e))?;

    read_optional_java_string(env, &result)
        .and_then(|value| require_java_string(method_name, value))
}

/// Call a `static String m(Context, String, String)` method and read its
/// non-null result.
pub fn call_static_string_method_with_two_string_args(
    env: &mut jni::JNIEnv,
    class: &JClass,
    method_name: &str,
    arg1: &str,
    arg2: &str,
) -> Result<String, String> {
    let context = app_context();
    let j_arg1 = env.new_string(arg1).map_err(|e| jni_err(env, e))?;
    let j_arg2 = env.new_string(arg2).map_err(|e| jni_err(env, e))?;

    let result = env
        .call_static_method(
            class,
            method_name,
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[
                JValue::Object(&context),
                JValue::Object(&j_arg1),
                JValue::Object(&j_arg2),
            ],
        )
        .map_err(|e| jni_err(env, e))?
        .l()
        .map_err(|e| jni_err(env, e))?;

    read_optional_java_string(env, &result)
        .and_then(|value| require_java_string(method_name, value))
}

/// Call a `static void m(Context)` method.
pub fn call_static_void_method(
    env: &mut jni::JNIEnv,
    class: &JClass,
    method_name: &str,
) -> Result<(), String> {
    let context = app_context();

    env.call_static_method(
        class,
        method_name,
        "(Landroid/content/Context;)V",
        &[JValue::Object(&context)],
    )
    .map_err(|e| jni_err(env, e))?;

    Ok(())
}

/// Call a `static void m(Context, String)` method.
pub fn call_static_void_method_with_string_arg(
    env: &mut jni::JNIEnv,
    class: &JClass,
    method_name: &str,
    arg: &str,
) -> Result<(), String> {
    let context = app_context();
    let j_arg = env.new_string(arg).map_err(|e| jni_err(env, e))?;

    env.call_static_method(
        class,
        method_name,
        "(Landroid/content/Context;Ljava/lang/String;)V",
        &[JValue::Object(&context), JValue::Object(&j_arg)],
    )
    .map_err(|e| jni_err(env, e))?;

    Ok(())
}

/// Read the device's default ISO-639 language tag via `java.util.Locale.getDefault().toLanguageTag()`
/// (falling back to `getLanguage()`). Returns `None` if the JVM is unavailable or any JNI call fails.
pub fn system_locale_language() -> Option<String> {
    with_attached_env(|env, _context| {
        let locale_class = env
            .find_class("java/util/Locale")
            .map_err(|e| jni_err(env, e))?;
        let default_locale = env
            .call_static_method(
                &locale_class,
                "getDefault",
                "()Ljava/util/Locale;",
                &[],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        if default_locale.is_null() {
            return Ok(None);
        }
        let lang_obj = env
            .call_method(
                &default_locale,
                "getLanguage",
                "()Ljava/lang/String;",
                &[],
            )
            .map_err(|e| jni_err(env, e))?
            .l()
            .map_err(|e| jni_err(env, e))?;
        read_optional_java_string(env, &lang_obj)
    })
    .ok()
    .flatten()
    .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_string_return_is_an_error_naming_the_method() {
        // A Java `String?` method answered null: never a null dereference,
        // and the error says who did it.
        let err = require_java_string("readFromClipboard", None)
            .expect_err("a null return must not pass as a value");
        assert!(err.contains("readFromClipboard"), "{err}");
        assert!(err.contains("null"), "{err}");
        assert_eq!(
            require_java_string("readFromClipboard", Some("text".to_string())),
            Ok("text".to_string())
        );
    }

    #[test]
    fn find_app_class_uses_context_classloader_not_class_classloader() {
        let src = include_str!("android_jni.rs");
        let start = src
            .find("pub fn find_app_class")
            .expect("find_app_class definition");
        let end = src[start..]
            .find("pub fn main_activity_class")
            .map(|offset| start + offset)
            .expect("main_activity_class definition");
        let body = &src[start..end];
        let code_only: String = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code_only.contains("get_object_class"),
            "find_app_class must call Context.getClassLoader() directly on `context`, not Class.getClassLoader() via get_object_class"
        );
        assert!(
            code_only.contains("\"getClassLoader\""),
            "find_app_class must query Context.getClassLoader()"
        );
    }
}
