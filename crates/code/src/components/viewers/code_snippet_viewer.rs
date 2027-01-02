//! Code Snippet Detail Page
//!
//! View a single NIP-C0 code snippet (Kind 1337) with pure-Rust syntax highlighting,
//! line numbers, raw download, `CODE_PREFS` wrap/tab-size, and author profile row.
use crate::components::code::{CodeAuthorRow, CodeFileViewer};
use crate::components::viewers::ViewerHeader;
use crate::components::{ConfirmModal, CopyButton};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::{delete_snippet, fetch_snippet_by_id};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::DisplaySnippet;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

/// Code snippet detail page component
#[component]
pub fn CodeSnippetViewer(note_id: String) -> Element {
    let mut snippet_result = use_signal(|| None::<Result<DisplaySnippet, String>>);
    let mut reload_tick = use_signal(|| 0u32);
    let guard = use_stale_guard();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let tick = *reload_tick.read();
    use_effect(use_reactive(
        (&note_id, &client_initialized, &tick),
        move |(id, initialized, _tick)| {
            if !initialized {
                return;
            }
            let stamp = guard.bump();
            snippet_result.set(None);
            spawn(async move {
                let result = fetch_snippet_by_id(&id).await;
                if guard.is_stale(stamp) {
                    return;
                }
                snippet_result.set(Some(result));
            });
        },
    ));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(crate::route_paths::code_snippets().into()),
                title: "Snippet".to_string(),
                title_icon: rsx! {
                    crate::components::icons::CodeBracketIcon { class: "w-5 h-5".to_string() }
                },
            }
            div { class: "max-w-5xl mx-auto px-3 sm:px-4 py-4",
                match &*snippet_result.read() {
                    Some(Ok(s)) => rsx! {
                        SnippetContent { snippet: s.clone() }
                    },
                    Some(Err(e)) => rsx! {
                        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                            div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                                crate::components::icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                            }
                            h3 { class: "font-semibold text-lg", "Snippet Not Found" }
                            p { class: "text-muted-foreground text-sm", "{e}" }
                            div { class: "flex items-center justify-center gap-3 pt-1",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                    "Retry"
                                }
                                Link {
                                    to: crate::route_paths::code_snippets(),
                                    class: "px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent transition",
                                    "Back to Snippets"
                                }
                            }
                        }
                    },
                    None => rsx! {
                        LoadingSkeleton {}
                    },
                }
            }
        }
    }
}

