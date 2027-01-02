//! Cross-platform Text-to-Speech (TTS) abstraction.
//!
//! - **Web (`feature = "web"`)**: Uses `window.speechSynthesis`.
//! - **Android (`feature = "mobile_platform"`)**: Pure AOSP `android.speech.tts.TextToSpeech`
//!   via `MainActivity.speakText` / `MainActivity.stopSpeaking` (zero GMS).
//! - **Desktop (`feature = "desktop"`)**: Reports unsupported cleanly so UI hides/disables
//!   the Read Aloud affordance rather than silently no-oping.

/// Strip common Markdown syntax so TTS engines read natural prose instead of
/// punctuation tokens ("asterisk", "bracket", URLs).
pub fn strip_markdown_for_speech(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    while i < len {
        // Image `![alt](url)` -> alt; Link `[label](url)` -> label
        if chars[i] == '!' && i + 1 < len && chars[i + 1] == '[' {
            i += 1;
            continue;
        }
        if chars[i] == '['
            && let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']')
        {
            let close_idx = i + 1 + close_bracket;
            if close_idx + 1 < len
                && chars[close_idx + 1] == '('
                && let Some(close_paren) = chars[close_idx + 2..].iter().position(|&c| c == ')')
            {
                for &c in &chars[i + 1..close_idx] {
                    if !matches!(c, '*' | '_' | '`' | '~') {
                        out.push(c);
                    }
                }
                i = close_idx + 2 + close_paren + 1;
                continue;
            }
        }
        let ch = chars[i];
        if matches!(ch, '*' | '_' | '`' | '~' | '#' | '>') {
            if !out.ends_with(' ') && !out.is_empty() && matches!(ch, '#' | '>') {
                out.push(' ');
            }
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Synchronously check whether spoken TTS output is supported on the current
/// platform/browser (cached after the first check on Web WASM — zero `eval`).
pub fn is_supported_sync() -> bool {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use std::sync::OnceLock;
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        *SUPPORTED.get_or_init(|| {
            web_sys::window()
                .and_then(|win| {
                    js_sys::Reflect::has(
                        win.as_ref(),
                        &wasm_bindgen::JsValue::from_str("speechSynthesis"),
                    )
                    .ok()
                })
                .unwrap_or(false)
        })
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        false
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

/// Whether spoken TTS output is supported on the current platform/browser.
pub async fn is_supported() -> bool {
    is_supported_sync()
}

/// Speak `text` aloud (flushing any active utterance).
pub fn speak(text: &str) -> Result<(), String> {
    let cleaned = strip_markdown_for_speech(text);
    if cleaned.is_empty() {
        return Ok(());
    }
    #[cfg(feature = "web")]
    {
        let encoded = crate::editor_dom::js_string_literal(&cleaned);
        let script = format!(
            "if (window.speechSynthesis) {{ window.speechSynthesis.cancel(); window.speechSynthesis.speak(new SpeechSynthesisUtterance({encoded})); }}"
        );
        let _ = dioxus::document::eval(&script);
        Ok(())
    }
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, read_java_string, with_attached_env};
        use jni::objects::JValue;

        let res = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_text = env.new_string(&cleaned).map_err(|e| jni_err(env, e))?;
            let obj = env
                .call_static_method(
                    cls,
                    "speakText",
                    "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(context), JValue::Object(&j_text)],
                )
                .map_err(|e| jni_err(env, e))?
                .l()
                .map_err(|e| jni_err(env, e))?;
            read_java_string(env, "speakText", &obj)
        })?;
        if res == "ok" {
            Ok(())
        } else if let Some(msg) = res.strip_prefix("error:") {
            Err(msg.to_string())
        } else {
            Err(format!("Unexpected speakText response: {res}"))
        }
    }
    #[cfg(feature = "desktop")]
    {
        Err("Read aloud is not supported on this platform".to_string())
    }
}

