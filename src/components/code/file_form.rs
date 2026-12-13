//! Changing one file of a repository in the browser — editing an existing
//! one, or creating a new one — and publishing the change as a patch
//! (NIP-34 kind 1617) for the maintainers to apply.

use crate::components::code::page_header::{CodeIcon, CodePageHeader};
use crate::components::icons::{CheckCircleIcon, InfoIcon};
use crate::components::ApiAuthRequiredState;
use crate::hooks::{calculate_multi_hash, use_code_repo, use_stale_guard, use_unsaved_changes};
use crate::routes::Route;
use crate::services::git_hosting::git_service;
use crate::stores::auth_store;
use crate::stores::nostr_client::{get_client, HAS_SIGNER};
use crate::utils::nip34::decode_repo_naddr;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind, Tag};

/// A file's size, at most, for a patch built in the browser.
const MAX_FILE_SIZE: usize = 512 * 1024;

/// Validate a file path for repository use.
/// Returns an error message if the path is invalid.
fn validate_file_path(path: &str) -> Option<String> {
    if path.is_empty() {
        return Some("File path is required".to_string());
    }
    if path.len() > 4096 {
        return Some("Path must not exceed 4096 characters".to_string());
    }
    if path.starts_with('/') {
        return Some("Path must not start with /".to_string());
    }
    if path.contains('\0') {
        return Some("Path must not contain null bytes".to_string());
    }
    if path.contains('\n') || path.contains('\r') {
        return Some("Path must not contain newline characters".to_string());
    }
    if path.chars().any(|c| c.is_control()) {
        return Some("Path must not contain control characters".to_string());
    }
    if path.chars().any(|c| c.is_whitespace()) {
        return Some("Path must not contain whitespace".to_string());
    }
    if path
        .split('/')
        .any(|segment| segment == ".." || segment == ".")
    {
        return Some("Path must not contain . or .. segments".to_string());
    }
    if path.contains('\\') {
        return Some("Backslash path separators are not allowed".to_string());
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Some("Path must not contain empty segments (double slashes)".to_string());
        }
    }
    None
}

/// Extract the filename from a file path (last segment).
fn filename_from_path(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The header every patch carries: who wrote it, and why.
fn patch_header(path: &str, author_pubkey: &str, commit_message: &str) -> String {
    let mut diff = String::new();
    diff.push_str(&format!("From: {}\n", author_pubkey));
    diff.push_str(&format!("Subject: {}\n", commit_message));
    diff.push_str("\n---\n");
    diff.push_str(&format!("diff --git a/{path} b/{path}\n"));
    diff
}

/// The lines of `content`, each prefixed with `prefix`, and the note for a
/// last line that has no newline after it.
fn diff_lines(prefix: char, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        out.push(prefix);
        out.push_str(line);
        out.push('\n');
        if index == lines.len() - 1 && !content.ends_with('\n') {
            out.push_str("\\ No newline at end of file\n");
        }
    }
    out
}

/// Build a unified diff for editing an existing file.
fn build_edit_file_diff(
    path: &str,
    old_content: &str,
    new_content: &str,
    author_pubkey: &str,
    commit_message: &str,
) -> String {
    let old_lines = old_content.lines().count();
    let new_lines = new_content.lines().count();
    let mut diff = patch_header(path, author_pubkey, commit_message);
    diff.push_str(&format!("--- a/{path}\n"));
    diff.push_str(&format!("+++ b/{path}\n"));
    diff.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        1.min(old_lines),
        old_lines,
        1.min(new_lines),
        new_lines
    ));
    diff.push_str(&diff_lines('-', old_content));
    diff.push_str(&diff_lines('+', new_content));
    diff
}

