//! Mobile-specific platform utilities (Android).
//!
//! The JNI mechanics every call needs — the cached VM, the local-reference
//! frame, exception clearing, the null-checked string read, the application
//! context and the `MainActivity` lookup — live in
//! [`super::android_jni`]. This module is the list of Android features the
//! rest of the crate calls.

use base64::Engine;

use crate::platform::android_jni::{
    app_context, call_static_string_method, call_static_string_method_with_string_arg,
    call_static_void_method, jni_err, main_activity_class, read_optional_java_string,
    require_java_string, with_attached_env, LOCAL_FRAME_CAPACITY, MAIN_ACTIVITY_CLASS,
};

/// Still reached through this module by the code that predates the bridge.
pub use crate::platform::android_jni::{clear_pending_exception, find_app_class, get_jvm};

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
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("JNI attach failed: {}", e))?;
    let context = app_context();
    // The class reference lives in the attach scope's frame and is reused by
    // every poll below; each poll opens its own frame for what it creates.
    let class = find_app_class(&mut env, &context, MAIN_ACTIVITY_CLASS)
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