/// Speak `text` aloud and await natural completion (or cancellation via [`stop`]).
///
/// - On Web, pins the `SpeechSynthesisUtterance` on `window.__nbTtsUtterance` so
///   Chromium GC never drops `onend`/`onerror` mid-speech.
/// - On Android, blocks a Tokio blocking worker on `UtteranceProgressListener`.
pub async fn speak_and_wait(text: &str) -> Result<(), String> {
    let cleaned = strip_markdown_for_speech(text);
    if cleaned.is_empty() {
        return Ok(());
    }
    #[cfg(feature = "web")]
    {
        let encoded = crate::editor_dom::js_string_literal(&cleaned);
        let script = format!(
            r#"
            return new Promise((resolve) => {{
                if (!window.speechSynthesis) {{ resolve("unsupported"); return; }}
                if (typeof window.__nbTtsResolve === "function") {{
                    try {{ window.__nbTtsResolve("cancelled"); }} catch (_) {{}}
                }}
                window.speechSynthesis.cancel();
                const u = new SpeechSynthesisUtterance({encoded});
                window.__nbTtsUtterance = u;
                let done = false;
                const finish = (status) => {{
                    if (done) return;
                    done = true;
                    if (window.__nbTtsUtterance === u) window.__nbTtsUtterance = null;
                    if (window.__nbTtsResolve === finish) window.__nbTtsResolve = null;
                    resolve(status);
                }};
                window.__nbTtsResolve = finish;
                u.onend = () => finish("done");
                u.onerror = () => finish("error");
                window.speechSynthesis.speak(u);
            }});
            "#
        );
        let _ = dioxus::document::eval(&script).await;
        Ok(())
    }
    #[cfg(feature = "mobile_platform")]
    {
        tokio::task::spawn_blocking(move || {
            use crate::android_jni::{jni_err, main_activity_class, read_java_string, with_attached_env};
            use jni::objects::JValue;

            let res = with_attached_env(|env, context| {
                let cls = main_activity_class(env, context)?;
                let j_text = env.new_string(&cleaned).map_err(|e| jni_err(env, e))?;
                let obj = env
                    .call_static_method(
                        cls,
                        "speakTextAndWait",
                        "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
                        &[JValue::Object(context), JValue::Object(&j_text)],
                    )
                    .map_err(|e| jni_err(env, e))?
                    .l()
                    .map_err(|e| jni_err(env, e))?;
                read_java_string(env, "speakTextAndWait", &obj)
            })?;
            if res == "ok" {
                Ok(())
            } else if let Some(msg) = res.strip_prefix("error:") {
                Err(msg.to_string())
            } else {
                Err(format!("Unexpected speakTextAndWait response: {res}"))
            }
        })
        .await
        .map_err(|e| format!("TTS blocking task failed: {e}"))?
    }
    #[cfg(feature = "desktop")]
    {
        Err("Read aloud is not supported on this platform".to_string())
    }
}

/// Immediately stop any active speech output.
///
/// Safe to invoke directly inside Dioxus `use_drop` (no scope-bound `spawn`).
pub fn stop() {
    #[cfg(feature = "web")]
    {
        let _ = dioxus::document::eval(
            "if (window.speechSynthesis) { window.speechSynthesis.cancel(); } if (typeof window.__nbTtsResolve === 'function') { try { window.__nbTtsResolve('stopped'); } catch (_) {} }",
        );
    }
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::{jni_err, main_activity_class, with_attached_env};
        use jni::objects::JValue;

        let _ = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let _ = env
                .call_static_method(
                    cls,
                    "stopSpeaking",
                    "(Landroid/content/Context;)Ljava/lang/String;",
                    &[JValue::Object(context)],
                )
                .map_err(|e| jni_err(env, e))?;
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::strip_markdown_for_speech;

    #[test]
    fn strips_formatting_links_and_extra_whitespace() {
        let md = "### Step 1\nSimmer **2 cups** of _broth_ with [fresh basil](https://example.com/basil) and `salt`.";
        assert_eq!(
            strip_markdown_for_speech(md),
            "Step 1 Simmer 2 cups of broth with fresh basil and salt."
        );
    }
}