/// Build a unified diff for a new file creation.
fn build_new_file_diff(
    path: &str,
    content: &str,
    author_pubkey: &str,
    commit_message: &str,
) -> String {
    let line_count = content.lines().count();
    let mut diff = patch_header(path, author_pubkey, commit_message);
    diff.push_str("new file mode 100644\n");
    diff.push_str("--- /dev/null\n");
    diff.push_str(&format!("+++ b/{path}\n"));
    if line_count > 0 {
        diff.push_str(&format!("@@ -0,0 +1,{line_count} @@\n"));
    } else {
        diff.push_str("@@ -0,0 +0,0 @@\n");
    }
    diff.push_str(&diff_lines('+', content));
    diff
}

/// Publish the change as a Kind 1617 GitPatch event: a new file when
/// `original` is `None`, an edit of the file as it was otherwise.
async fn publish_file_patch(
    naddr: &str,
    path: &str,
    content: &str,
    original: Option<&str>,
    commit_message: &str,
) -> Result<(), String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Please sign in first.".to_string());
    }

    // The path and the message are interpolated into the patch's headers.
    let hashtag = match original {
        None => {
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
            "new-file"
        }
        Some(_) => {
            if path.contains('\n')
                || path.contains('\r')
                || path.contains('\0')
                || path
                    .split('/')
                    .any(|s| s == ".." || s == "." || s.is_empty())
                || path.starts_with('/')
                || path.contains('\\')
            {
                return Err("Invalid file path".to_string());
            }
            if path.chars().any(|c| c.is_ascii_whitespace()) {
                return Err("File path must not contain whitespace".into());
            }
            if commit_message.contains('\n') || commit_message.contains('\r') {
                return Err("Commit message must not contain newline characters".to_string());
            }
            "edit-file"
        }
    };

    // Decode the repository coordinate
    let (coordinate, _relay_hints) =
        decode_repo_naddr(naddr).map_err(|e| format!("Invalid repository address: {}", e))?;

    // Get current user's public key for the From header
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get public key: {}", e))?;

    let diff_content = match original {
        None => build_new_file_diff(path, content, &pubkey.to_hex(), commit_message),
        Some(original) => {
            build_edit_file_diff(path, original, content, &pubkey.to_hex(), commit_message)
        }
    };

    let builder = EventBuilder::new(Kind::GitPatch, &diff_content)
        .tag(Tag::coordinate(coordinate.clone(), None))
        .tag(Tag::public_key(coordinate.public_key))
        .tag(Tag::custom("subject", [commit_message]))
        .tag(Tag::hashtag(hashtag));

    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::GitHosting,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;

    Ok(())
}

