//! Mobile-specific platform utilities (Android).

use base64::Engine;
use std::sync::OnceLock;

/// Local references one bridge call may create (a class lookup, the
/// context, one string per argument, the returned string). Loops that call
/// into the JVM run each iteration inside a frame of this size, so
/// references never pile up on a thread that stays attached.
const LOCAL_FRAME_CAPACITY: i32 = 16;

static JNI_VM: OnceLock<Result<jni::JavaVM, jni::errors::Error>> = OnceLock::new();

pub fn get_jvm() -> Option<&'static jni::JavaVM> {
    JNI_VM
        .get_or_init(|| unsafe {
            let ctx = ndk_context::android_context();
            jni::JavaVM::from_raw(ctx.vm().cast() as *mut _)
        })
        .as_ref()
        .ok()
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
    if pending {
        if let Err(e) = env.exception_clear() {
            log::error!("JNI: exception_clear failed: {}", e);
        }
    }
    pending
}

/// Map a JNI error to a `String` after clearing any exception it left
/// pending (see [`clear_pending_exception`]).
fn jni_err(env: &jni::JNIEnv<'_>, e: jni::errors::Error) -> String {
    clear_pending_exception(env);
    e.to_string()
}

pub fn find_app_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    context: &jni::objects::JObject<'a>,
    class_name: &str,
) -> Option<jni::objects::JClass<'a>> {
    use jni::objects::JValue;

    let context_class = match env.get_object_class(context) {
        Ok(c) => c,
        Err(e) => {
            log::error!("JNI: get_object_class failed: {}", jni_err(env, e));
            return None;
        }
    };
    let class_loader = match env.call_method(
        &context_class,
        "getClassLoader",
        "()Ljava/lang/ClassLoader;",
        &[],
    ) {
        Ok(v) => match v.l() {
            Ok(l) => l,
            Err(e) => {
                log::error!("JNI: getClassLoader .l() failed: {}", jni_err(env, e));
                return None;
            }
        },
        Err(e) => {
            log::error!("JNI: getClassLoader call failed: {}", jni_err(env, e));
            return None;
        }
    };
    let _ = env.delete_local_ref(context_class);

    let j_name = match env.new_string(class_name) {
        Ok(s) => s,
        Err(e) => {
            log::error!(
                "JNI: new_string('{}') failed: {}",
                class_name,
                jni_err(env, e)
            );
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
                log::error!(
                    "JNI: loadClass .l() failed for '{}': {}",
                    class_name,
                    jni_err(env, e)
                );
                return None;
            }
        },
        Err(e) => {
            log::error!(
                "JNI: loadClass('{}') failed: {}",
                class_name,
                jni_err(env, e)
            );
            return None;
        }
    };
    // The lookup is done with these two; free them so the frame only ever
    // holds the class this returns.
    let _ = env.delete_local_ref(class_loader);
    let _ = env.delete_local_ref(j_name);

    Some(loaded.into())
}

