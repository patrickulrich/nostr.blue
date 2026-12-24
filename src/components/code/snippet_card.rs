//! Code Snippet Card Component
//!
//! Displays NIP-C0 code snippets (Kind 1337) in cards for lists and feeds with
//! pure-Rust syntax highlighting, semantic card chrome, and optional WoT cue.
use crate::components::code::{CodeAuthorRow, CodeFileViewerCompact};
use crate::routes::Route;
use crate::utils::nip34::DisplaySnippet;
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::Kind;

/// Code snippet card component for lists
#[component]
pub fn CodeSnippetCard(
    snippet: DisplaySnippet,
    #[props(default = true)] show_author: bool,
    #[props(default = 10)] max_lines: usize,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let language = snippet
        .display_language()
        .map(str::to_string)
        .unwrap_or_else(|| "text".to_string());
    let display_name = snippet
        .name
        .clone()
        .unwrap_or_else(|| "Untitled".to_string());
    let description = snippet.description.clone().unwrap_or_default();
    let filename_hint = snippet
        .name
        .clone()
        .or_else(|| snippet.extension.as_ref().map(|ext| format!("snippet.{ext}")))
        .unwrap_or_else(|| format!("snippet.{language}"));
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: note_route_id_with_kind(
                    &snippet.event_id,
                    Some(&snippet.pubkey),
                    Some(Kind::CodeSnippet),
                ),
            },
            class: "block rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden hover:border-primary/40 transition",
            div { class: "flex items-center justify-between gap-2 px-4 py-2.5 bg-muted/40 border-b border-border/60",
                div { class: "flex items-center gap-2 min-w-0",
                    crate::components::icons::FileIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    span { class: "font-semibold text-sm text-foreground truncate", "{display_name}" }
                }
                span { class: "px-2 py-0.5 text-xs font-medium rounded-full bg-primary/10 text-primary border border-primary/20 shrink-0",
                    "{language}"
                }
            }
            div { class: "relative",
                CodeFileViewerCompact {
                    content: snippet.code.clone(),
                    language: filename_hint,
                    max_lines,
                }
            }
            if !description.is_empty() || show_author {
                div { class: "px-4 py-2.5 border-t border-border/60 bg-muted/20 space-y-1.5",
                    if !description.is_empty() {
                        p { class: "text-sm text-muted-foreground line-clamp-2",
                            "{description}"
                        }
                    }
                    if show_author {
                        CodeAuthorRow {
                            pubkey: snippet.pubkey.clone(),
                            timestamp: Some(snippet.created_at),
                            show_wot_cue,
                        }
                    }
                }
            }
        }
    }
}

/// Inline/embed version for rendering in notes
#[component]
pub fn CodeSnippetEmbed(snippet: DisplaySnippet) -> Element {
    let language = snippet
        .display_language()
        .map(str::to_string)
        .unwrap_or_else(|| "text".to_string());
    let display_name = snippet.name.clone();
    let filename_hint = snippet
        .name
        .clone()
        .or_else(|| snippet.extension.as_ref().map(|ext| format!("snippet.{ext}")))
        .unwrap_or_else(|| format!("snippet.{language}"));
    rsx! {
        div {
            class: "my-2 rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-center justify-between px-3 py-2 bg-muted/40 border-b border-border/60",
                div { class: "flex items-center gap-2 min-w-0",
                    crate::components::icons::CodeBracketIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    if let Some(name) = display_name {
                        span { class: "text-sm font-medium truncate", "{name}" }
                    }
                    span { class: "px-2 py-0.5 text-xs font-medium rounded-full bg-primary/10 text-primary shrink-0",
                        "{language}"
                    }
                }
                Link {
                    to: Route::AddressViewer {
                        address: note_route_id_with_kind(
                            &snippet.event_id,
                            Some(&snippet.pubkey),
                            Some(Kind::CodeSnippet),
                        ),
                    },
                    class: "text-xs font-medium text-primary hover:underline shrink-0",
                    "View full"
                }
            }
            CodeFileViewerCompact {
                content: snippet.code.clone(),
                language: filename_hint,
                max_lines: 15,
            }
        }
    }
}

/// Minimal snippet reference for inline mentions
#[component]
pub fn CodeSnippetRef(event_id: String) -> Element {
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: note_route_id_with_kind(&event_id, None, Some(Kind::CodeSnippet)),
            },
            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-lg bg-accent/50 hover:bg-accent text-sm transition",
            crate::components::icons::CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
            span { "code snippet" }
        }
    }
}
