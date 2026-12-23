//! Cross-platform, format-aware Wiki Download Menu Component.
//!
//! Works across Web, Desktop, and Android via `platform::download::save_file`:
//! - Download Native Source (`.dj` for Djot, `.adoc` for AsciiDoc, `.md` for Markdown)
//! - Download as Markdown (`.md`) — converts AsciiDoc cleanly, never corrupting Djot
//! - Print / Save as PDF (Web)
use crate::components::icons::{ChevronDownIcon, DownloadIcon, FileTextIcon, PrinterIcon};
use crate::platform::download;
use crate::stores::wiki_store::CachedWikiPage;
use crate::utils::parsing::asciidoc::{detect_content_format_for_event, ContentFormat};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn build_markdown_export(title: &str, content: &str, format: ContentFormat) -> String {
    match format {
        ContentFormat::AsciiDoc => {
            crate::utils::parsing::asciidoc_markdown::asciidoc_to_markdown(title, content)
        }
        ContentFormat::Djot | ContentFormat::Markdown => {
            let trimmed = content.trim_start();
            if trimmed.starts_with("# ") {
                content.to_string()
            } else {
                format!("# {title}\n\n{content}")
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct WikiDownloadMenuProps {
    pub page: CachedWikiPage,
}

#[component]
pub fn WikiDownloadMenu(props: WikiDownloadMenuProps) -> Element {
    let mut is_open = use_signal(|| false);
    let toast = consume_toast();

    let title = props.page.article.title.clone();
    let identifier = props.page.article.identifier.clone();
    let content = props.page.article.content.clone();
    let format = detect_content_format_for_event(
        &content,
        Some(30818),
        props
            .page
            .article
            .mime_type
            .as_ref()
            .map(|m| m.standard.as_str()),
        Some(props.page.event.created_at.as_secs()),
    );

    let expanded = *is_open.read();
    let chevron_class = if expanded {
        "w-3 h-3 transition-transform rotate-180"
    } else {
        "w-3 h-3 transition-transform"
    };

    let native_ext = format.file_extension();
    let native_label = format.label();
    let native_mime = format.mime_type();

    let id_native = identifier.clone();
    let content_native = content.clone();
    let id_md = identifier.clone();
    let title_md = title.clone();
    let content_md = content.clone();

    rsx! {
        div { class: "relative",
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1 p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground cursor-pointer",
                title: "Download or Print",
                aria_label: "Download or Print",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    is_open.set(!expanded);
                },
                DownloadIcon { class: "w-4.5 h-4.5".to_string() }
                ChevronDownIcon { class: chevron_class.to_string() }
            }

            if expanded {
                crate::components::ActionMenuPanel {
                    label: "Download options".to_string(),
                    is_open,
                    class: Some("absolute right-0 mt-2 w-60 bg-background border border-border rounded-xl shadow-lg z-50 py-1 overflow-hidden".to_string()),

                    // Native source export (.dj / .adoc / .md)
                    button {
                        r#type: "button",
                        class: "w-full text-left px-4 py-2.5 hover:bg-accent transition-colors flex items-center gap-3 cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let filename = format!("{id_native}.{native_ext}");
                            let mime = format!("{native_mime};charset=utf-8");
                            match download::save_file(&filename, &content_native, &mime) {
                                Ok(()) => toast.success(
                                    "Saved!".to_string(),
                                    ToastOptions::new()
                                        .description(format!("Exported as {filename}"))
                                        .duration(Duration::from_secs(2))
                                        .permanent(false),
                                ),
                                Err(err) if err == "Save cancelled" => {}
                                Err(err) => toast.error(
                                    format!("Export failed: {err}"),
                                    ToastOptions::new()
                                        .duration(Duration::from_secs(5))
                                        .permanent(false),
                                ),
                            }
                        },
                        FileTextIcon { class: "w-4.5 h-4.5 text-muted-foreground shrink-0".to_string() }
                        div { class: "flex-1 min-w-0",
                            p { class: "text-sm font-medium text-foreground",
                                "Download {native_label} (.{native_ext})"
                            }
                            p { class: "text-xs text-muted-foreground", "Original source format" }
                        }
                    }

                    // Markdown export (if native isn't already Markdown)
                    if format != ContentFormat::Markdown {
                        button {
                            r#type: "button",
                            class: "w-full text-left px-4 py-2.5 hover:bg-accent transition-colors flex items-center gap-3 cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                let filename = format!("{id_md}.md");
                                let md = build_markdown_export(&title_md, &content_md, format);
                                match download::save_file(&filename, &md, "text/markdown;charset=utf-8") {
                                    Ok(()) => toast.success(
                                        "Saved!".to_string(),
                                        ToastOptions::new()
                                            .description(format!("Exported as {filename}"))
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    ),
                                    Err(err) if err == "Save cancelled" => {}
                                    Err(err) => toast.error(
                                        format!("Export failed: {err}"),
                                        ToastOptions::new()
                                            .duration(Duration::from_secs(5))
                                            .permanent(false),
                                    ),
                                }
                            },
                            FileTextIcon { class: "w-4.5 h-4.5 text-muted-foreground shrink-0".to_string() }
                            div { class: "flex-1 min-w-0",
                                p { class: "text-sm font-medium text-foreground", "Download as Markdown (.md)" }
                                p { class: "text-xs text-muted-foreground", "Portable plain text" }
                            }
                        }
                    }

                    div { class: "h-px bg-border mx-2 my-1" }

                    // Print / Save as PDF
                    button {
                        r#type: "button",
                        class: "w-full text-left px-4 py-2.5 hover:bg-accent transition-colors flex items-center gap-3 cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            #[cfg(feature = "web")]
                            {
                                download::trigger_print();
                                toast.info(
                                    "Print dialog opened".to_string(),
                                    ToastOptions::new()
                                        .description("Select 'Save as PDF' to export".to_string())
                                        .duration(Duration::from_secs(3))
                                        .permanent(false),
                                );
                            }
                            #[cfg(not(feature = "web"))]
                            {
                                toast.info(
                                    "Use Download above to export this page".to_string(),
                                    ToastOptions::new()
                                        .duration(Duration::from_secs(3))
                                        .permanent(false),
                                );
                            }
                        },
                        PrinterIcon { class: "w-4.5 h-4.5 text-muted-foreground shrink-0".to_string() }
                        div { class: "flex-1 min-w-0",
                            p { class: "text-sm font-medium text-foreground", "Print / Save as PDF" }
                            p { class: "text-xs text-muted-foreground", "Formatted print layout" }
                        }
                    }
                }
            }
        }
    }
}
