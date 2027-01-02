//! New Code Snippet Page
//!
//! Create a new NIP-C0 code snippet (Kind 1337) with live syntax-highlighted preview,
//! `ComposerTagChips` dependencies, and `NostrPublishOptionsBar`.
use crate::components::code::CodeFileViewer;
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::components::icons::{ChevronDownIcon, ChevronUpIcon};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::services::git_hosting::publish_snippet_with_tags;
use dioxus::prelude::*;

const LANGUAGES: &[(&str, &str)] = &[
    ("rust", "Rust"),
    ("javascript", "JavaScript"),
    ("typescript", "TypeScript"),
    ("python", "Python"),
    ("go", "Go"),
    ("java", "Java"),
    ("c", "C"),
    ("cpp", "C++"),
    ("csharp", "C#"),
    ("ruby", "Ruby"),
    ("php", "PHP"),
    ("swift", "Swift"),
    ("kotlin", "Kotlin"),
    ("scala", "Scala"),
    ("bash", "Bash/Shell"),
    ("sql", "SQL"),
    ("html", "HTML"),
    ("css", "CSS"),
    ("json", "JSON"),
    ("yaml", "YAML"),
    ("toml", "TOML"),
    ("markdown", "Markdown"),
    ("other", "Other"),
];

#[component]
pub fn CodeSnippetNew() -> Element {
    let nav = use_navigator();
    let mut code = use_signal(String::new);
    let mut language = use_signal(|| "rust".to_string());
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut extension = use_signal(String::new);
    let dependencies = use_signal(Vec::<String>::new);
    let mut license = use_signal(String::new);
    let mut repo_url = use_signal(String::new);
    let mut editor_mode = use_signal(|| "write".to_string());
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let mut show_advanced = use_signal(|| false);

    let content_hash = use_memo(move || {
        let c = code.read();
        let l = language.read();
        let n = name.read();
        let d = description.read();
        let e = extension.read();
        let dep = dependencies.read().join(",");
        let lic = license.read();
        let r = repo_url.read();
        calculate_multi_hash(&[&c, &l, &n, &d, &e, &dep, &lic, &r])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let handle_submit = use_callback(move |_: ()| {
        if *is_publishing.peek() {
            return;
        }
        let code_val = code.read().clone();
        let lang_val = language.read().clone();
        let name_val = name.read().clone();
        let desc_val = description.read().clone();
        let ext_val = extension.read().clone();
        let deps_val = dependencies.read().clone();
        let license_val = license.read().clone();
        let repo_val = repo_url.read().clone();
        let opts_tags = nostr_opts.read().to_publish_options().to_nostr_tags();
        spawn(async move {
            if code_val.trim().is_empty() {
                error_message.set(Some("Please enter some code".to_string()));
                return;
            }
            is_publishing.set(true);
            error_message.set(None);
            let deps_list: Vec<&str> = deps_val
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            match publish_snippet_with_tags(
                &code_val,
                (!lang_val.is_empty()).then_some(lang_val.as_str()),
                (!name_val.trim().is_empty()).then_some(name_val.trim()),
                (!ext_val.trim().is_empty()).then_some(ext_val.trim()),
                (!desc_val.trim().is_empty()).then_some(desc_val.trim()),
                None,
                (!license_val.trim().is_empty()).then_some(license_val.trim()),
                &deps_list,
                (!repo_val.trim().is_empty()).then_some(repo_val.trim()),
                &opts_tags,
            )
            .await
            {
                Ok(event_id) => {
                    unsaved.mark_saved(*content_hash.peek());
                    nav.push(crate::route_paths::address(&(crate::utils::nips::nip19_urls::note_route_id_with_kind(
                            &event_id.to_hex(),
                            None,
                            Some(nostr_sdk::prelude::Kind::CodeSnippet),
                        ))));
                }
                Err(e) => {
                    error_message.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    });

    let can_submit = !*is_publishing.read() && !code.read().trim().is_empty();
    let preview_filename = {
        let n = name.read().trim().to_string();
        if !n.is_empty() {
            n
        } else {
            let ext = extension.read().trim().to_string();
            if !ext.is_empty() {
                format!("snippet.{ext}")
            } else {
                format!("snippet.{}", language.read())
            }
        }
    };
    let preview_tags = {
        let mut tags = vec![vec!["l".to_string(), language.read().clone()]];
        if !name.read().trim().is_empty() {
            tags.push(vec!["name".to_string(), name.read().trim().to_string()]);
        }
        for dep in dependencies.read().iter() {
            tags.push(vec!["dep".to_string(), dep.clone()]);
        }
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "New Snippet".to_string(),
            subtitle: Some("NIP-C0 Kind 1337 · Public code snippet".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::code_snippets().into()),
            submit_label: "Publish".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Snippet Details".to_string()),
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                    ComposerField { label: "Language".to_string(),
                        select {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            value: "{language}",
                            onchange: move |e| language.set(e.value()),
                            for (value, label) in LANGUAGES.iter() {
                                option { key: "{value}", value: "{value}", "{label}" }
                            }
                        }
                    }
                    ComposerField { label: "Name (optional)".to_string(),
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "e.g., hello_world.rs",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                }
                ComposerField { label: "Description (optional)".to_string(),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "A brief description of what this code does",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Code".to_string(),
                    required: true,
                    helper: Some("Switch to Preview to check pure-Rust syntax highlighting before publishing.".to_string()),
                    div { class: "space-y-2.5",
                        ComposerSegmentedControl {
                            options: vec![
                                SegmentedOption::new("write", "Write"),
                                SegmentedOption::new("preview", "Highlight Preview"),
                            ],
                            value: editor_mode.read().clone(),
                            on_change: move |v| editor_mode.set(v),
                        }
                        if *editor_mode.read() == "write" {
                            textarea {
                                class: "w-full h-64 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                                placeholder: "Paste or type your code here...",
                                value: "{code}",
                                oninput: move |e| code.set(e.value()),
                            }
                        } else if code.read().trim().is_empty() {
                            div { class: "min-h-48 p-4 bg-background border border-border rounded-xl text-sm text-muted-foreground italic",
                                "Enter some code to preview syntax highlighting."
                            }
                        } else {
                            CodeFileViewer {
                                content: code.read().clone(),
                                filename: preview_filename,
                                language_override: Some(language.read().clone()),
                            }
                        }
                    }
                }
            }

            div { class: "rounded-2xl bg-card border border-border overflow-hidden",
                button {
                    r#type: "button",
                    class: "w-full px-5 py-3.5 flex items-center justify-between text-sm font-semibold hover:bg-accent/50 transition cursor-pointer",
                    onclick: move |_| show_advanced.toggle(),
                    span { "Advanced Options (Extension, Dependencies, License, Repo)" }
                    if *show_advanced.read() {
                        ChevronUpIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    } else {
                        ChevronDownIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    }
                }
                if *show_advanced.read() {
                    div { class: "px-5 pb-5 pt-3 border-t border-border space-y-4",
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                            ComposerField { label: "File Extension".to_string(),
                                input {
                                    class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "e.g., rs, js, py",
                                    value: "{extension}",
                                    oninput: move |e| extension.set(e.value()),
                                }
                            }
                            ComposerField { label: "License".to_string(),
                                input {
                                    class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "e.g., MIT, Apache-2.0",
                                    value: "{license}",
                                    oninput: move |e| license.set(e.value()),
                                }
                            }
                        }
                        ComposerField {
                            label: "Dependencies".to_string(),
                            helper: Some("Add required crates or packages as chips.".to_string()),
                            ComposerTagChips {
                                tags: dependencies,
                                placeholder: "tokio, serde, nostr-sdk…".to_string(),
                            }
                        }
                        ComposerField {
                            label: "Repository URL".to_string(),
                            helper: Some("Link to the full repository if this snippet is part of a larger project.".to_string()),
                            input {
                                class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "url",
                                placeholder: "https://example.com/user/repo",
                                value: "{repo_url}",
                                oninput: move |e| repo_url.set(e.value()),
                            }
                        }
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_opts,
                caps: NostrOptionsCaps::CODE,
                event_kind: 1337,
                preview_tags,
                disabled: *is_publishing.read(),
            }
        }
    }
}
