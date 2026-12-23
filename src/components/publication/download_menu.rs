//! Cross-platform Publication Download Menu (NKBIP-01)
//!
//! Stitches the loaded NKBIP-01 publication tree (`kind 30040` + resolved sections) into
//! a single downloadable `.adoc` (native AsciiDoc) or `.md` (Markdown) file via
//! `crate::platform::download::save_file` (Web + Desktop + Android), plus Web Print/PDF.
#[cfg(feature = "web")]
use crate::components::icons::PrinterIcon;
use crate::components::icons::{CheckIcon, ChevronDownIcon, DownloadIcon, FileTextIcon};
use crate::platform::download;
use crate::stores::publication_store::{PublicationIndex, PublicationTree};
use crate::utils::parsing::asciidoc_markdown::asciidoc_to_markdown;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn sanitize_filename(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else if c.is_whitespace() {
                '-'
            } else {
                '_'
            }
        })
        .collect();
    let collapsed: String = clean
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        "publication".to_string()
    } else {
        collapsed
    }
}

fn stitch_publication_asciidoc(tree: &PublicationTree) -> String {
    let root: &PublicationIndex = &tree.root;
    let mut out = String::new();
    out.push_str(&format!("= {}\n", root.title));
    if !root.authors.is_empty() {
        let joined: String = root
            .authors
            .iter()
            .map(|(name, role)| match role {
                Some(r) => format!("{name} ({r})"),
                None => name.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("{joined}\n"));
    }
    if let Some(ref ver) = root.version {
        out.push_str(&format!(":revnumber: {ver}\n"));
    }
    if let Some(ref pub_on) = root.published_on_str {
        out.push_str(&format!(":revdate: {pub_on}\n"));
    }
    out.push('\n');
    if let Some(ref summary) = root.summary {
        out.push_str("[abstract]\n");
        out.push_str(summary);
        out.push_str("\n\n");
    }

    for addr in tree.ordered_reading_addresses() {
        if let Some(sec) = tree.sections.get(&addr) {
            out.push_str(&format!("== {}\n\n", sec.title));
            out.push_str(sec.content.trim());
            out.push_str("\n\n");
        }
    }
    out
}

fn stitch_publication_markdown(tree: &PublicationTree) -> String {
    let root = &tree.root;
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", root.title));
    if let Some(ref author) = root.author {
        out.push_str(&format!("*By {author}*\n\n"));
    }
    if let Some(ref summary) = root.summary {
        out.push_str(&format!("> {summary}\n\n"));
    }
    for addr in tree.ordered_reading_addresses() {
        if let Some(sec) = tree.sections.get(&addr) {
            out.push_str(asciidoc_to_markdown(&sec.title, &sec.content).trim());
            out.push_str("\n\n");
        }
    }
    out
}

#[derive(Props, Clone, PartialEq)]
pub struct PublicationDownloadMenuProps {
    pub tree: PublicationTree,
}

#[component]
pub fn PublicationDownloadMenu(props: PublicationDownloadMenuProps) -> Element {
    let mut is_open = use_signal(|| false);
    let mut just_saved = use_signal(|| false);
    let toast = consume_toast();

    let filename_base = sanitize_filename(&props.tree.root.d_tag);
    let tree_adoc = props.tree.clone();
    let tree_md = props.tree.clone();
    let loaded_count = props.tree.sections.len();

    let save_adoc = {
        let base = filename_base.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            is_open.set(false);
            let body = stitch_publication_asciidoc(&tree_adoc);
            let filename = format!("{base}.adoc");
            match download::save_file(&filename, &body, "text/asciidoc;charset=utf-8") {
                Ok(()) => {
                    just_saved.set(true);
                    toast.success(
                        format!("Saved {filename}"),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                    spawn(async move {
                        crate::platform::timer::sleep_ms(1800).await;
                        just_saved.set(false);
                    });
                }
                Err(err) if err == "Save cancelled" => {}
                Err(err) => toast.error(
                    format!("Export failed: {err}"),
                    ToastOptions::new().duration(Duration::from_secs(4)),
                ),
            }
        }
    };

    let save_md = {
        let base = filename_base.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            is_open.set(false);
            let body = stitch_publication_markdown(&tree_md);
            let filename = format!("{base}.md");
            match download::save_file(&filename, &body, "text/markdown;charset=utf-8") {
                Ok(()) => {
                    just_saved.set(true);
                    toast.success(
                        format!("Saved {filename}"),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                    spawn(async move {
                        crate::platform::timer::sleep_ms(1800).await;
                        just_saved.set(false);
                    });
                }
                Err(err) if err == "Save cancelled" => {}
                Err(err) => toast.error(
                    format!("Export failed: {err}"),
                    ToastOptions::new().duration(Duration::from_secs(4)),
                ),
            }
        }
    };

    #[cfg(feature = "web")]
    let handle_print = move |e: MouseEvent| {
        e.stop_propagation();
        is_open.set(false);
        let _ = document::eval("window.print()");
    };

    let expanded = *is_open.read();

    rsx! {
        div { class: "relative",
            button {
                r#type: "button",
                title: "Export publication",
                aria_label: "Export publication",
                class: "inline-flex items-center gap-1 p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    is_open.set(!expanded);
                },
                if *just_saved.read() {
                    CheckIcon { class: "w-4.5 h-4.5 text-emerald-500".to_string() }
                } else {
                    DownloadIcon { class: "w-4.5 h-4.5".to_string() }
                }
                ChevronDownIcon {
                    class: if expanded {
                        "w-3 h-3 transition-transform rotate-180".to_string()
                    } else {
                        "w-3 h-3 transition-transform".to_string()
                    },
                }
            }

            if expanded {
                crate::components::ActionMenuPanel {
                    label: "Export publication".to_string(),
                    is_open,
                    class: Some("absolute right-0 mt-2 w-60 rounded-xl border border-border bg-background shadow-lg z-50 overflow-hidden py-1".to_string()),
                    div { class: "px-3.5 py-1.5 text-[11px] text-muted-foreground border-b border-border/60",
                        "Exports {loaded_count} loaded section(s)"
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3.5 py-2.5 text-left text-xs hover:bg-accent flex items-center gap-2.5 transition cursor-pointer",
                        onclick: save_adoc,
                        FileTextIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        div {
                            div { class: "font-medium text-foreground", "AsciiDoc (.adoc)" }
                            div { class: "text-[11px] text-muted-foreground", "Native NKBIP-01 markup" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3.5 py-2.5 text-left text-xs hover:bg-accent flex items-center gap-2.5 transition cursor-pointer",
                        onclick: save_md,
                        FileTextIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        div {
                            div { class: "font-medium text-foreground", "Markdown (.md)" }
                            div { class: "text-[11px] text-muted-foreground", "Converted portable text" }
                        }
                    }
                    {
                        #[cfg(feature = "web")]
                        {
                            rsx! {
                                div { class: "border-t border-border/60 my-1" }
                                button {
                                    r#type: "button",
                                    class: "w-full px-3.5 py-2.5 text-left text-xs hover:bg-accent flex items-center gap-2.5 transition cursor-pointer",
                                    onclick: handle_print,
                                    PrinterIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    div {
                                        div { class: "font-medium text-foreground", "Print / Save PDF" }
                                        div { class: "text-[11px] text-muted-foreground", "Browser print layout" }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "web"))]
                        {
                            rsx! {}
                        }
                    }
                }
            }
        }
    }
}
