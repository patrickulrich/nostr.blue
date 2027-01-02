//! Changing one file of a repository in the browser — editing an existing
//! one, or creating a new one — and publishing the change as a minimal Myers
//! unified-diff patch (NIP-34 Kind 1617) for the maintainers to apply.

use crate::components::code::DiffViewer;
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::components::icons::CheckCircleIcon;
use crate::hooks::{calculate_multi_hash, use_code_repo, use_stale_guard, use_unsaved_changes};
use crate::services::git_hosting::{file_fetcher, git_service, relay_routing};
use crate::stores::nostr_client::{get_client, HAS_SIGNER};
use crate::utils::format::format_npub_short;
use crate::utils::nip34::decode_repo_naddr;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind, Tag};
use nostrblue_protocol::code_diff::{generate_new_file_diff, generate_unified_diff};

/// Maximum file size for a patch built in the browser (512 KiB).
const MAX_FILE_SIZE: usize = 512 * 1024;

/// Validate a repository-relative file path (permits spaces, rejects traversal & control chars).
fn validate_file_path(path: &str) -> Option<String> {
    if path.is_empty() {
        return Some("File path is required".to_string());
    }
    if path.len() > 4096 {
        return Some("Path must not exceed 4096 characters".to_string());
    }
    if path.starts_with('/') || path.ends_with('/') {
        return Some("Path must not start or end with /".to_string());
    }
    if path.contains('\0') || path.contains('\n') || path.contains('\r') || path.contains('\t') {
        return Some("Path must not contain control or tab characters".to_string());
    }
    if path.chars().any(|c| c.is_control()) {
        return Some("Path must not contain control characters".to_string());
    }
    if path.contains('\\') {
        return Some("Backslash path separators are not allowed".to_string());
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Some("Path must not contain empty segments (double slashes)".to_string());
        }
        if segment == "." || segment == ".." {
            return Some("Path must not contain . or .. segments".to_string());
        }
    }
    None
}

fn filename_from_path(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn format_patch_preamble(author_label: &str, author_pubkey_hex: &str, commit_message: &str) -> String {
    let clean_msg = commit_message.trim();
    let short_pk = format_npub_short(author_pubkey_hex);
    let from = if author_label.trim().is_empty() {
        format!("{short_pk} <{short_pk}@nostr>")
    } else {
        format!("{} <{short_pk}@nostr>", author_label.trim())
    };
    format!("From: {from}\nSubject: [PATCH] {clean_msg}\n\n---\n")
}

/// Build a minimal Myers unified diff patch for editing an existing file.
fn build_edit_file_diff(
    path: &str,
    old_content: &str,
    new_content: &str,
    author_label: &str,
    author_pubkey_hex: &str,
    commit_message: &str,
) -> String {
    let mut out = format_patch_preamble(author_label, author_pubkey_hex, commit_message);
    out.push_str(&generate_unified_diff(path, old_content, new_content, 3));
    out
}

/// Build a unified diff patch for creating a new file.
fn build_new_file_diff(
    path: &str,
    content: &str,
    author_label: &str,
    author_pubkey_hex: &str,
    commit_message: &str,
) -> String {
    let mut out = format_patch_preamble(author_label, author_pubkey_hex, commit_message);
    out.push_str(&generate_new_file_diff(path, content));
    out
}

async fn publish_file_patch(
    naddr: &str,
    path: &str,
    content: &str,
    original: Option<&str>,
    commit_message: &str,
    options: &NostrOptionsState,
) -> Result<(), String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Please sign in first.".to_string());
    }

    if let Some(err) = validate_file_path(path) {
        return Err(err);
    }
    if content.len() > MAX_FILE_SIZE {
        return Err(format!(
            "File size ({} bytes) exceeds maximum of {} bytes",
            content.len(),
            MAX_FILE_SIZE
        ));
    }
    if commit_message.chars().any(|c| c.is_control()) {
        return Err("Commit message must not contain control characters".to_string());
    }

    let hashtag = if original.is_none() {
        "new-file"
    } else {
        "edit-file"
    };

    let (coordinate, _relay_hints) =
        decode_repo_naddr(naddr).map_err(|e| format!("Invalid repository address: {}", e))?;

    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get public key: {}", e))?;
    let pubkey_hex = pubkey.to_hex();
    let author_label = crate::stores::code_store::CODE_PREFS
        .peek()
        .git_display_name
        .clone();

    let diff_content = match original {
        None => build_new_file_diff(path, content, &author_label, &pubkey_hex, commit_message),
        Some(orig) => {
            build_edit_file_diff(path, orig, content, &author_label, &pubkey_hex, commit_message)
        }
    };

    let mut builder = EventBuilder::new(Kind::GitPatch, &diff_content)
        .tag(Tag::coordinate(coordinate.clone(), None))
        .tag(Tag::public_key(coordinate.public_key))
        .tag(Tag::custom("subject", [commit_message]))
        .tag(Tag::hashtag(hashtag))
        .tag(Tag::custom("alt", [format!("Git patch: {commit_message}")]));

    let publish_opts = options.to_publish_options();
    builder = builder.tags(publish_opts.to_nostr_tags());

    let relays = relay_routing::repo_relays_for_coordinate(&coordinate);
    let event = relay_routing::publish_code_event(
        builder,
        &relays,
        crate::stores::publish_queue::types::QueueEventType::GitHosting,
    )
    .await?;
    crate::stores::code_store::cache_pr_events(std::slice::from_ref(&event));
    Ok(())
}

