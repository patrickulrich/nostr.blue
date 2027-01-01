//! Reusable cross-platform Read-Aloud Text-to-Speech (TTS) button.
//!
//! Backed by `nostrblue_platform::tts` (Web Speech API on Web, pure AOSP
//! `TextToSpeech` on Android, hidden automatically on unsupported Desktop).

use crate::components::icons::{VolumeIcon, VolumeXIcon};
use crate::hooks::use_stale_guard;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::platform::tts;
use dioxus::prelude::*;
use regex::Regex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

/// Process-wide active utterance counter so unmounting a non-active button
/// never cuts off speech started by another component.
static ACTIVE_TTS_UTTERANCE: AtomicU64 = AtomicU64::new(0);

static FENCED_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)(?:```[^\n]*\n.*?```|~~~[^\n]*\n.*?~~~)").expect("fenced code regex"));
static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>"')\]]+"#).expect("url regex"));
static NOSTR_BECH32_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:nostr:)?\b(?:npub1|nprofile1|note1|nevent1|naddr1)[a-z0-9]{16,}\b")
        .expect("nostr bech32 regex")
});
static WIKILINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("wikilink regex"));
static HTML_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]+>").expect("html tag regex"));

/// Clean Markdown, Djot/wiki links, fenced code blocks, raw URLs, HTML tags,
/// and Nostr bech32 URIs into natural spoken prose.
pub fn prepare_text_for_speech(title: Option<&str>, body: &str) -> String {
    let without_code = FENCED_CODE_RE.replace_all(body, " ");
    let with_wiki_labels = WIKILINK_RE.replace_all(&without_code, |caps: &regex::Captures| {
        caps.get(2)
            .or_else(|| caps.get(1))
            .map(|m| m.as_str().trim())
            .unwrap_or("")
            .to_string()
    });
    let without_nostr = NOSTR_BECH32_RE.replace_all(&with_wiki_labels, " ");
    let without_urls = URL_RE.replace_all(&without_nostr, " ");
    let without_html = HTML_TAG_RE.replace_all(&without_urls, " ");
    let cleaned_body = tts::strip_markdown_for_speech(&without_html);

    let cleaned_title = title
        .map(tts::strip_markdown_for_speech)
        .filter(|t| !t.is_empty());

    match (cleaned_title, cleaned_body.is_empty()) {
        (Some(t), true) => t,
        (Some(t), false) => {
            // Avoid reading the title twice when the body already opens with it.
            let lower_body = cleaned_body.to_lowercase();
            let lower_title = t.to_lowercase();
            if lower_body.starts_with(&lower_title) {
                cleaned_body
            } else if t.ends_with(['.', '!', '?']) {
                format!("{t} {cleaned_body}")
            } else {
                format!("{t}. {cleaned_body}")
            }
        }
        (None, _) => cleaned_body,
    }
}

/// Fast, zero-regex render check that determines whether `title` or `text`
/// likely contains speakable words, deferring the 5-regex `prepare_text_for_speech`
/// pipeline until the user actually clicks Read Aloud.
fn has_likely_speakable_text(title: Option<&str>, text: &str) -> bool {
    if title.is_some_and(|t| t.chars().any(char::is_alphanumeric)) {
        return true;
    }
    text.split_whitespace().any(|word| {
        !word.starts_with("http://")
            && !word.starts_with("https://")
            && !word.starts_with("nostr:")
            && !word.starts_with('#')
            && word.chars().any(char::is_alphanumeric)
    })
}

/// Play/Stop Read-Aloud TTS toggle button.
///
/// Automatically hides itself on platforms where `platform::tts::is_supported_sync()`
/// returns `false` (e.g. Desktop). Stops any utterance it owns on unmount via
/// `spawn_forever_catch_unwind`.
#[component]
pub fn ReadAloudButton(
    /// Raw text or Markdown body to clean and read aloud.
    text: String,
    /// Optional title prepended before the body when speaking.
    #[props(default)]
    title: Option<String>,
    /// Compact icon-only presentation for dense toolbars and note action bars.
    #[props(default = false)]
    compact: bool,
    /// Optional additional Tailwind classes.
    #[props(default)]
    class: Option<String>,
) -> Element {
    // Platform capability is constant for the lifetime of the session, so
    // returning early here respects Rules of Hooks while allocating zero hooks
    // on unsupported platforms (e.g. Desktop).
    if !tts::is_supported_sync() {
        return rsx! {};
    }

    rsx! {
        ReadAloudButtonInner {
            text,
            title,
            compact,
            class,
        }
    }
}