/// Read a Java `String?` return value: `Ok(None)` when Java returned null.
///
/// A null reference must never reach `get_string` — the check is explicit
/// rather than left to whatever the JNI crate does with it.
fn read_optional_java_string(
    env: &mut jni::JNIEnv<'_>,
    value: &jni::objects::JObject<'_>,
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
fn require_java_string(method: &str, value: Option<String>) -> Result<String, String> {
    value.ok_or_else(|| format!("{} returned null", method))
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

    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    // SAFETY: The pointer returned by ndk_context::android_context().context() is valid
    // for the entire lifetime of the Android application. This JObject is used immediately
    // to call Java methods and is not stored beyond this function's scope, so there are
    // no thread-safety or ownership issues.
    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    let content_base64 = base64::engine::general_purpose::STANDARD.encode(content);

    let j_filename = env.new_string(filename).map_err(|e| jni_err(&env, e))?;
    let j_content_base64 = env
        .new_string(&content_base64)
        .map_err(|e| jni_err(&env, e))?;
    let j_mime_type = env
        .new_string(mime_type)
        .map_err(|e| jni_err(&env, e))?;

    let result = env
        .call_static_method(
            class,
            "downloadFile",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[
                JValue::Object(&context),
                JValue::Object(&j_filename),
                JValue::Object(&j_content_base64),
                JValue::Object(&j_mime_type),
            ],
        )
        .map_err(|e| jni_err(&env, e))?
        .l()
        .map_err(|e| e.to_string())?;

    let result_str = read_optional_java_string(&mut env, &result)
        .and_then(|value| require_java_string("downloadFile", value))?;

    if result_str.starts_with("error:") {
        return Err(result_str);
    }

    Ok(())
}

fn call_static_string_method(
    env: &mut jni::JNIEnv,
    class: &jni::objects::JClass,
    method_name: &str,
) -> Result<String, String> {
    use jni::objects::JValue;

    let context =
        unsafe { jni::objects::JObject::from_raw(ndk_context::android_context().context().cast()) };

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

fn call_static_string_method_with_string_arg(
    env: &mut jni::JNIEnv,
    class: &jni::objects::JClass,
    method_name: &str,
    arg: &str,
) -> Result<String, String> {
    use jni::objects::JValue;

    let context =
        unsafe { jni::objects::JObject::from_raw(ndk_context::android_context().context().cast()) };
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

fn call_static_void_method(
    env: &mut jni::JNIEnv,
    class: &jni::objects::JClass,
    method_name: &str,
) -> Result<(), String> {
    use jni::objects::JValue;

    let context =
        unsafe { jni::objects::JObject::from_raw(ndk_context::android_context().context().cast()) };

    env.call_static_method(
        class,
        method_name,
        "(Landroid/content/Context;)V",
        &[JValue::Object(&context)],
    )
    .map_err(|e| jni_err(env, e))?;

    Ok(())
}

/// Whether the current Android network is metered (e.g. cellular).
/// Used by the downloads engine to honor the "Wi-Fi only" setting.
pub fn is_network_metered() -> bool {
    use jni::objects::JValue;

    let Some(vm) = get_jvm() else {
        return false;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return false;
    };
    let ctx = ndk_context::android_context();
    // SAFETY: the context pointer from ndk-context is valid for the
    // process lifetime and only used for the duration of this call.
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };
    let service_name = match env.new_string("connectivity") {
        Ok(name) => name,
        Err(_) => return false,
    };
    let connectivity = match env.call_method(
        &context,
        "getSystemService",
        "(Ljava/lang/String;)Ljava/lang/Object;",
        &[JValue::Object(&service_name)],
    ) {
        Ok(service) => match service.l() {
            Ok(obj) if !obj.is_null() => obj,
            Ok(_) => return false,
            Err(e) => {
                log::error!("JNI: getSystemService .l() failed: {}", jni_err(&env, e));
                return false;
            }
        },
        Err(e) => {
            log::error!("JNI: getSystemService call failed: {}", jni_err(&env, e));
            return false;
        }
    };
    match env.call_method(&connectivity, "isActiveNetworkMetered", "()Z", &[]) {
        Ok(jni::objects::JValueGen::Bool(metered)) => metered != 0,
        Ok(_) => false,
        Err(e) => {
            log::error!("JNI: isActiveNetworkMetered failed: {}", jni_err(&env, e));
            false
        }
    }
}

pub fn finish_app() -> Result<(), String> {
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    call_static_void_method(&mut env, &class, "finishApp")
}

pub fn open_uri(uri: &str) -> Result<(), String> {
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    let result =
        call_static_string_method_with_string_arg(&mut env, &class, "openUri", uri)?;

    if result.starts_with("error:") {
        return Err(result);
    }

    if result != "launched" {
        return Err(format!("Unexpected payment open result: {result}"));
    }

    Ok(())
}

pub fn open_lightning_uri(uri: &str) -> Result<(), String> {
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    let result =
        call_static_string_method_with_string_arg(&mut env, &class, "openLightningUri", uri)?;

    if result.starts_with("error:") {
        return Err(result);
    }

    if result != "launched" {
        return Err(format!("Unexpected lightning open result: {result}"));
    }

    Ok(())
}

pub fn copy_to_clipboard_native(text: &str) -> Result<(), String> {
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    let result =
        call_static_string_method_with_string_arg(&mut env, &class, "copyToClipboard", text)?;

    if result == "success" {
        Ok(())
    } else if result.starts_with("error:") {
        Err(result)
    } else {
        Err(format!("Unexpected clipboard result: {result}"))
    }
}

pub fn read_text_from_clipboard_native() -> Result<String, String> {
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    let result = call_static_string_method(&mut env, &class, "readFromClipboard")?;

    if result == "empty" {
        Err("No text in clipboard".to_string())
    } else if result.starts_with("error:") {
        Err(result)
    } else {
        Ok(result)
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
    let vm = get_jvm().ok_or("Failed to get JavaVM")?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;

    let ctx = ndk_context::android_context();
    let context = unsafe { jni::objects::JObject::from_raw(ctx.context().cast()) };

    let class = find_app_class(&mut env, &context, "dev.dioxus.main.MainActivity")
        .ok_or("Failed to find MainActivity class")?;

    // Launch the picker
    let result = call_static_string_method(&mut env, &class, pick_method)?;

    if result.starts_with("error:") {
        return Err(result);
    }

    if result != "picking" {
        return Err(format!("Unexpected pick result: {}", result));
    }

    // Poll for result with timeout
    let max_attempts = 300; // 30 seconds at 100ms intervals
    for _ in 0..max_attempts {
        crate::platform::timer::sleep_ms(100).await;

        // One local-reference frame per poll: this loop runs on a single
        // attached thread and every JNI call leaves references behind;
        // without a frame a slow pick overflows the thread's local
        // reference table, which aborts the process.
        let polled: Result<Result<String, String>, jni::errors::Error> = env
            .with_local_frame(LOCAL_FRAME_CAPACITY, |env| {
                Ok(call_static_string_method(env, &class, poll_method))
            });
        let poll_result = match polled {
            Ok(inner) => inner?,
            Err(e) => return Err(jni_err(&env, e)),
        };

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
}