/// The file form. With a `git_ref` and a `path`, it edits that file as of
/// that ref; without them, it creates a file whose path the reader types.
#[component]
pub fn CodeFileForm(
    naddr: String,
    #[props(default)] git_ref: Option<String>,
    #[props(default)] path: Vec<String>,
) -> Element {
    let editing = git_ref.is_some();
    let git_ref = git_ref
        .map(|r| crate::components::code::file_tree::decode_git_ref_param(&r))
        .unwrap_or_default();
    let file_path = path.join("/");
    let mut typed_path = use_signal(String::new);
    let mut file_content = use_signal(String::new);
    let mut original_content = use_signal(String::new);
    let mut commit_message = use_signal(String::new);
    let mut editor_tab = use_signal(|| "edit".to_string());
    let nostr_options = use_signal(NostrOptionsState::default);
    let mut submitting = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);
    let mut path_error = use_signal(|| None::<String>);
    let mut file_loading = use_signal(|| editing);
    let mut file_load_failed = use_signal(|| false);
    let repo = use_code_repo(&naddr, true);
    let read = use_stale_guard();

    let content_hash = use_memo(move || {
        let p = typed_path.read();
        let c = file_content.read();
        let m = commit_message.read();
        calculate_multi_hash(&[&p, &c, &m])
    });
    let unsaved = use_unsaved_changes(content_hash);

    // Reset state whenever naddr, git_ref, or file_path changes
    use_effect(use_reactive((&naddr, &git_ref, &file_path), move |_| {
        success.set(false);
        commit_message.set(String::new());
        error_message.set(None);
        path_error.set(None);
        file_load_failed.set(false);
        file_content.set(String::new());
        original_content.set(String::new());
        typed_path.set(String::new());
        editor_tab.set("edit".to_string());
        unsaved.reset();
    }));

    // Load original file content when editing (REST fast-path → GitService fallback)
    use_effect(use_reactive(
        (&naddr, &git_ref, &file_path),
        move |(_, git_ref, file_path)| {
            let stamp = read.bump();
            let loaded = repo.loaded.read();
            let repository = match loaded.as_ref() {
                None => {
                    file_loading.set(editing);
                    return;
                }
                Some(Err(_)) => {
                    file_loading.set(false);
                    return;
                }
                Some(Ok(repository)) => repository.clone(),
            };
            drop(loaded);
            if !editing {
                file_loading.set(false);
                return;
            }
            file_loading.set(true);
            spawn(async move {
                let ref_opt = (!git_ref.is_empty() && git_ref != "HEAD").then_some(git_ref.as_str());
                let content_res = match file_fetcher::fetch_file(&repository, &file_path, ref_opt).await {
                    Ok(c) => Ok(c),
                    Err(_) => {
                        if !git_service::GitService::is_initialized()
                            && let Err(e) = git_service::GitService::init().await
                        {
                            Err(format!("Failed to initialize git: {e}"))
                        } else {
                            git_service::git_service()
                                .read_file(&repository, &file_path, Some(&git_ref))
                                .await
                        }
                    }
                };
                if read.is_stale(stamp) {
                    return;
                }
                match content_res {
                    Ok(content) => {
                        original_content.set(content.clone());
                        file_content.set(content);
                        unsaved.mark_saved(*content_hash.read());
                    }
                    Err(e) => {
                        error_message.set(Some(format!("Failed to load file: {}", e)));
                        file_load_failed.set(true);
                    }
                }
                file_loading.set(false);
            });
        },
    ));

    let repo_name = match &*repo.loaded.read() {
        Some(Ok(r)) => r.name.clone().unwrap_or_else(|| r.id.clone()),
        _ => "Repository".to_string(),
    };
    let active_path = if editing {
        file_path.clone()
    } else {
        typed_path.read().clone()
    };
    let current_commit = commit_message.read().clone();
    let default_commit_msg = if editing {
        format!("Edit {}", filename_from_path(&active_path))
    } else if active_path.is_empty() {
        "Add new file".to_string()
    } else {
        format!("Create {}", filename_from_path(&active_path))
    };
    let repo_ok = repo
        .loaded
        .read()
        .as_ref()
        .is_some_and(|loaded| loaded.is_ok());
    let has_changes = *file_content.read() != *original_content.read();
    let can_submit = !*success.read()
        && if editing {
            has_changes && !*submitting.read() && !*file_load_failed.read()
        } else {
            !typed_path.read().is_empty()
                && path_error.read().is_none()
                && !*submitting.read()
                && repo_ok
        };
    let back_to = if editing {
        crate::route_paths::code_repo_path(&(naddr.clone()), "blob", &(crate::components::code::file_tree::encode_git_ref_param(&git_ref)), &(path.clone()))
    } else {
        crate::route_paths::code_repo_path(&(naddr.clone()), "tree", "HEAD", &[])
    };

    let file_path_for_submit = file_path.clone();
    let naddr_for_submit = naddr.clone();
    let handle_submit = use_callback(move |_: ()| {
        if *submitting.peek() || *success.peek() {
            return;
        }
        let content = file_content.read().clone();
        let msg = commit_message.read().clone();
        let opts = nostr_options.read().clone();
        let (path, original) = if editing {
            if *file_load_failed.peek() {
                error_message.set(Some("Cannot submit: base file failed to load".to_string()));
                return;
            }
            let old = original_content.read().clone();
            if content == old {
                error_message.set(Some("No changes made to the file".to_string()));
                return;
            }
            (file_path_for_submit.clone(), Some(old))
        } else {
            let path = typed_path.read().clone();
            if let Some(err) = validate_file_path(&path) {
                path_error.set(Some(err));
                return;
            }
            path_error.set(None);
            (path, None)
        };

        let final_msg = if !msg.trim().is_empty() {
            msg
        } else if original.is_some() {
            format!("Edit {}", filename_from_path(&path))
        } else if path.is_empty() {
            "Add new file".to_string()
        } else {
            format!("Create {}", filename_from_path(&path))
        };

        submitting.set(true);
        error_message.set(None);

        let naddr_inner = naddr_for_submit.clone();
        spawn(async move {
            match publish_file_patch(
                &naddr_inner,
                &path,
                &content,
                original.as_deref(),
                &final_msg,
                &opts,
            )
            .await
            {
                Ok(()) => {
                    unsaved.mark_saved(*content_hash.peek());
                    success.set(true);
                    submitting.set(false);
                }
                Err(e) => {
                    error_message.set(Some(e));
                    submitting.set(false);
                }
            }
        });
    });

    let on_path_change = move |evt: Event<FormData>| {
        let val = evt.value();
        typed_path.set(val.clone());
        if !val.is_empty() {
            path_error.set(validate_file_path(&val));
        } else {
            path_error.set(None);
        }
    };

    let path_class = {
        let base = "w-full px-3.5 py-2.5 bg-background border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2";
        if path_error.read().is_some() {
            format!("{base} focus:ring-destructive border-destructive/50")
        } else {
            format!("{base} focus:ring-blue-500/50 border-border")
        }
    };
    let repo_line = if editing {
        "Editing"
    } else {
        "Creating new file in"
    };
    let preview_diff = if *editor_tab.read() == "diff" {
        let p = if active_path.is_empty() {
            "untitled.txt"
        } else {
            active_path.as_str()
        };
        if editing {
            generate_unified_diff(p, &original_content.read(), &file_content.read(), 3)
        } else {
            generate_new_file_diff(p, &file_content.read())
        }
    } else {
        String::new()
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: if editing {
                "Edit File".to_string()
            } else {
                "New File".to_string()
            },
            subtitle: Some(format!("NIP-34 Kind 1617 · {repo_name}")),
            width: ComposerWidth::Standard,
            back_route: Some(back_to.clone().into()),
            submit_label: if editing {
                "Submit Patch".to_string()
            } else {
                "Create File Patch".to_string()
            },
            submitting_label: if editing {
                "Submitting…".to_string()
            } else {
                "Creating…".to_string()
            },
            can_submit,
            is_submitting: *submitting.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *success.read() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-emerald-500/12 flex items-center justify-center",
                            CheckCircleIcon { class: "w-8 h-8 text-emerald-500".to_string() }
                        }
                        div { class: "space-y-1",
                            h2 { class: "font-bold text-lg",
                                if editing { "Patch Submitted" } else { "File Patch Created" }
                            }
                            p { class: "text-sm text-muted-foreground",
                                "Your NIP-34 Kind 1617 unified diff patch has been published to the repository's relays."
                            }
                        }
                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 transition",
                            "Back to Repository"
                        }
                    }
                }
            } else {
                match &*repo.loaded.read() {
                    None => rsx! {
                        div { class: "p-4 bg-card border border-border/60 rounded-2xl animate-pulse",
                            div { class: "h-4 bg-muted rounded w-48" }
                        }
                    },
                    Some(Err(err)) => rsx! {
                        div { class: "p-4 bg-destructive/10 border border-destructive/25 rounded-2xl text-destructive text-sm",
                            "Failed to load repository: {err}"
                        }
                    },
                    Some(Ok(_)) => rsx! {
                        div { class: "px-4 py-3 bg-card border border-border/60 rounded-2xl text-sm text-muted-foreground",
                            "{repo_line} "
                            if editing {
                                span { class: "font-mono text-foreground", "{file_path}" }
                                " in "
                            }
                            span { class: "font-semibold text-foreground", "{repo_name}" }
                        }
                    },
                }

                ComposerCard {
                    title: Some("File Patch".to_string()),
                    description: Some("Generates a minimal unified diff published as a NIP-34 Kind 1617 Git patch.".to_string()),

                    if !editing {
                        ComposerField {
                            label: "File Path".to_string(),
                            required: true,
                            helper: Some("Path relative to the repository root.".to_string()),
                            error: path_error.read().clone(),
                            input {
                                id: "file-path-input",
                                class: "{path_class}",
                                r#type: "text",
                                placeholder: "path/to/file.rs",
                                value: "{typed_path}",
                                aria_describedby: if path_error.read().is_some() { "path-error" } else { "" },
                                oninput: on_path_change,
                            }
                        }
                    }

                    ComposerSegmentedControl {
                        options: vec![
                            SegmentedOption::new("edit", "Edit"),
                            SegmentedOption::new("diff", "Preview Diff"),
                        ],
                        value: editor_tab.read().clone(),
                        on_change: move |v| editor_tab.set(v),
                    }

                    if *editor_tab.read() == "diff" {
                        if preview_diff.trim().is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground border border-border/60 rounded-xl",
                                "No changes to preview yet."
                            }
                        } else {
                            DiffViewer {
                                content: preview_diff,
                                is_cover_letter: false,
                            }
                        }
                    } else {
                        ComposerField { label: "Content".to_string(),
                            if *file_loading.read() {
                                div { class: "w-full h-[380px] bg-muted rounded-xl animate-pulse" }
                            } else {
                                textarea {
                                    id: "file-content-textarea",
                                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 min-h-[380px] resize-y",
                                    placeholder: "File content...",
                                    value: "{file_content}",
                                    oninput: move |evt: Event<FormData>| file_content.set(evt.value()),
                                }
                            }
                        }
                    }

                    ComposerField {
                        label: "Commit Message".to_string(),
                        helper: Some("Leave blank to use the default commit message.".to_string()),
                        input {
                            id: "commit-message-input",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "text",
                            placeholder: "{default_commit_msg}",
                            value: "{current_commit}",
                            oninput: move |evt: Event<FormData>| commit_message.set(evt.value()),
                        }
                    }
                }

                NostrPublishOptionsBar {
                    state: nostr_options,
                    caps: NostrOptionsCaps::LONGFORM,
                    event_kind: 1617,
                    disabled: *submitting.read(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_is_one_hunk_of_added_lines() {
        let diff = build_new_file_diff("src/main.rs", "fn main() {\n}\n", "Ada", "abc", "Add main");
        assert!(diff.contains("Subject: [PATCH] Add main\n"));
        assert!(diff.contains("diff --git a/src/main.rs b/src/main.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/main.rs\n@@ -0,0 +1,2 @@\n+fn main() {\n+}\n"));
    }

    #[test]
    fn a_missing_newline_is_noted() {
        let diff = build_new_file_diff("f", "one", "", "abc", "m");
        assert!(diff.ends_with("@@ -0,0 +1,1 @@\n+one\n\\ No newline at end of file\n"), "{diff}");
        let empty = build_new_file_diff("f", "", "", "abc", "m");
        assert!(empty.ends_with("@@ -0,0 +0,0 @@\n"), "{empty}");
    }

    #[test]
    fn an_edit_produces_minimal_myers_hunk() {
        let diff = build_edit_file_diff("f", "a\nb\n", "a\nc\n", "Ada", "abc", "m");
        assert!(diff.contains("@@ -1,2 +1,2 @@\n a\n-b\n+c\n"), "{diff}");
        assert!(!diff.contains("-a\n"), "unchanged context line must stay context");
    }

    #[test]
    fn a_path_is_validated() {
        assert_eq!(validate_file_path("src/main.rs"), None);
        assert_eq!(validate_file_path("docs/my guide.md"), None);
        assert_eq!(validate_file_path(""), Some("File path is required".to_string()));
        assert!(validate_file_path("/abs").is_some());
        assert!(validate_file_path("a/../b").is_some());
        assert!(validate_file_path("a//b").is_some());
    }

    #[test]
    fn the_filename_is_the_last_segment() {
        assert_eq!(filename_from_path("a/b/c.rs"), "c.rs");
        assert_eq!(filename_from_path("c.rs"), "c.rs");
    }
}