#[component]
fn SnippetContent(snippet: DisplaySnippet) -> Element {
    let nav = navigator();
    let mut show_delete_confirm = use_signal(|| false);
    let mut delete_error = use_signal(|| None::<String>);
    let mut is_deleting = use_signal(|| false);
    let is_author = auth_store::AUTH_STATE
        .read()
        .pubkey
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&snippet.pubkey))
        && *nostr_client::HAS_SIGNER.read();

    let filename = snippet
        .name
        .clone()
        .or_else(|| snippet.extension.as_ref().map(|ext| format!("snippet.{ext}")))
        .or_else(|| snippet.display_language().map(|l| format!("snippet.{l}")))
        .unwrap_or_else(|| "snippet.txt".to_string());
    let language_override = snippet.display_language().map(str::to_string);

    #[cfg(feature = "ai_chat")]
    let ai_action = {
        let s_name = snippet.name.clone().unwrap_or_else(|| "Code Snippet".to_string());
        let s_lang = language_override.clone().unwrap_or_else(|| "code".to_string());
        let s_code = snippet.code.clone();
        let s_desc = snippet.description.clone().unwrap_or_default();
        let s_id = snippet.event_id.clone();
        Some(rsx! {
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                title: "Ask AI about this snippet",
                onclick: move |_| {
                    let preview: String = s_code.chars().take(3200).collect();
                    let excerpt = if !s_desc.is_empty() {
                        s_desc.clone()
                    } else {
                        s_code.lines().take(3).collect::<Vec<_>>().join(" ")
                    };
                    nostrblue_core::lifecycle::open_quick_ai_payload(
                        nostrblue_core::lifecycle::QuickAiPayload {
                            kind: nostrblue_core::lifecycle::AiContextKind::CodeSnippet,
                            title: s_name.clone(),
                            subtitle: Some(format!("NIP-C0 {s_lang} snippet")),
                            excerpt,
                            system_context: format!(
                                "NIP-C0 code snippet (event {s_id}, language {s_lang}):\n\n```{s_lang}\n{preview}\n```"
                            ),
                            source_path: Some(crate::route_paths::code_snippet_detail(&(s_id.clone()))),
                            suggested_prompts: vec![
                                nostrblue_core::lifecycle::AiQuickPrompt::new(
                                    "Explain",
                                    "Explain what this snippet does step by step.",
                                ),
                                nostrblue_core::lifecycle::AiQuickPrompt::new(
                                    "Review",
                                    "Check this snippet for bugs, security issues, or edge cases.",
                                ),
                                nostrblue_core::lifecycle::AiQuickPrompt::new(
                                    "Refactor",
                                    "Suggest a cleaner or more idiomatic way to write this.",
                                ),
                            ],
                            auto_prompt: None,
                        },
                    );
                },
                crate::components::icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                span { "Ask AI" }
            }
        })
    };
    #[cfg(not(feature = "ai_chat"))]
    let ai_action: Option<Element> = None;

    rsx! {
        div { class: "space-y-5",
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 sm:p-5 space-y-4",
                div { class: "flex items-start justify-between gap-3 flex-wrap",
                    CodeAuthorRow {
                        pubkey: snippet.pubkey.clone(),
                        timestamp: Some(snippet.created_at),
                        show_wot_cue: true,
                        avatar_class: "w-9 h-9".to_string(),
                    }
                    div { class: "flex items-center gap-2",
                        span { class: "px-2.5 py-1 text-xs font-medium rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20",
                            "NIP-C0 · Kind 1337"
                        }
                        if is_author {
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 text-xs font-medium rounded-full bg-destructive/10 text-destructive border border-destructive/20 hover:bg-destructive/20 transition disabled:opacity-50 cursor-pointer",
                                disabled: *is_deleting.read(),
                                onclick: move |_| {
                                    delete_error.set(None);
                                    show_delete_confirm.set(true);
                                },
                                if *is_deleting.read() { "Deleting..." } else { "Delete" }
                            }
                        }
                    }
                }
                if let Some(ref err) = *delete_error.read() {
                    p { class: "text-xs text-destructive", "{err}" }
                }
                if *show_delete_confirm.read() {
                    ConfirmModal {
                        title: "Delete Code Snippet".to_string(),
                        message: "Publish a NIP-09 deletion request for this snippet?".to_string(),
                        confirm_text: Some("Delete Snippet".to_string()),
                        cancel_text: Some("Cancel".to_string()),
                        destructive: true,
                        busy: *is_deleting.read(),
                        on_confirm: {
                            let id_hex = snippet.event_id.clone();
                            move |_| {
                                if *is_deleting.peek() {
                                    return;
                                }
                                is_deleting.set(true);
                                delete_error.set(None);
                                let id_hex = id_hex.clone();
                                spawn(async move {
                                    let res: Result<(), String> = async {
                                        let eid = nostr::event::EventId::from_hex(&id_hex)
                                            .map_err(|e| format!("Invalid snippet ID: {e}"))?;
                                        delete_snippet(eid).await
                                    }
                                    .await;
                                    is_deleting.set(false);
                                    show_delete_confirm.set(false);
                                    match res {
                                        Ok(()) => {
                                            nav.push(crate::route_paths::code_snippets());
                                        }
                                        Err(e) => {
                                            delete_error.set(Some(format!("Failed to delete snippet: {e}")));
                                        }
                                    }
                                });
                            }
                        },
                        on_cancel: move |_| {
                            if !*is_deleting.peek() {
                                show_delete_confirm.set(false);
                            }
                        },
                    }
                }
                if let Some(name) = &snippet.name {
                    h2 { class: "text-xl font-bold tracking-tight text-foreground", "{name}" }
                }
                if let Some(description) = &snippet.description {
                    p { class: "text-sm text-muted-foreground leading-relaxed", "{description}" }
                }
                div { class: "flex flex-wrap gap-2",
                    if let Some(lang) = snippet.display_language() {
                        span { class: "px-2.5 py-0.5 text-xs font-medium rounded-full bg-primary/10 text-primary border border-primary/20",
                            "{lang}"
                        }
                    }
                    if let Some(ext) = &snippet.extension {
                        span { class: "px-2.5 py-0.5 text-xs font-mono rounded-full bg-muted text-muted-foreground",
                            ".{ext}"
                        }
                    }
                    if let Some(license) = &snippet.license {
                        span { class: "px-2.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
                            "{license}"
                        }
                    }
                }
            }

            CodeFileViewer {
                content: snippet.code.clone(),
                filename,
                language_override,
                extra_actions: ai_action,
            }

            if !snippet.dependencies.is_empty() {
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                    h3 { class: "font-semibold mb-2 text-sm text-foreground", "Dependencies" }
                    div { class: "flex flex-wrap gap-2",
                        for dep in snippet.dependencies.iter() {
                            span {
                                key: "{dep}",
                                class: "px-2.5 py-1 text-xs font-mono rounded-lg bg-muted text-foreground",
                                "{dep}"
                            }
                        }
                    }
                }
            }
            if let Some(repo) = &snippet.repo {
                if let Some(href) = crate::utils::validation::safe_external_href(repo) {
                    div {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "inline-flex items-center gap-2 text-sm font-medium text-primary hover:underline",
                            crate::components::icons::GithubIcon { class: "w-4 h-4".to_string() }
                            "View Repository"
                        }
                    }
                }
            }
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 space-y-2",
                h3 { class: "font-semibold text-sm text-foreground", "Share this snippet" }
                {
                    let nostr_uri = nostr::event::EventId::from_hex(&snippet.event_id)
                        .ok()
                        .and_then(|eid| {
                            let author = nostr::key::PublicKey::from_hex(&snippet.pubkey).ok();
                            let mut nevent = nostr::nips::nip19::Nip19Event::new(eid)
                                .kind(nostr::event::Kind::Custom(1337));
                            if let Some(pk) = author {
                                nevent = nevent.author(pk);
                            }
                            nevent.to_bech32().ok().or_else(|| eid.to_bech32().ok())
                        })
                        .map(|bech| format!("nostr:{bech}"))
                        .unwrap_or_else(|| snippet.event_id.clone());
                    rsx! {
                        div { class: "flex items-center gap-2",
                            code { class: "flex-1 px-3 py-2 bg-muted rounded-lg text-xs font-mono overflow-x-auto scrollbar-styled",
                                "{nostr_uri}"
                            }
                            CopyButton {
                                value: nostr_uri,
                                label: "Copy".to_string(),
                                copied_label: "Copied!".to_string(),
                                title: "Copy Nostr URI".to_string(),
                                icon: true,
                                class: "px-3 py-2 text-xs rounded-lg bg-accent hover:bg-accent/80 transition flex items-center gap-1 shrink-0".to_string(),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-5 animate-pulse",
            div { class: "rounded-2xl bg-card border border-border/60 p-5 space-y-4",
                div { class: "flex items-start justify-between",
                    div { class: "flex items-center gap-3",
                        div { class: "w-9 h-9 rounded-full bg-muted" }
                        div {
                            div { class: "h-4 bg-muted rounded w-28 mb-2" }
                            div { class: "h-3 bg-muted rounded w-16" }
                        }
                    }
                    div { class: "h-6 bg-muted rounded-full w-24" }
                }
                div { class: "h-6 bg-muted rounded w-1/3" }
                div { class: "h-4 bg-muted rounded w-2/3" }
            }
            div { class: "rounded-2xl border border-border/60 overflow-hidden",
                div { class: "px-4 py-2.5 bg-muted/50 border-b border-border/60",
                    div { class: "h-4 bg-muted rounded w-24" }
                }
                div { class: "p-4 space-y-2",
                    div { class: "h-3 bg-muted rounded w-full" }
                    div { class: "h-3 bg-muted rounded w-5/6" }
                    div { class: "h-3 bg-muted rounded w-4/6" }
                    div { class: "h-3 bg-muted rounded w-full" }
                    div { class: "h-3 bg-muted rounded w-3/4" }
                }
            }
        }
    }
}