/// The file form. With a `git_ref` and a `path`, it edits that file as of
/// that ref; without them, it creates a file whose path the reader types.
/// Either way the change goes to the maintainers as a patch.
#[component]
pub fn CodeFileForm(
    naddr: String,
    #[props(default)]
    git_ref: Option<String>,
    #[props(default)]
    path: Vec<String>,
) -> Element {
    let editing = git_ref.is_some();
    let git_ref = git_ref.unwrap_or_default();
    let file_path = path.join("/");
    let mut typed_path = use_signal(String::new);
    let mut file_content = use_signal(String::new);
    let mut original_content = use_signal(String::new);
    let mut commit_message = use_signal(String::new);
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

    // Another file to change: the form starts over.
    use_effect(use_reactive((&git_ref, &file_path), move |_| {
        success.set(false);
        commit_message.set(String::new());
        error_message.set(None);
        path_error.set(None);
        file_load_failed.set(false);
        file_content.set(String::new());
        original_content.set(String::new());
        typed_path.set(String::new());
        unsaved.reset();
    }));

    // For an edit, the file itself: read once the repository is on the
    // page. A read that lands after the route named another is dropped.
    use_effect(use_reactive((&git_ref, &file_path), move |(git_ref, file_path)| {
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
            if !git_service::GitService::is_initialized() {
                if let Err(e) = git_service::GitService::init().await {
                    if read.is_stale(stamp) {
                        return;
                    }
                    error_message.set(Some(format!("Failed to initialize git: {}", e)));
                    file_loading.set(false);
                    return;
                }
            }
            if read.is_stale(stamp) {
                return;
            }
            match git_service()
                .read_file(&repository, &file_path, Some(&git_ref))
                .await
            {
                Ok(content) => {
                    if read.is_stale(stamp) {
                        return;
                    }
                    original_content.set(content.clone());
                    file_content.set(content);
                    unsaved.mark_saved(*content_hash.read());
                }
                Err(e) => {
                    if read.is_stale(stamp) {
                        return;
                    }
                    error_message.set(Some(format!("Failed to load file: {}", e)));
                    file_load_failed.set(true);
                }
            }
            file_loading.set(false);
        });
    }));

    // Auth gate
    if !auth_store::AUTH_STATE.read().is_authenticated {
        let description = if editing {
            "Connect with your Nostr identity to edit files."
        } else {
            "Connect with your Nostr identity to create files."
        };
        return rsx! {
            ApiAuthRequiredState {
                description: Some(description.to_string()),
                back_to: Some(Route::AddressViewer { address: naddr.clone() }),
                back_label: "Back to Repository".to_string(),
            }
        };
    }

    let repo_name = match &*repo.loaded.read() {
        Some(Ok(r)) => r.name.clone().unwrap_or_else(|| r.id.clone()),
        _ => "Repository".to_string(),
    };
    let filename = if editing {
        file_path.clone()
    } else {
        typed_path.peek().clone()
    };
    let current_commit = commit_message.read().clone();
    // Derive default commit message from file path
    let default_commit_msg = if editing {
        format!("Edit {}", filename_from_path(&filename))
    } else if filename.is_empty() {
        "Add new file".to_string()
    } else {
        format!("Create {}", filename_from_path(&filename))
    };
    let repo_ok = repo
        .loaded
        .read()
        .as_ref()
        .is_some_and(|loaded| loaded.is_ok());
    let has_changes = *file_content.read() != *original_content.read();
    let can_submit = if editing {
        has_changes && !*submitting.read() && !*file_load_failed.read()
    } else {
        !typed_path.read().is_empty()
            && path_error.read().is_none()
            && !*submitting.read()
            && repo_ok
    };
    let back_to = if editing {
        Route::CodeRepoBlob {
            naddr: naddr.clone(),
            git_ref: git_ref.clone(),
            path: path.clone(),
        }
    } else {
        Route::CodeRepoTree {
            naddr: naddr.clone(),
            git_ref: "HEAD".to_string(),
            path: vec![],
        }
    };

    // Handle form submission
    let file_path_for_submit = file_path.clone();
    let naddr_for_submit = naddr.clone();
    let handle_submit = move |_| {
        if *submitting.peek() {
            return;
        }
        let content = file_content.read().clone();
        let msg = commit_message.read().clone();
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

        // Use custom message or default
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
            match publish_file_patch(&naddr_inner, &path, &content, original.as_deref(), &final_msg)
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
    };

    // Handle path input change with live validation
    let on_path_change = move |evt: Event<FormData>| {
        let val = evt.value();
        typed_path.set(val.clone());
        if !val.is_empty() {
            path_error.set(validate_file_path(&val));
        } else {
            path_error.set(None);
        }
    };

    // Success state
    if *success.read() {
        return rsx! {
            div { class: "min-h-screen flex items-center justify-center p-4",
                div { class: "text-center max-w-md",
                    div { class: "w-20 h-20 mx-auto mb-6 rounded-full bg-green-500/10 flex items-center justify-center",
                        CheckCircleIcon { class: "w-10 h-10 text-green-400".to_string() }
                    }
                    h2 { class: "font-semibold text-xl mb-2",
                        if editing { "Edit Submitted" } else { "File Created" }
                    }
                    p { class: "text-muted-foreground mb-6",
                        if editing {
                            "Your file edit patch has been published successfully."
                        } else {
                            "Your new file patch has been published successfully."
                        }
                    }
                    Link {
                        to: Route::AddressViewer { address: naddr.clone() },
                        class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        "Back to Repository"
                    }
                }
            }
        };
    }

    let path_class = {
        let base = "w-full px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2";
        if path_error.read().is_some() {
            format!("{base} focus:ring-destructive border border-destructive/50")
        } else {
            format!("{base} focus:ring-primary")
        }
    };
    let repo_line = if editing { "Editing" } else { "Creating new file in" };

    rsx! {
        div { class: "min-h-screen",
            CodePageHeader {
                back_to: back_to.clone(),
                back_label: if editing { "Back to file".to_string() } else { "Back to repository".to_string() },
                title: if editing { "Edit File".to_string() } else { "New File".to_string() },
                icon: if editing { CodeIcon::Edit } else { CodeIcon::NewFile },
            }

            div { class: "p-4 space-y-6 max-w-3xl mx-auto",
                // Repository context
                match &*repo.loaded.read() {
                    None => rsx! {
                        div { class: "p-4 bg-muted rounded-lg animate-pulse",
                            div { class: "h-4 bg-muted-foreground/20 rounded w-48" }
                        }
                    },
                    Some(Err(err)) => rsx! {
                        div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                            "Failed to load repository: {err}"
                        }
                    },
                    Some(Ok(_)) => rsx! {
                        div { class: "p-4 bg-muted rounded-lg",
                            p { class: "text-sm text-muted-foreground",
                                "{repo_line} "
                                if editing {
                                    span { class: "font-mono text-foreground", "{file_path}" }
                                    " in "
                                }
                                span { class: "font-medium text-foreground", "{repo_name}" }
                            }
                        }
                    },
                }

                // Error message
                if let Some(error) = error_message.read().as_ref() {
                    div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{error}"
                    }
                }

                // File path input (a new file's is typed; an edit's is the route's)
                if !editing {
                    div { class: "space-y-2",
                        label { class: "block text-sm font-medium", r#for: "file-path-input", "File path" }
                        input {
                            id: "file-path-input",
                            class: "{path_class}",
                            r#type: "text",
                            placeholder: "path/to/file.rs",
                            value: "{typed_path}",
                            aria_describedby: if path_error.read().is_some() { "path-error" } else { "" },
                            oninput: on_path_change,
                        }
                        if let Some(err) = path_error.read().as_ref() {
                            p { id: "path-error", class: "text-xs text-destructive", "{err}" }
                        } else {
                            p { class: "text-xs text-muted-foreground",
                                "Enter the path relative to the repository root"
                            }
                        }
                    }
                }

                // File content textarea
                div { class: "space-y-2",
                    label { class: "block text-sm font-medium", r#for: "file-content-textarea", "Content" }
                    if *file_loading.read() {
                        div { class: "w-full h-[400px] bg-muted rounded-lg animate-pulse" }
                    } else {
                        textarea {
                            id: "file-content-textarea",
                            class: "w-full px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary min-h-[400px] resize-y",
                            placeholder: "File content...",
                            value: "{file_content}",
                            oninput: move |evt: Event<FormData>| file_content.set(evt.value()),
                        }
                    }
                }

                // Commit message input
                div { class: "space-y-2",
                    label { class: "block text-sm font-medium", r#for: "commit-message-input", "Commit message" }
                    input {
                        id: "commit-message-input",
                        class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "text",
                        placeholder: "{default_commit_msg}",
                        value: "{current_commit}",
                        oninput: move |evt: Event<FormData>| commit_message.set(evt.value()),
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Leave blank to use the default message"
                    }
                }

                // Submit button
                div { class: "flex items-center gap-3",
                    button {
                        class: if can_submit {
                            "px-6 py-2.5 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition font-medium flex items-center gap-2"
                        } else {
                            "px-6 py-2.5 bg-primary/50 text-primary-foreground/50 rounded-lg font-medium flex items-center gap-2 cursor-not-allowed"
                        },
                        r#type: "button",
                        disabled: !can_submit,
                        onclick: handle_submit,
                        if *submitting.read() {
                            svg {
                                "aria-hidden": "true",
                                class: "w-4 h-4 animate-spin",
                                xmlns: "http://www.w3.org/2000/svg",
                                fill: "none",
                                view_box: "0 0 24 24",
                                circle {
                                    class: "opacity-25",
                                    cx: "12",
                                    cy: "12",
                                    r: "10",
                                    stroke: "currentColor",
                                    stroke_width: "4",
                                }
                                path {
                                    class: "opacity-75",
                                    fill: "currentColor",
                                    d: "M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"
                                }
                            }
                            if editing { "Submitting..." } else { "Creating..." }
                        } else if editing {
                            "Submit Edit"
                        } else {
                            "Create File"
                        }
                    }
                    Link {
                        to: back_to,
                        class: "px-4 py-2.5 text-muted-foreground hover:text-foreground transition text-sm",
                        "Cancel"
                    }
                }

                // Info note about patches
                div { class: "p-4 bg-primary/10 rounded-lg border border-primary/20",
                    div { class: "flex items-start gap-3",
                        div { class: "w-8 h-8 rounded-lg bg-primary/20 flex items-center justify-center shrink-0",
                            InfoIcon { class: "w-4 h-4 text-primary".to_string() }
                        }
                        div {
                            p { class: "text-sm",
                                span { class: "font-medium", "Git Patch" }
                                span { class: "text-muted-foreground",
                                    if editing {
                                        " - This creates an edit patch (NIP-34 Kind 1617) that will be submitted to the repository maintainers for review."
                                    } else {
                                        " - This creates a new file patch (NIP-34 Kind 1617) that will be submitted to the repository maintainers for review."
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A new file's diff: the headers, the mode, one hunk, every line added.
    #[test]
    fn a_new_file_is_one_hunk_of_added_lines() {
        let diff = build_new_file_diff("src/main.rs", "fn main() {\n}\n", "abc", "Add main");
        assert_eq!(
            diff,
            "From: abc\nSubject: Add main\n\n---\ndiff --git a/src/main.rs b/src/main.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/main.rs\n@@ -0,0 +1,2 @@\n+fn main() {\n+}\n"
        );
    }

    /// A last line without a newline says so; an empty file is an empty hunk.
    #[test]
    fn a_missing_newline_is_noted() {
        let diff = build_new_file_diff("f", "one", "abc", "m");
        assert!(diff.ends_with("@@ -0,0 +1,1 @@\n+one\n\\ No newline at end of file\n"), "{diff}");
        let empty = build_new_file_diff("f", "", "abc", "m");
        assert!(empty.ends_with("@@ -0,0 +0,0 @@\n"), "{empty}");
    }

    /// An edit's diff takes the old lines away and brings the new ones.
    #[test]
    fn an_edit_removes_the_old_lines_and_adds_the_new() {
        let diff = build_edit_file_diff("f", "a\nb\n", "a\nc\n", "abc", "m");
        assert_eq!(
            diff,
            "From: abc\nSubject: m\n\n---\ndiff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-a\n-b\n+a\n+c\n"
        );
    }

    #[test]
    fn a_path_is_validated() {
        assert_eq!(validate_file_path("src/main.rs"), None);
        assert_eq!(validate_file_path(""), Some("File path is required".to_string()));
        assert!(validate_file_path("/abs").is_some());
        assert!(validate_file_path("a/../b").is_some());
        assert!(validate_file_path("a b").is_some());
        assert!(validate_file_path("a//b").is_some());
    }

    #[test]
    fn the_filename_is_the_last_segment() {
        assert_eq!(filename_from_path("a/b/c.rs"), "c.rs");
        assert_eq!(filename_from_path("c.rs"), "c.rs");
    }
}
