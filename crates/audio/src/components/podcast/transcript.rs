//! Podcast Transcript Component
//!
//! Displays synchronized transcripts for podcast episodes with:
//! - Multiple format support (VTT, SRT, JSON, plain text)
//! - Current line highlighting during playback
//! - Click-to-seek functionality
//! - Language selection when multiple transcripts available
//! - Auto-scroll to current cue
//! - Search/filter functionality
use crate::components::icons;
use crate::services::podcast_index::fetch_transcript_proxied;
use crate::services::podcast_rss::format_duration;
use crate::stores::music_player;
use crate::utils::podcast::TranscriptRef;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use std::collections::HashMap;
use std::sync::Arc;
/// A single transcript cue/line
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptCue {
    /// Start time in seconds
    pub start_time: f64,
    /// End time in seconds
    pub end_time: f64,
    /// The text content
    pub text: String,
    /// Speaker name (if available)
    pub speaker: Option<String>,
}
#[derive(Props, Clone, PartialEq)]
pub struct PodcastTranscriptProps {
    /// Available transcripts
    pub transcripts: Vec<TranscriptRef>,
    /// Current playback position in seconds
    #[props(default = 0.0)]
    pub current_time: f64,
    /// Callback when a cue is clicked (seeks to that time)
    #[props(default)]
    pub on_seek: Option<EventHandler<f64>>,
    /// Show in compact mode
    #[props(default = false)]
    pub compact: bool,
}
fn normalize_transcript_mime(transcript_type: &str) -> String {
    transcript_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Prefer timed transcript formats (`vtt` > `json` > `srt` > `html`) over `text/plain`.
fn transcript_format_priority(transcript_type: &str) -> u8 {
    match normalize_transcript_mime(transcript_type).as_str() {
        "text/vtt" => 0,
        "application/json" => 1,
        "application/x-subrip" | "application/srt" | "text/srt" => 2,
        "text/html" => 3,
        "text/plain" => 4,
        _ => 5,
    }
}

fn transcript_format_badge(transcript_type: &str, rel: Option<&str>) -> String {
    let base = match normalize_transcript_mime(transcript_type).as_str() {
        "text/vtt" => "VTT",
        "application/json" => "JSON",
        "application/x-subrip" | "application/srt" | "text/srt" => "SRT",
        "text/html" => "HTML",
        "text/plain" => "TXT",
        _ => "TEXT",
    };
    if rel.is_some_and(|r| r.eq_ignore_ascii_case("captions")) {
        format!("{base} CC")
    } else {
        base.to_string()
    }
}

fn preferred_transcript_index(transcripts: &[TranscriptRef]) -> usize {
    transcripts
        .iter()
        .enumerate()
        .min_by_key(|(idx, t)| (transcript_format_priority(&t.transcript_type), *idx))
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

/// Podcast transcript viewer with synchronized highlighting
#[component]
pub fn PodcastTranscript(props: PodcastTranscriptProps) -> Element {
    let default_idx = preferred_transcript_index(&props.transcripts);
    let mut selected_lang = use_signal(|| default_idx);
    if props.transcripts.is_empty() {
        return rsx! {
            div { class: "text-center py-4 text-muted-foreground text-sm",
                "No transcripts available for this episode."
            }
        };
    }
    let transcripts = props.transcripts.clone();
    let active_idx = {
        let cur = *selected_lang.read();
        if cur < transcripts.len() { cur } else { default_idx }
    };
    let has_multiple = transcripts.len() > 1;
    let mut lang_counts: HashMap<String, usize> = HashMap::new();
    for tr in &transcripts {
        let lang_key = tr
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Default")
            .to_ascii_lowercase();
        *lang_counts.entry(lang_key).or_insert(0) += 1;
    }
    rsx! {
        div { class: "space-y-3",
            if has_multiple {
                div { class: "flex flex-wrap items-center gap-2 pb-2 border-b border-border",
                    span { class: "text-sm text-muted-foreground", "{tr(\"audio.transcript\")}:" }
                    for (idx , transcript) in transcripts.iter().enumerate() {
                        {
                            let raw_lang = transcript
                                .language
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Default");
                            let duplicate_lang = lang_counts
                                .get(&raw_lang.to_ascii_lowercase())
                                .copied()
                                .unwrap_or(0)
                                > 1;
                            let pill_label = if duplicate_lang {
                                format!(
                                    "{raw_lang} · {}",
                                    transcript_format_badge(
                                        &transcript.transcript_type,
                                        transcript.rel.as_deref(),
                                    )
                                )
                            } else {
                                raw_lang.to_string()
                            };
                            let is_selected = active_idx == idx;
                            let class = if is_selected {
                                "px-2 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground"
                            } else {
                                "px-2 py-1 text-xs font-medium rounded-full bg-muted hover:bg-muted/80 cursor-pointer"
                            };
                            rsx! {
                                button {
                                    key: "{idx}",
                                    r#type: "button",
                                    class: "{class}",
                                    onclick: move |_| selected_lang.set(idx),
                                    "{pill_label}"
                                }
                            }
                        }
                    }
                }
            }
            if let Some(transcript) = transcripts.get(active_idx) {
                TranscriptContent {
                    transcript: transcript.clone(),
                    current_time: props.current_time,
                    on_seek: props.on_seek,
                    compact: props.compact,
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct TranscriptContentProps {
    transcript: ReadSignal<TranscriptRef>,
    #[props(default = 0.0)]
    current_time: f64,
    #[props(default)]
    on_seek: Option<EventHandler<f64>>,
    #[props(default = false)]
    compact: bool,
}
#[component]
fn TranscriptContent(props: TranscriptContentProps) -> Element {
    // Parse cues strictly inside `use_resource` returning `Arc<Vec<TranscriptCue>>`
    // so 4Hz `current_time` updates never re-parse or deep-clone the transcript.
    let parsed_cues = use_resource(move || {
        let tr = props.transcript.read().clone();
        async move {
            let url = tr.url;
            let transcript_type = tr.transcript_type;
            let raw_text: String = {
                #[allow(unused_mut)]
                let mut native_text: Option<String> = None;
                #[cfg(feature = "native")]
                {
                    let cached_id = {
                        let state = crate::stores::downloads::store::DOWNLOADS.peek();
                        state.items.iter().find_map(|item| {
                            if item.track.transcripts.iter().any(|t| t.url == url) {
                                Some(item.id.clone())
                            } else {
                                None
                            }
                        })
                    };
                    if let Some(tid) = cached_id
                        && let Ok(Some(bundle)) =
                            crate::stores::downloads::db::get_offline_bundle(&tid).await
                        && let Some(text) = bundle.transcript_text
                    {
                        native_text = Some(text);
                    }
                    // Try direct SSRF-pinned fetch on native before falling back to `/proxy/fetch`.
                    if native_text.is_none()
                        && let Ok(text) =
                            crate::services::podcast_rss::fetch_transcript_text(&url).await
                    {
                        native_text = Some(text);
                    }
                }
                match native_text {
                    Some(text) => text,
                    None => fetch_transcript_proxied(&url).await?,
                }
            };
            Ok::<Arc<Vec<TranscriptCue>>, String>(Arc::new(parse_transcript(
                &raw_text,
                &transcript_type,
            )))
        }
    });
    let cues_read = parsed_cues.read();
    match &*cues_read {
        Some(Ok(cues)) => {
            let cues = Arc::clone(cues);
            drop(cues_read);
            rsx! {
                TranscriptView {
                    cues,
                    current_time: props.current_time,
                    on_seek: props.on_seek,
                    compact: props.compact,
                }
            }
        }
        Some(Err(e)) => {
            let err = e.clone();
            drop(cues_read);
            rsx! {
                div { class: "text-center py-4 text-destructive text-sm",
                    "Failed to load transcript: {err}"
                }
            }
        }
        None => {
            drop(cues_read);
            rsx! {
                TranscriptSkeleton {}
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct TranscriptViewProps {
    cues: Arc<Vec<TranscriptCue>>,
    #[props(default = 0.0)]
    current_time: f64,
    #[props(default)]
    on_seek: Option<EventHandler<f64>>,
    #[props(default = false)]
    compact: bool,
}
#[component]
fn TranscriptView(props: TranscriptViewProps) -> Element {
    let mut auto_scroll_enabled = use_signal(|| true);
    let mut search_query = use_signal(String::new);
    let mut show_search = use_signal(|| false);
    let prev_idx = use_hook(|| std::cell::RefCell::new(None::<usize>));
    let current_idx = find_current_cue(&props.cues, props.current_time);
    let search_text = search_query.read().to_lowercase();
    let filtered_indices: Vec<usize> = if search_text.is_empty() {
        (0..props.cues.len()).collect()
    } else {
        props
            .cues
            .iter()
            .enumerate()
            .filter(|(_, cue)| {
                cue.text.to_lowercase().contains(&search_text)
                    || cue
                        .speaker
                        .as_ref()
                        .map(|s| s.to_lowercase().contains(&search_text))
                        .unwrap_or(false)
            })
            .map(|(idx, _)| idx)
            .collect()
    };
    let match_count = if search_text.is_empty() {
        0
    } else {
        filtered_indices.len()
    };
    use_effect(use_reactive((&current_idx,), move |(current,)| {
        let auto_scroll = *auto_scroll_enabled.read();
        let previous = *prev_idx.borrow();
        if auto_scroll && current != previous {
            *prev_idx.borrow_mut() = current;
            if let Some(idx) = current {
                let _ = document::eval(&format!(
                    r#"
                    (function() {{
                        const el = document.querySelector('[data-cue-index="{}"]');
                        if (el) {{
                            el.scrollIntoView({{ behavior: 'smooth', block: 'center' }});
                        }}
                    }})();
                    "#,
                    idx,
                ));
            }
        }
    }));
    if props.cues.is_empty() {
        return rsx! {
            div { class: "text-center py-4 text-muted-foreground text-sm", "Transcript is empty." }
        };
    }
    let max_height = if props.compact {
        "max-h-48"
    } else {
        "max-h-96"
    };
    rsx! {
        div { class: "space-y-2",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 flex-1",
                    button {
                        class: if *show_search.read() { "p-1.5 rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition" } else { "p-1.5 rounded-lg hover:bg-muted text-muted-foreground transition" },
                        title: "Toggle search",
                        onclick: move |_| {
                            let new_state = !*show_search.read();
                            show_search.set(new_state);
                            if !new_state {
                                search_query.set(String::new());
                            }
                        },
                        icons::SearchIcon { class: "w-4 h-4" }
                    }
                    if *show_search.read() {
                        div { class: "flex-1 flex items-center gap-2",
                            input {
                                class: "flex-1 px-2 py-1 text-sm bg-muted rounded-lg border border-border focus:outline-hidden focus:ring-1 focus:ring-primary",
                                r#type: "text",
                                placeholder: "Search transcript...",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if match_count > 0 {
                                span { class: "text-xs text-muted-foreground whitespace-nowrap",
                                    "{match_count} matches"
                                }
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    class: "p-1 rounded hover:bg-muted text-muted-foreground",
                                    onclick: move |_| search_query.set(String::new()),
                                    crate::components::icons::XMarkAlt3Icon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }
                button {
                    class: if *auto_scroll_enabled.read() { "flex items-center gap-1.5 px-2 py-1 rounded-lg text-xs font-medium bg-primary/10 text-primary hover:bg-primary/20 transition" } else { "flex items-center gap-1.5 px-2 py-1 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:bg-muted/80 transition" },
                    title: if *auto_scroll_enabled.read() { "Auto-scroll enabled" } else { "Auto-scroll disabled" },
                    onclick: move |_| {
                        let current = *auto_scroll_enabled.read();
                        auto_scroll_enabled.set(!current);
                    },
                    svg {
                        "aria-hidden": "true",
                        class: "w-3.5 h-3.5",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        view_box: "0 0 24 24",
                        path {
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            d: "M19 14l-7 7m0 0l-7-7m7 7V3",
                        }
                    }
                    "Auto"
                }
            }
            div { class: "{max_height} overflow-y-auto space-y-1 pr-2 scrollbar-thin scrollbar-thumb-muted",
                if search_text.is_empty() {
                    for (idx , cue) in props.cues.iter().enumerate() {
                        TranscriptCueItem {
                            key: "{idx}",
                            cue: cue.clone(),
                            is_current: Some(idx) == current_idx,
                            on_click: props.on_seek,
                            compact: props.compact,
                            cue_index: idx,
                            highlight_text: None,
                        }
                    }
                } else {
                    {
                        let highlight = search_query.read().clone();
                        rsx! {
                            if filtered_indices.is_empty() {
                                div { class: "text-center py-4 text-muted-foreground text-sm",
                                    "No matches found for \"{search_query}\""
                                }
                            } else {
                                for idx in filtered_indices.iter() {
                                    if let Some(cue) = props.cues.get(*idx) {
                                        TranscriptCueItem {
                                            key: "{idx}",
                                            cue: cue.clone(),
                                            is_current: Some(*idx) == current_idx,
                                            on_click: props.on_seek,
                                            compact: props.compact,
                                            cue_index: *idx,
                                            highlight_text: Some(highlight.clone()),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Find the index of the currently playing cue
fn find_current_cue(cues: &[TranscriptCue], current_time: f64) -> Option<usize> {
    for (idx, cue) in cues.iter().enumerate() {
        if current_time >= cue.start_time && current_time < cue.end_time {
            return Some(idx);
        }
    }
    let mut last_idx = None;
    for (idx, cue) in cues.iter().enumerate() {
        if cue.start_time <= current_time {
            last_idx = Some(idx);
        } else {
            break;
        }
    }
    last_idx
}
#[derive(Props, Clone, PartialEq)]
struct TranscriptCueItemProps {
    cue: TranscriptCue,
    #[props(default = false)]
    is_current: bool,
    on_click: Option<EventHandler<f64>>,
    #[props(default = false)]
    compact: bool,
    /// Index for auto-scroll targeting
    cue_index: usize,
    /// Text to highlight in search results
    #[props(default)]
    highlight_text: Option<String>,
}
#[component]
fn TranscriptCueItem(props: TranscriptCueItemProps) -> Element {
    let cue = &props.cue;
    let handle_click = {
        let start_time = cue.start_time;
        let on_click = props.on_click;
        move |_| {
            if let Some(handler) = &on_click {
                handler.call(start_time);
            } else {
                music_player::seek_to(start_time);
            }
        }
    };
    let base_class = if props.is_current {
        "flex gap-2 p-2 rounded-lg bg-primary/10 border-l-2 border-primary cursor-pointer hover:bg-primary/15 transition"
    } else {
        "flex gap-2 p-2 rounded-lg hover:bg-muted/50 cursor-pointer transition"
    };
    let timestamp = format_duration(cue.start_time as u64);
    rsx! {
        div {
            class: "{base_class}",
            "data-cue-index": "{props.cue_index}",
            onclick: handle_click,
            span { class: "text-xs text-muted-foreground font-mono shrink-0 w-12", "{timestamp}" }
            div { class: "flex-1 min-w-0",
                if let Some(ref speaker) = cue.speaker {
                    span { class: "text-xs font-semibold text-primary mr-2", "{speaker}:" }
                }
                if let Some(ref highlight) = props.highlight_text {
                    HighlightedText {
                        text: cue.text.clone(),
                        highlight: highlight.clone(),
                        is_current: props.is_current,
                    }
                } else {
                    span { class: if props.is_current { "text-sm text-foreground" } else { "text-sm text-muted-foreground" },
                        "{cue.text}"
                    }
                }
            }
            if props.is_current {
                div {
                    class: "text-primary shrink-0",
                    icons::VolumeIcon { class: "w-5 h-5" }
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct HighlightedTextProps {
    text: String,
    highlight: String,
    is_current: bool,
}
#[component]
fn HighlightedText(props: HighlightedTextProps) -> Element {
    let base_class = if props.is_current {
        "text-sm text-foreground"
    } else {
        "text-sm text-muted-foreground"
    };
    if props.highlight.is_empty() {
        return rsx! {
            span { class: "{base_class}", "{props.text}" }
        };
    }
    let text_lower = props.text.to_lowercase();
    let highlight_lower = props.highlight.to_lowercase();
    let mut lower_to_orig_start: Vec<usize> = Vec::with_capacity(text_lower.len() + 1);
    let mut lower_to_orig_end: Vec<usize> = Vec::with_capacity(text_lower.len() + 1);
    let orig_char_iter = props.text.char_indices();
    let mut lower_char_iter = text_lower.char_indices().peekable();
    for (orig_byte, orig_char) in orig_char_iter {
        let orig_char_lower: String = orig_char.to_lowercase().collect();
        let orig_char_lower_len = orig_char_lower.chars().count();
        let orig_char_end = orig_byte + orig_char.len_utf8();
        for _ in 0..orig_char_lower_len {
            if let Some((_lower_byte, lower_char)) = lower_char_iter.next() {
                let char_byte_len = lower_char.len_utf8();
                for _ in 0..char_byte_len {
                    lower_to_orig_start.push(orig_byte);
                    lower_to_orig_end.push(orig_char_end);
                }
            }
        }
    }
    lower_to_orig_start.push(props.text.len());
    lower_to_orig_end.push(props.text.len());
    let mut parts = Vec::new();
    let mut last_orig_end = 0;
    for (lower_start, matched) in text_lower.match_indices(&highlight_lower) {
        let lower_end = lower_start + matched.len();
        let orig_start = lower_to_orig_start.get(lower_start).copied().unwrap_or(0);
        let orig_end = lower_to_orig_end
            .get(lower_end.saturating_sub(1))
            .copied()
            .unwrap_or(props.text.len());
        if orig_start > last_orig_end
            && let Some(slice) = props.text.get(last_orig_end..orig_start) {
                parts.push((slice.to_string(), false));
            }
        if let Some(slice) = props.text.get(orig_start..orig_end) {
            parts.push((slice.to_string(), true));
        }
        last_orig_end = orig_end;
    }
    if last_orig_end < props.text.len()
        && let Some(slice) = props.text.get(last_orig_end..) {
            parts.push((slice.to_string(), false));
        }
    if parts.is_empty() {
        parts.push((props.text.clone(), false));
    }
    rsx! {
        span { class: "{base_class}",
            for (idx , (part , is_match)) in parts.iter().enumerate() {
                if *is_match {
                    mark {
                        key: "{idx}",
                        class: "bg-yellow-300/50 text-foreground rounded px-0.5",
                        "{part}"
                    }
                } else {
                    span { key: "{idx}", "{part}" }
                }
            }
        }
    }
}
#[component]
pub fn TranscriptSkeleton() -> Element {
    rsx! {
        div { class: "space-y-2 animate-pulse",
            for i in 0..6 {
                div { key: "{i}", class: "flex gap-2 p-2",
                    div { class: "w-12 h-4 bg-muted rounded shrink-0" }
                    div { class: "flex-1 h-4 bg-muted rounded" }
                }
            }
        }
    }
}
/// Parse transcript content based on MIME type (ignoring parameters like `; charset=utf-8`).
fn parse_transcript(content: &str, transcript_type: &str) -> Vec<TranscriptCue> {
    let mime = transcript_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "text/vtt" => parse_vtt(content),
        "application/x-subrip" | "application/srt" | "text/srt" => parse_srt(content),
        "application/json" => parse_json_transcript(content),
        "text/html" => parse_html_transcript(content),
        _ => parse_plain_text(content),
    }
}
/// Strip well-formed inline WebVTT tags (`<b>`, `<i>`, `<c.class>`, `<00:01:02.000>`, `</v>`, etc.)
/// while preserving unmatched literal `<` (e.g. `"2 < 3"`), then decode HTML/VTT entities.
fn strip_vtt_inline_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = input[i + 1..].find('>')
        {
            let tag_inner = &input[i + 1..i + 1 + rel_end];
            // Only strip if it looks like a WebVTT/HTML tag (no inner '<' and valid leading char).
            let starts_tag = tag_inner
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'/' || b.is_ascii_digit());
            if starts_tag && !tag_inner.contains('<') {
                i += rel_end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    decode_html_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_vtt_timing_line(line: &str) -> bool {
    let Some((lhs, rhs)) = line.split_once("-->") else {
        return false;
    };
    parse_vtt_timestamp_strict(lhs.trim()).is_some()
        && parse_vtt_timestamp_strict(rhs.split_whitespace().next().unwrap_or("")).is_some()
}

/// Parse WebVTT format: strips UTF-8 BOM, skips `WEBVTT`/`NOTE`/`STYLE`/`REGION`
/// blocks, parses `<v.class Name>` voice spans, strips inline VTT markup, and
/// decodes VTT/HTML entities.
fn parse_vtt(content: &str) -> Vec<TranscriptCue> {
    let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();

    for block in normalized.split("\n\n") {
        let block_lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let Some(&first) = block_lines.first() else {
            continue;
        };
        let header_token = first.split_whitespace().next().unwrap_or("");
        if header_token == "WEBVTT"
            || header_token == "NOTE"
            || header_token == "STYLE"
            || header_token == "REGION"
        {
            continue;
        }
        let mut idx = 0;
        while idx < block_lines.len() {
            let line = block_lines[idx];
            if let Some((lhs, rhs)) = line.split_once("-->")
                && let Some(start_time) = parse_vtt_timestamp_strict(lhs.trim())
                && let Some(end_time) =
                    parse_vtt_timestamp_strict(rhs.split_whitespace().next().unwrap_or(""))
            {
                let mut text_lines = Vec::new();
                idx += 1;
                while idx < block_lines.len() && !is_vtt_timing_line(block_lines[idx]) {
                    text_lines.push(block_lines[idx]);
                    idx += 1;
                }
                let raw_text = text_lines.join(" ");
                if !raw_text.is_empty() {
                    let (speaker, rest) = extract_speaker(&raw_text);
                    let clean_text = strip_vtt_inline_tags(&rest);
                    if !clean_text.is_empty() {
                        cues.push(TranscriptCue {
                            start_time,
                            end_time,
                            text: clean_text,
                            speaker: speaker.map(|s| decode_html_entities(&s)),
                        });
                    }
                }
                continue;
            }
            idx += 1;
        }
    }
    cues
}

fn parse_vtt_timestamp_strict(ts: &str) -> Option<f64> {
    let trimmed = ts.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        3 => {
            let hours: f64 = parts[0].parse().ok()?;
            let mins: f64 = parts[1].parse().ok()?;
            let secs: f64 = parts[2].replace(',', ".").parse().ok()?;
            if hours.is_finite() && mins.is_finite() && secs.is_finite() && hours >= 0.0 && mins >= 0.0 && secs >= 0.0 {
                Some(hours * 3600.0 + mins * 60.0 + secs)
            } else {
                None
            }
        }
        2 => {
            let mins: f64 = parts[0].parse().ok()?;
            let secs: f64 = parts[1].replace(',', ".").parse().ok()?;
            if mins.is_finite() && secs.is_finite() && mins >= 0.0 && secs >= 0.0 {
                Some(mins * 60.0 + secs)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parse VTT timestamp to seconds
fn parse_vtt_timestamp(ts: &str) -> f64 {
    parse_vtt_timestamp_strict(ts).unwrap_or(0.0)
}
/// Parse SRT format (similar to VTT)
fn parse_srt(content: &str) -> Vec<TranscriptCue> {
    parse_vtt(content)
}
/// Parse JSON transcript format (Podcasting 2.0 `application/json`):
/// - Clamps missing/non-advancing `endTime` to the next segment's `startTime`.
/// - Coalesces consecutive same-speaker word-level / short segments into
///   readable multi-second cues instead of 1 DOM node per word.
fn parse_json_transcript(content: &str) -> Vec<TranscriptCue> {
    #[derive(serde::Deserialize)]
    struct JsonSegment {
        #[serde(rename = "startTime")]
        start_time: Option<f64>,
        #[serde(rename = "endTime")]
        end_time: Option<f64>,
        body: Option<String>,
        speaker: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct JsonTranscript {
        segments: Option<Vec<JsonSegment>>,
    }
    let Ok(transcript) = serde_json::from_str::<JsonTranscript>(content) else {
        return Vec::new();
    };
    let Some(segments) = transcript.segments else {
        return Vec::new();
    };

    let mut raw: Vec<(f64, Option<f64>, String, Option<String>)> = Vec::with_capacity(segments.len());
    for s in segments {
        let Some(start) = s.start_time.filter(|t| t.is_finite() && *t >= 0.0) else {
            continue;
        };
        let Some(body) = s.body else {
            continue;
        };
        let trimmed = body.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.is_empty() {
            continue;
        }
        let end = s
            .end_time
            .filter(|t| t.is_finite() && *t > start);
        let speaker = s
            .speaker
            .map(|sp| sp.trim().to_string())
            .filter(|sp| !sp.is_empty());
        raw.push((start, end, trimmed, speaker));
    }

    let mut resolved: Vec<TranscriptCue> = Vec::with_capacity(raw.len());
    for idx in 0..raw.len() {
        let (start, end_opt, ref text, ref speaker) = raw[idx];
        let next_start = raw.get(idx + 1).map(|n| n.0);
        let end_time = match end_opt {
            Some(e) => e,
            None => match next_start {
                Some(ns) if ns > start => ns,
                _ => start + 5.0,
            },
        };
        resolved.push(TranscriptCue {
            start_time: start,
            end_time,
            text: text.clone(),
            speaker: speaker.clone(),
        });
    }

    // Coalesce consecutive same-speaker short/word-level segments into readable cues.
    const MAX_COALESCED_DURATION_SECS: f64 = 12.0;
    const MIN_SENTENCE_BREAK_SECS: f64 = 4.0;
    const MAX_GAP_SECS: f64 = 1.5;
    const MAX_COALESCED_CHARS: usize = 220;

    let mut coalesced: Vec<TranscriptCue> = Vec::new();
    for cue in resolved {
        let can_merge = coalesced.last().is_some_and(|prev| {
            let same_speaker = prev.speaker == cue.speaker;
            let gap = cue.start_time - prev.end_time;
            let combined_dur = cue.end_time - prev.start_time;
            let combined_len = prev.text.len() + 1 + cue.text.len();
            let prev_dur = prev.end_time - prev.start_time;
            let prev_ends_sentence = prev.text.ends_with(['.', '!', '?']);
            let looks_like_fragment = prev.text.split_whitespace().count() <= 4
                || cue.text.split_whitespace().count() <= 4
                || prev_dur < MIN_SENTENCE_BREAK_SECS;
            same_speaker
                && looks_like_fragment
                && (-0.25..=MAX_GAP_SECS).contains(&gap)
                && combined_dur <= MAX_COALESCED_DURATION_SECS
                && combined_len <= MAX_COALESCED_CHARS
                && !(prev_ends_sentence && prev_dur >= MIN_SENTENCE_BREAK_SECS)
        });
        if can_merge {
            if let Some(prev) = coalesced.last_mut() {
                if !cue.text.starts_with([',', '.', '!', '?', ';', ':']) {
                    prev.text.push(' ');
                }
                prev.text.push_str(&cue.text);
                prev.end_time = prev.end_time.max(cue.end_time);
            }
        } else {
            coalesced.push(cue);
        }
    }
    coalesced
}
/// Parse plain text (one line = one cue, no timing)
fn parse_plain_text(content: &str) -> Vec<TranscriptCue> {
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(idx, line)| TranscriptCue {
            start_time: idx as f64 * 5.0,
            end_time: (idx + 1) as f64 * 5.0,
            text: line.trim().to_string(),
            speaker: None,
        })
        .collect()
}

/// Remove `<tag ...>...</tag>` blocks (case-insensitive) such as `<script>` and `<style>`.
fn strip_html_tag_blocks(input: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after_open = &lower[start + open_pat.len()..];
        if let Some(close_rel) = after_open.find(&close_pat) {
            let after_close_tag = &after_open[close_rel + close_pat.len()..];
            if let Some(gt) = after_close_tag.find('>') {
                let skip = start + open_pat.len() + close_rel + close_pat.len() + gt + 1;
                rest = &rest[skip..];
                continue;
            }
        }
        // Unclosed block: drop remainder safely.
        break;
    }
    out
}

/// Decode common HTML entities and numeric character references in transcript text.
fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let rest = &input[idx + 1..];
        if let Some(semi) = rest.find(';').filter(|&p| p <= 12) {
            let entity = &rest[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" | "#39" | "#x27" | "#X27" => Some("'".to_string()),
                "nbsp" => Some(" ".to_string()),
                "mdash" => Some("\u{2014}".to_string()),
                "ndash" => Some("\u{2013}".to_string()),
                "hellip" => Some("\u{2026}".to_string()),
                s if s.starts_with("#x") || s.starts_with("#X") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                s if s.starts_with('#') => s[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(replacement) = decoded {
                out.push_str(&replacement);
                let end = idx + 1 + semi + 1;
                while let Some(&(next_i, _)) = chars.peek() {
                    if next_i < end {
                        chars.next();
                    } else {
                        break;
                    }
                }
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Strip HTML tags from a fragment and collapse runs of whitespace.
fn html_fragment_to_plain_text(fragment: &str) -> String {
    let mut text = String::with_capacity(fragment.len());
    let mut in_tag = false;
    for ch in fragment.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    decode_html_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse Podcasting 2.0 `text/html` transcripts safely into plain-text cues.
///
/// Supports the Podcasting 2.0 HTML transcript pattern (`<cite>Speaker:</cite>`,
/// `<time>0:15</time>`, `<p>...</p>`) as well as generic `<p>`/`<div>`/`<li>`/`<br>`
/// HTML documents while stripping `<script>`/`<style>` blocks and decoding entities.
fn parse_html_transcript(content: &str) -> Vec<TranscriptCue> {
    let no_scripts = strip_html_tag_blocks(content, "script");
    let cleaned = strip_html_tag_blocks(&no_scripts, "style");

    // Tokenize into `(tag_lower, is_close)` and text spans so `<cite>`, `<time>`,
    // and block separators (`<p>`, `<div>`, `<li>`, `<br>`, `<h1..6>`) are handled accurately.
    let mut cues: Vec<TranscriptCue> = Vec::new();
    let mut pending_speaker: Option<String> = None;
    let mut pending_time: Option<f64> = None;
    let mut current_buf = String::new();
    let mut capture_mode: Option<&'static str> = None; // Some("cite") | Some("time")
    let mut capture_buf = String::new();

    let flush_cue = |buf: &mut String,
                         speaker: &mut Option<String>,
                         time: &mut Option<f64>,
                         cues: &mut Vec<TranscriptCue>| {
        let plain = decode_html_entities(buf)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        buf.clear();
        if plain.is_empty() {
            return;
        }
        let (inline_speaker, text) = if speaker.is_some() {
            (speaker.take(), plain)
        } else {
            extract_speaker(&plain)
        };
        if text.is_empty() {
            return;
        }
        let idx = cues.len();
        let start_time = time.take().unwrap_or_else(|| {
            cues.last()
                .map(|prev| prev.end_time)
                .unwrap_or(idx as f64 * 5.0)
        });
        cues.push(TranscriptCue {
            start_time,
            end_time: start_time + 5.0,
            text,
            speaker: inline_speaker,
        });
    };

    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = cleaned[i..].find('>')
        {
            let raw_tag = cleaned[i + 1..i + rel_end].trim();
            i += rel_end + 1;
            let is_close = raw_tag.starts_with('/');
            let tag_name = raw_tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            match (tag_name.as_str(), is_close) {
                ("cite", false) => {
                    flush_cue(&mut current_buf, &mut pending_speaker, &mut pending_time, &mut cues);
                    capture_mode = Some("cite");
                    capture_buf.clear();
                }
                ("cite", true) => {
                    if capture_mode == Some("cite") {
                        let s = html_fragment_to_plain_text(&capture_buf)
                            .trim_end_matches(':')
                            .trim()
                            .to_string();
                        if !s.is_empty() {
                            pending_speaker = Some(s);
                        }
                        capture_mode = None;
                        capture_buf.clear();
                    }
                }
                ("time", false) => {
                    capture_mode = Some("time");
                    capture_buf.clear();
                }
                ("time", true) => {
                    if capture_mode == Some("time") {
                        let ts = html_fragment_to_plain_text(&capture_buf);
                        if ts.contains(':') {
                            pending_time = Some(parse_vtt_timestamp(&ts));
                        } else if let Ok(secs) = ts.parse::<f64>()
                            && secs.is_finite()
                            && secs >= 0.0
                        {
                            pending_time = Some(secs);
                        }
                        capture_mode = None;
                        capture_buf.clear();
                    }
                }
                ("p" | "div" | "li" | "br" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", _) => {
                    if capture_mode.is_none() {
                        flush_cue(
                            &mut current_buf,
                            &mut pending_speaker,
                            &mut pending_time,
                            &mut cues,
                        );
                    }
                }
                _ => {
                    if capture_mode.is_none() {
                        current_buf.push(' ');
                    }
                }
            }
            continue;
        }
        // Advance one UTF-8 char.
        let ch = cleaned[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        if capture_mode.is_some() {
            capture_buf.push(ch);
        } else {
            current_buf.push(ch);
        }
    }
    flush_cue(&mut current_buf, &mut pending_speaker, &mut pending_time, &mut cues);

    // Refine each cue's end_time when the following cue carries an explicit later timestamp.
    for idx in 0..cues.len().saturating_sub(1) {
        let next_start = cues[idx + 1].start_time;
        if next_start > cues[idx].start_time {
            cues[idx].end_time = next_start;
        }
    }
    cues
}
/// Extract speaker name from VTT voice tag (`<v Name>` or `<v.class1.class2 Name>`)
/// or `"Speaker: "` prefix.
fn extract_speaker(text: &str) -> (Option<String>, String) {
    if let Some(after_v) = text.strip_prefix("<v")
        && let Some(end_tag) = after_v.find('>')
    {
        let header = &after_v[..end_tag];
        // Valid voice span begins with whitespace (`<v Name>`) or `.class` (`<v.host Name>`).
        let valid_v = header.starts_with([' ', '\t']) || header.starts_with('.');
        if valid_v
            && let Some(ws_pos) = header.find([' ', '\t'])
        {
            let speaker = header[ws_pos..].trim();
            if !speaker.is_empty() {
                let rest = &after_v[end_tag + 1..];
                let clean = rest.replace("</v>", "").trim().to_string();
                return (Some(speaker.to_string()), clean);
            }
        }
    }
    if let Some(colon_pos) = text.find(": ") {
        let potential_speaker = &text[..colon_pos];
        let word_count = potential_speaker.split_whitespace().count();
        let is_sentence_start = potential_speaker.starts_with("The ")
            || potential_speaker.starts_with("A ")
            || potential_speaker.starts_with("This ")
            || potential_speaker.starts_with("That ")
            || potential_speaker.starts_with("It ");
        if potential_speaker.len() < 40 && word_count <= 4 && !is_sentence_start {
            return (
                Some(potential_speaker.to_string()),
                text[colon_pos + 2..].to_string(),
            );
        }
    }
    (None, text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_transcript_supports_text_html_with_speakers_times_and_sanitization() {
        let html = r#"
            <html><head><style>.x { color: red; }</style><script>alert(1)</script></head>
            <body>
                <cite>Alice:</cite> <time>00:01:05</time>
                <p>Welcome &amp; thanks for listening!</p>
                <cite>Bob</cite> <time>00:02:10</time>
                <p>Glad to be here.</p>
            </body></html>
        "#;
        let cues = parse_transcript(html, "text/html; charset=utf-8");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].speaker.as_deref(), Some("Alice"));
        assert_eq!(cues[0].start_time, 65.0);
        assert_eq!(cues[0].end_time, 130.0);
        assert_eq!(cues[0].text, "Welcome & thanks for listening!");
        assert_eq!(cues[1].speaker.as_deref(), Some("Bob"));
        assert_eq!(cues[1].start_time, 130.0);
        assert_eq!(cues[1].text, "Glad to be here.");
        assert!(!cues.iter().any(|c| c.text.contains("alert")));
        assert!(!cues.iter().any(|c| c.text.contains("color: red")));
    }

    #[test]
    fn parse_transcript_supports_srt_and_parameterized_vtt_mime() {
        let srt = "1\n00:00:01,000 --> 00:00:04,500\nHost: Hello SRT\n";
        let srt_cues = parse_transcript(srt, "application/srt");
        assert_eq!(srt_cues.len(), 1);
        assert_eq!(srt_cues[0].start_time, 1.0);
        assert_eq!(srt_cues[0].end_time, 4.5);
        assert_eq!(srt_cues[0].speaker.as_deref(), Some("Host"));
        assert_eq!(srt_cues[0].text, "Hello SRT");

        let vtt = "WEBVTT\n\n00:00:02.000 --> 00:00:05.000\n<v Jane>Hello VTT</v>\n";
        let vtt_cues = parse_transcript(vtt, "text/vtt; charset=utf-8");
        assert_eq!(vtt_cues.len(), 1);
        assert_eq!(vtt_cues[0].speaker.as_deref(), Some("Jane"));
        assert_eq!(vtt_cues[0].text, "Hello VTT");
    }

    #[test]
    fn parse_vtt_skips_note_style_region_and_supports_class_voice_and_entities() {
        let vtt = "\u{FEFF}WEBVTT\n\n\
            NOTE\n00:00:00.000 --> 00:00:01.000\nShould not be parsed as a cue\n\n\
            STYLE\n::cue { color: white; }\n\n\
            REGION\nid:top\n\n\
            00:00:02.000 --> 00:00:05.500\n\
            <v.host.loud Alice Smith>Hello <b>world</b> &amp; 2 < 3!</v>\n";
        let cues = parse_transcript(vtt, "text/vtt");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].speaker.as_deref(), Some("Alice Smith"));
        assert_eq!(cues[0].text, "Hello world & 2 < 3!");
        assert_eq!(cues[0].start_time, 2.0);
        assert_eq!(cues[0].end_time, 5.5);
    }

    #[test]
    fn parse_json_transcript_coalesces_word_segments_and_clamps_missing_endtime() {
        let json = r#"{
            "segments": [
                {"startTime": 0.0, "body": "Hello", "speaker": "Alice"},
                {"startTime": 0.5, "endTime": 1.0, "body": "world", "speaker": "Alice"},
                {"startTime": 1.0, "endTime": 1.6, "body": "today.", "speaker": "Alice"},
                {"startTime": 2.0, "endTime": 3.0, "body": "Hi", "speaker": "Bob"},
                {"startTime": 3.1, "body": "Alice!", "speaker": "Bob"}
            ]
        }"#;
        let cues = parse_transcript(json, "application/json");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].speaker.as_deref(), Some("Alice"));
        assert_eq!(cues[0].text, "Hello world today.");
        assert_eq!(cues[0].start_time, 0.0);
        assert_eq!(cues[0].end_time, 1.6);
        assert_eq!(cues[1].speaker.as_deref(), Some("Bob"));
        assert_eq!(cues[1].text, "Hi Alice!");
        assert_eq!(cues[1].start_time, 2.0);
        assert_eq!(cues[1].end_time, 8.1);
    }

    #[test]
    fn preferred_transcript_prefers_timed_formats_over_plain_text() {
        let refs = vec![
            TranscriptRef {
                url: "https://example.com/a.txt".into(),
                transcript_type: "text/plain".into(),
                language: Some("en".into()),
                rel: None,
            },
            TranscriptRef {
                url: "https://example.com/a.srt".into(),
                transcript_type: "application/srt".into(),
                language: Some("en".into()),
                rel: None,
            },
            TranscriptRef {
                url: "https://example.com/a.vtt".into(),
                transcript_type: "text/vtt".into(),
                language: Some("en".into()),
                rel: Some("captions".into()),
            },
        ];
        assert_eq!(preferred_transcript_index(&refs), 2);
        assert_eq!(transcript_format_badge("text/vtt", Some("captions")), "VTT CC");
    }
}
