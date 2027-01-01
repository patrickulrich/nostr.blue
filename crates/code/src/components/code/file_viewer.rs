//! Code File Viewer Component
//!
//! Pure-Rust syntax highlighted file viewer (`nostrblue_protocol::code_highlight`),
//! wired to synced `CODE_PREFS` (`tab_size`, `line_wrap`), binary content sniffing,
//! clickable `#L{n}` line highlights, raw download, guarded copy timer, and optional
//! `QuickAiDrawer` trigger slot.
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::code_store::CODE_PREFS;
use dioxus::prelude::*;
use nostrblue_protocol::code_highlight::{highlight_code, HighlightedSpan, Language};

fn extract_extension(filename: &str) -> &str {
    filename
        .rsplit_once('.')
        .filter(|(name, _)| !name.is_empty())
        .map(|(_, ext)| ext)
        .unwrap_or("")
}

fn is_binary_extension(filename: &str) -> bool {
    let ext = extract_extension(filename).to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "zip"
            | "tar"
            | "gz"
            | "rar"
            | "7z"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "mp3"
            | "mp4"
            | "wav"
            | "avi"
            | "mov"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "wasm"
    )
}

/// Sniff binary content in the first 8 KiB (NUL bytes or excessive control bytes).
pub fn looks_binary_content(content: &str) -> bool {
    let bytes = content.as_bytes();
    let sample_len = bytes.len().min(8192);
    if sample_len == 0 {
        return false;
    }
    let mut ctrl_count = 0usize;
    for &b in &bytes[..sample_len] {
        if b == 0 {
            return true;
        }
        if b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0c) {
            ctrl_count += 1;
        }
    }
    ctrl_count * 100 / sample_len > 15
}

/// File viewer loading skeleton.
#[component]
pub fn CodeFileViewerSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden animate-pulse",
            div { class: "flex items-center justify-between px-4 py-3 border-b border-border/60",
                div { class: "h-5 w-36 bg-muted rounded" }
                div { class: "h-8 w-24 bg-muted rounded-full" }
            }
            div { class: "p-4 space-y-2",
                for i in 0..18 {
                    div { key: "{i}", class: "flex gap-4",
                        div { class: "w-8 h-4 bg-muted rounded" }
                        div {
                            class: "h-4 bg-muted rounded",
                            style: "width: {40 + (i * 7) % 50}%",
                        }
                    }
                }
            }
        }
    }
}