#[component]
fn ReadAloudButtonInner(
    text: String,
    title: Option<String>,
    compact: bool,
    class: Option<String>,
) -> Element {
    let mut is_speaking = use_signal(|| false);
    let mut owned_utterance = use_signal(|| Option::<u64>::None);
    let speak_guard = use_stale_guard();

    use_drop(move || {
        if *is_speaking.peek()
            && let Some(mine) = *owned_utterance.peek()
            && ACTIVE_TTS_UTTERANCE.load(Ordering::Relaxed) == mine
        {
            spawn_forever_catch_unwind("tts_stop_on_drop", async {
                tts::stop();
            });
        }
    });

    if !has_likely_speakable_text(title.as_deref(), &text) {
        return rsx! {};
    }

    let speaking_now = *is_speaking.read();
    let base_cls = if compact {
        if speaking_now {
            "inline-flex items-center justify-center p-2 rounded-full bg-primary/12 text-primary transition cursor-pointer shrink-0"
        } else {
            "inline-flex items-center justify-center p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0"
        }
    } else if speaking_now {
        "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-xs font-medium bg-primary/12 text-primary transition cursor-pointer shrink-0"
    } else {
        "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0"
    };
    let final_cls = match class {
        Some(ref extra) if !extra.is_empty() => format!("{base_cls} {extra}"),
        _ => base_cls.to_string(),
    };

    let title_for_click = title;
    let text_for_click = text;
    let on_toggle = move |e: MouseEvent| {
        e.stop_propagation();
        if *is_speaking.peek() {
            speak_guard.bump();
            is_speaking.set(false);
            owned_utterance.set(None);
            tts::stop();
            return;
        }
        let payload = prepare_text_for_speech(title_for_click.as_deref(), &text_for_click);
        if payload.is_empty() {
            return;
        }
        let stamp = speak_guard.bump();
        let utterance_id = ACTIVE_TTS_UTTERANCE.fetch_add(1, Ordering::Relaxed) + 1;
        owned_utterance.set(Some(utterance_id));
        is_speaking.set(true);
        spawn(async move {
            let _ = tts::speak_and_wait(&payload).await;
            if !speak_guard.is_stale(stamp) {
                is_speaking.set(false);
                if *owned_utterance.peek() == Some(utterance_id) {
                    owned_utterance.set(None);
                }
            }
        });
    };

    rsx! {
        button {
            r#type: "button",
            class: "{final_cls}",
            title: if speaking_now { "Stop reading aloud" } else { "Read aloud" },
            aria_label: if speaking_now { "Stop reading aloud" } else { "Read aloud" },
            aria_pressed: if speaking_now { "true" } else { "false" },
            onclick: on_toggle,
            if speaking_now {
                VolumeXIcon { class: "w-4 h-4".to_string() }
                if !compact {
                    span { "Stop" }
                }
            } else {
                VolumeIcon { class: "w-4 h-4".to_string() }
                if !compact {
                    span { "Listen" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{has_likely_speakable_text, prepare_text_for_speech};

    #[test]
    fn fast_speakable_check_skips_link_and_hashtag_only_notes() {
        assert!(!has_likely_speakable_text(None, "   "));
        assert!(!has_likely_speakable_text(
            None,
            "https://example.com/pic.jpg #nostr nostr:npub1qqqqqqqq"
        ));
        assert!(has_likely_speakable_text(Some("Photo"), "https://example.com/pic.jpg"));
        assert!(has_likely_speakable_text(None, "https://example.com/pic.jpg Nice view!"));
    }

    #[test]
    fn strips_urls_bech32_code_blocks_and_wikilinks() {
        let md = concat!(
            "Read [[Bitcoin|digital cash]] and see https://example.com/demo.\n\n",
            "```rust\nfn secret() {}\n```\n\n",
            "Mention nostr:npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq2s8s0x **now**."
        );
        let spoken = prepare_text_for_speech(Some("Overview"), md);
        assert_eq!(spoken, "Overview. Read digital cash and see Mention now.");
        assert!(!spoken.contains("https://"));
        assert!(!spoken.contains("npub1"));
        assert!(!spoken.contains("secret"));
    }

    #[test]
    fn avoids_repeating_title_when_body_starts_with_it() {
        let spoken = prepare_text_for_speech(Some("Hello World"), "# Hello World\nGreat news.");
        assert_eq!(spoken, "Hello World Great news.");
    }
}