/// Main syntax-highlighted file viewer component.
#[component]
pub fn CodeFileViewer(
    content: String,
    filename: String,
    #[props(default = "".to_string())] git_ref: String,
    #[props(default = None)] language_override: Option<String>,
    #[props(default = None)] extra_actions: Option<Element>,
) -> Element {
    let mut copied = use_signal(|| false);
    let mut copy_error = use_signal(|| false);
    let mut selected_line = use_signal(|| None::<usize>);
    let copy_guard = use_stale_guard();

    let prefs = CODE_PREFS.read().clone();
    let tab_size = prefs.tab_size.clamp(2, 8);
    let line_wrap = prefs.line_wrap;

    let lang = language_override
        .as_deref()
        .map(Language::detect)
        .filter(|l| *l != Language::Plain)
        .unwrap_or_else(|| Language::detect(&filename));
    const MAX_RENDER_LINES: usize = 2000;
    let is_binary = is_binary_extension(&filename) || looks_binary_content(&content);
    let highlighted = use_memo(use_reactive(
        (&content, &lang, &is_binary),
        move |(src, language, binary)| {
            if binary {
                return Vec::new();
            }
            let truncated_src: String = if src.lines().count() > MAX_RENDER_LINES {
                src.lines()
                    .take(MAX_RENDER_LINES)
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                src
            };
            highlight_code(language, &truncated_src)
        },
    ));

    if is_binary {
        return rsx! {
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
                div { class: "flex items-center justify-between px-4 py-3 bg-muted/40 border-b border-border/60",
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "text-sm font-mono font-medium truncate", "{filename}" }
                        span { class: "text-xs text-muted-foreground px-2 py-0.5 bg-muted rounded-full", "Binary" }
                    }
                    RawFileButton { content: content.clone(), filename: filename.clone() }
                }
                div { class: "flex flex-col items-center justify-center py-12 text-muted-foreground",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center mb-3",
                        icons::FileSheetIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                    }
                    p { class: "text-sm", "Binary file preview not available" }
                }
            }
        };
    }

    let total_lines = content.lines().count();
    let is_truncated = total_lines > MAX_RENDER_LINES;
    let rendered_lines = highlighted.read();
    let line_number_width = total_lines.to_string().len().max(2);
    let code_cell_class = if line_wrap {
        "px-4 py-0 whitespace-pre-wrap break-words"
    } else {
        "px-4 py-0 whitespace-pre"
    };

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            div { class: "flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 bg-muted/40 border-b border-border/60",
                div { class: "flex flex-wrap items-center gap-2 min-w-0",
                    span { class: "text-sm font-mono font-medium truncate", "{filename}" }
                    span { class: "text-[11px] font-medium text-muted-foreground px-2 py-0.5 bg-muted rounded-full",
                        "{lang.id()}"
                    }
                    if !git_ref.is_empty() {
                        span { class: "text-[11px] font-mono text-muted-foreground px-2 py-0.5 bg-muted rounded-full",
                            "{git_ref}"
                        }
                    }
                    span { class: "text-xs text-muted-foreground", "{total_lines} lines" }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    if let Some(extra) = extra_actions {
                        {extra}
                    }
                    RawFileButton { content: content.clone(), filename: filename.clone() }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium bg-muted hover:bg-accent rounded-full transition cursor-pointer",
                        onclick: {
                            let content = content.clone();
                            move |_| {
                                let content = content.clone();
                                let stamp = copy_guard.bump();
                                spawn(async move {
                                    match crate::platform::clipboard::copy_to_clipboard(&content).await {
                                        Ok(_) => {
                                            copy_error.set(false);
                                            copied.set(true);
                                            crate::platform::timer::sleep_ms(2000).await;
                                            if !copy_guard.is_stale(stamp) {
                                                copied.set(false);
                                            }
                                        }
                                        Err(e) => {
                                            log::error!("Clipboard write failed: {}", e);
                                            copied.set(false);
                                            copy_error.set(true);
                                            crate::platform::timer::sleep_ms(2000).await;
                                            if !copy_guard.is_stale(stamp) {
                                                copy_error.set(false);
                                            }
                                        }
                                    }
                                });
                            }
                        },
                        if copied() {
                            icons::CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            span { "Copied" }
                        } else if copy_error() {
                            icons::AlertTriangleIcon { class: "w-3.5 h-3.5 text-destructive".to_string() }
                            span { "Copy failed" }
                        } else {
                            icons::CopyIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Copy" }
                        }
                    }
                }
            }
            div { class: "overflow-x-auto scrollbar-styled",
                pre {
                    class: "text-xs sm:text-sm font-mono leading-relaxed",
                    style: "tab-size: {tab_size}; -moz-tab-size: {tab_size};",
                    code { class: "block",
                        table { class: "w-full border-collapse",
                            tbody {
                                for (i, spans) in rendered_lines.iter().enumerate() {
                                    {
                                        let line_no = i + 1;
                                        let is_selected = *selected_line.read() == Some(line_no);
                                        let row_class = if is_selected {
                                            "bg-blue-500/12"
                                        } else {
                                            "hover:bg-accent/30 transition-colors"
                                        };
                                        rsx! {
                                            tr {
                                                key: "{i}",
                                                id: "L{line_no}",
                                                class: "{row_class}",
                                                td {
                                                    class: "select-none text-right text-muted-foreground px-3 py-0 border-r border-border/50 bg-muted/25 sticky left-0 align-top",
                                                    style: "width: {line_number_width + 2}ch; min-width: {line_number_width + 2}ch",
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full text-right hover:text-primary cursor-pointer",
                                                        title: "Highlight line {line_no}",
                                                        onclick: move |_| {
                                                            let cur = *selected_line.peek();
                                                            selected_line.set(if cur == Some(line_no) { None } else { Some(line_no) });
                                                        },
                                                        "{line_no}"
                                                    }
                                                }
                                                td { class: "{code_cell_class}",
                                                    CodeSpans { spans: spans.clone() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if is_truncated {
                    div { class: "flex items-center gap-2 px-4 py-3 bg-amber-500/10 border-t border-amber-500/20 text-amber-700 dark:text-amber-400 text-xs sm:text-sm",
                        icons::AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span {
                            "Showing first {MAX_RENDER_LINES} of {total_lines} lines. Copy or download Raw for the full file."
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CodeSpans(spans: Vec<HighlightedSpan>) -> Element {
    rsx! {
        for (idx, span) in spans.into_iter().enumerate() {
            if span.kind.css_class().is_empty() {
                span { key: "{idx}", "{span.text}" }
            } else {
                span { key: "{idx}", class: "{span.kind.css_class()}", "{span.text}" }
            }
        }
    }
}

/// Compact syntax-highlighted code viewer for inline cards and previews.
#[component]
pub fn CodeFileViewerCompact(
    content: String,
    #[props(default = 10)] max_lines: usize,
    #[props(default = "".to_string())] language: String,
) -> Element {
    let lang = Language::detect(&language);
    let total_lines = content.lines().count();
    let truncated = total_lines > max_lines;
    let slice: String = content.lines().take(max_lines).collect::<Vec<_>>().join("\n");
    let lines = highlight_code(lang, &slice);
    rsx! {
        div { class: "border border-border/60 rounded-xl overflow-hidden bg-muted/20",
            pre { class: "text-xs sm:text-sm font-mono leading-relaxed p-3.5 overflow-x-auto scrollbar-styled",
                code {
                    for (i, spans) in lines.into_iter().enumerate() {
                        div { key: "{i}", class: "whitespace-pre",
                            CodeSpans { spans }
                        }
                    }
                    if truncated {
                        div { class: "text-muted-foreground text-xs mt-2",
                            "... {total_lines - max_lines} more lines"
                        }
                    }
                }
            }
        }
    }
}

/// Raw file download button.
#[component]
pub fn RawFileButton(content: String, filename: String) -> Element {
    let mut save_error = use_signal(|| false);
    let guard = use_stale_guard();
    let base_class =
        "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium hover:bg-accent rounded-full transition cursor-pointer";
    rsx! {
        button {
            r#type: "button",
            class: if save_error() {
                format!("{base_class} bg-destructive/15 text-destructive")
            } else {
                format!("{base_class} bg-muted")
            },
            title: "Download raw file",
            onclick: {
                let content = content.clone();
                let filename = filename.clone();
                move |_| {
                    let filename = filename.clone();
                    let content = content.clone();
                    let stamp = guard.bump();
                    spawn(async move {
                        save_error.set(false);
                        match crate::platform::download::save_file(
                            &filename,
                            &content,
                            "text/plain;charset=utf-8",
                        ) {
                            Ok(()) => {}
                            Err(e) if e.contains("Save cancelled") => {
                                save_error.set(false);
                            }
                            Err(e) => {
                                log::error!("Download failed for '{}': {}", filename, e);
                                save_error.set(true);
                                crate::platform::timer::sleep_ms(2000).await;
                                if !guard.is_stale(stamp) {
                                    save_error.set(false);
                                }
                            }
                        }
                    });
                }
            },
            icons::DownloadIcon { class: "w-3.5 h-3.5".to_string() }
            span { if save_error() { "Save failed" } else { "Raw" } }
        }
    }
}
