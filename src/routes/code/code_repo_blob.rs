//! Code Repository Blob Page
//!
//! Displays file content at a specific path and ref with REST fast-path, binary/image
//! preview, pure-Rust syntax highlighting, Blame & Edit actions, and contextual AI handoff.
use crate::components::code::{
    decode_git_ref_param, encode_git_ref_param, CodeRepoShell,
};
use crate::components::icons;
use crate::components::{
    BranchSelector, CodeFileViewer, CodeFileViewerSkeleton, FilePathBreadcrumb,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{
    fetch_repo_state, fetch_repository, file_fetcher, git_service,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{auth_store, nostr_client};
use crate::utils::is_safe_path;
use crate::utils::nip34::{decode_naddr, Repository};
use base64::Engine;
use dioxus::prelude::*;

fn is_tree_error(err: &str) -> bool {
    let lower = err.to_lowercase();
    lower.contains("is a tree")
        || lower.contains("is a directory")
        || lower.contains("not a blob")
        || lower.contains("kind tree")
}

fn image_mime_for_filename(filename: &str) -> Option<&'static str> {
    let ext = filename.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

#[component]
pub fn CodeRepoBlob(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    let path_str = path.join("/");
    let decoded_ref = decode_git_ref_param(&git_ref);
    let encoded_ref = encode_git_ref_param(&decoded_ref);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut content = use_signal(String::new);
    let mut image_data_url = use_signal(|| None::<String>);
    let mut branches = use_signal(Vec::<String>::new);
    let mut tags = use_signal(Vec::<String>::new);
    let mut repo_signal = use_signal(|| None::<Repository>);
    let mut is_directory = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);
    let filename = path_str.rsplit('/').next().unwrap_or(&path_str).to_string();
    let stale_gen = use_stale_guard();

    use_effect(use_reactive(
        (&naddr, &decoded_ref, &path_str, &reload_tick),
        move |(naddr, git_ref, path_str, _tick)| {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            if !client_initialized {
                return;
            }
            is_directory.set(false);
            repo_signal.set(None);
            content.set(String::new());
            image_data_url.set(None);
            branches.set(Vec::new());
            tags.set(Vec::new());
            let current_gen = stale_gen.bump();
            loading.set(true);
            error.set(None);
            spawn(async move {
                if !is_safe_path(&path_str) {
                    log::warn!("Path traversal attempt blocked: {}", path_str);
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    error.set(Some("Invalid path".to_string()));
                    loading.set(false);
                    return;
                }
                let repo = match fetch_repository(&naddr).await {
                    Ok(r) => r,
                    Err(e) => {
                        if stale_gen.current() != current_gen {
                            return;
                        }
                        error.set(Some(format!("Failed to load repository: {e}")));
                        loading.set(false);
                        return;
                    }
                };
                if stale_gen.current() != current_gen {
                    return;
                }
                repo_signal.set(Some(repo.clone()));

                let mut resolved_ref = git_ref.clone();
                let mut state_branches = Vec::new();
                let mut state_tags = Vec::new();
                if let Ok(coord) = decode_naddr(&repo.naddr)
                    && let Ok(Some(state)) = fetch_repo_state(&coord, &repo.relays).await
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    state_branches = state.ordered_branches();
                    state_tags = state.tags.keys().cloned().collect();
                    if resolved_ref == "HEAD"
                        && let Some(ref head) = state.head_branch
                    {
                        resolved_ref = head.clone();
                    }
                }

                let file_name = path_str.rsplit('/').next().unwrap_or(&path_str);
                let img_mime = image_mime_for_filename(file_name);

                // Fast-path: try forge REST API first (no clone needed)
                let mut loaded = false;
                if let Some(mime) = img_mime {
                    if let Ok(bytes) =
                        file_fetcher::fetch_file_bytes(&repo, &path_str, Some(&resolved_ref)).await
                    {
                        if stale_gen.current() != current_gen {
                            return;
                        }
                        if bytes.len() <= 5 * 1024 * 1024 {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            image_data_url.set(Some(format!("data:{mime};base64,{b64}")));
                            loaded = true;
                        }
                    }
                } else if let Ok(text) =
                    file_fetcher::fetch_file(&repo, &path_str, Some(&resolved_ref)).await
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    content.set(text);
                    loaded = true;
                }

                if loaded {
                    let (rest_branches, rest_tags) = futures::join!(
                        file_fetcher::fetch_branches_rest(&repo),
                        file_fetcher::fetch_tags_rest(&repo),
                    );
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    if let Ok(b) = rest_branches
                        && !b.is_empty()
                    {
                        branches.set(b);
                    } else if !state_branches.is_empty() {
                        branches.set(state_branches);
                    }
                    if let Ok(t) = rest_tags
                        && !t.is_empty()
                    {
                        tags.set(t);
                    } else if !state_tags.is_empty() {
                        tags.set(state_tags);
                    }
                    loading.set(false);
                    return;
                }

                // Fallback: GitService clone
                if !git_service::GitService::is_initialized()
                    && let Err(e) = git_service::GitService::init().await
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    error.set(Some(format!("Failed to initialize git: {e}")));
                    loading.set(false);
                    return;
                }
                if stale_gen.current() != current_gen {
                    return;
                }

                if let Some(mime) = img_mime {
                    match git_service()
                        .read_file_bytes(&repo, &path_str, Some(&resolved_ref))
                        .await
                    {
                        Ok(bytes) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            if bytes.len() <= 5 * 1024 * 1024 {
                                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                image_data_url.set(Some(format!("data:{mime};base64,{b64}")));
                            } else {
                                content.set(String::from_utf8_lossy(&bytes).into_owned());
                            }
                        }
                        Err(e) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            if is_tree_error(&e) {
                                is_directory.set(true);
                            } else {
                                error.set(Some(format!("Failed to load file: {e}")));
                            }
                        }
                    }
                } else {
                    match git_service()
                        .read_file(&repo, &path_str, Some(&resolved_ref))
                        .await
                    {
                        Ok(file_content) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            content.set(file_content);
                        }
                        Err(e) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            if is_tree_error(&e) {
                                is_directory.set(true);
                            } else {
                                error.set(Some(format!("Failed to load file: {e}")));
                            }
                        }
                    }
                }

                if stale_gen.current() != current_gen {
                    return;
                }
                if let Ok(branch_list) = git_service().get_branches(&repo).await
                    && !branch_list.is_empty()
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    branches.set(branch_list);
                } else if !state_branches.is_empty() {
                    branches.set(state_branches);
                }
                if let Ok(tag_list) = git_service().get_tags(&repo).await
                    && !tag_list.is_empty()
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    tags.set(tag_list);
                } else if !state_tags.is_empty() {
                    tags.set(state_tags);
                }
                loading.set(false);
            });
        },
    ));

    use_effect(use_reactive(
        (&naddr, &encoded_ref, &path, &path_str),
        move |(naddr, git_ref, path, path_str)| {
            if *is_directory.read() && is_safe_path(&path_str) {
                let nav = navigator();
                nav.replace(Route::CodeRepoTree {
                    naddr,
                    git_ref,
                    path,
                });
            }
        },
    ));

    let repo_snapshot = repo_signal();
    let repo_name = repo_snapshot
        .as_ref()
        .map(|r| r.display_name().to_string())
        .unwrap_or_else(|| "Repository".to_string());
    let is_owner = repo_snapshot.as_ref().is_some_and(|r| {
        auth_store::AUTH_STATE
            .read()
            .pubkey
            .as_deref()
            .is_some_and(|pk| pk.eq_ignore_ascii_case(&r.pubkey))
    });
    let parent_segments: Vec<String> = if path.len() > 1 {
        path[..path.len() - 1].to_vec()
    } else {
        Vec::new()
    };

    #[cfg(feature = "ai_chat")]
    let ai_action = {
        let f_path = path_str.clone();
        let f_name = filename.clone();
        let f_content = content();
        let f_ref = decoded_ref.clone();
        let f_naddr = naddr.clone();
        let f_path_vec = path.clone();
        let f_encoded_ref = encoded_ref.clone();
        Some(rsx! {
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                title: "Ask AI about this file",
                onclick: move |_| {
                    let preview: String = f_content.chars().take(3600).collect();
                    crate::stores::ui::ai_chat_seed_store::open_quick_ai(
                        crate::stores::ui::ai_chat_seed_store::AiContextPayload {
                            kind: crate::stores::ui::ai_chat_seed_store::AiContextKind::CodeFile,
                            title: f_name.clone(),
                            subtitle: Some(format!("{f_path} @ {f_ref}")),
                            excerpt: f_content.lines().take(3).collect::<Vec<_>>().join(" "),
                            system_context: format!(
                                "Source file `{f_path}` (ref `{f_ref}`):\n\n```\n{preview}\n```"
                            ),
                            source_route: Some(Route::CodeRepoBlob {
                                naddr: f_naddr.clone(),
                                git_ref: f_encoded_ref.clone(),
                                path: f_path_vec.clone(),
                            }),
                            suggested_prompts: vec![
                                crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                    "Explain file",
                                    "Explain the purpose and architecture of this file.",
                                ),
                                crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                    "Find bugs",
                                    "Review this file for bugs, panics, or security edge cases.",
                                ),
                                crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                    "Write tests",
                                    "Suggest unit tests for the main functions in this file.",
                                ),
                            ],
                            auto_prompt: None,
                        },
                    );
                },
                icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                span { "Ask AI" }
            }
        })
    };
    #[cfg(not(feature = "ai_chat"))]
    let ai_action: Option<Element> = None;

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: filename.clone(),
            subtitle: Some(format!("{repo_name} · {decoded_ref}")),
            title_icon: Some(rsx! { icons::FileSheetIcon { class: "w-5 h-5".to_string() } }),
            back_to: Some(Route::CodeRepoTree {
                naddr: naddr.clone(),
                git_ref: encoded_ref.clone(),
                path: parent_segments,
            }),
            back_label: "Back to directory".to_string(),
            active_tab: Some("code".to_string()),
            is_owner,
            trailing: Some(rsx! {
                div { class: "flex items-center gap-1.5",
                    Link {
                        to: Route::CodeRepoBlame {
                            naddr: naddr.clone(),
                            git_ref: encoded_ref.clone(),
                            path: path.clone(),
                        },
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition",
                        icons::ClockIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline", "Blame" }
                    }
                    if *HAS_SIGNER.read() && image_data_url.read().is_none() {
                        Link {
                            to: Route::CodeRepoEditFile {
                                naddr: naddr.clone(),
                                git_ref: encoded_ref.clone(),
                                path: path.clone(),
                            },
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            icons::EditIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Edit" }
                        }
                    }
                }
            }),
            sub_bar: Some(rsx! {
                div { class: "flex items-center gap-3 flex-wrap",
                    BranchSelector {
                        branches: branches(),
                        tags: tags(),
                        current_ref: encoded_ref.clone(),
                        naddr: naddr.clone(),
                        path: path_str.clone(),
                        is_blob: true,
                    }
                    FilePathBreadcrumb {
                        naddr: naddr.clone(),
                        git_ref: encoded_ref.clone(),
                        path: path_str.clone(),
                    }
                }
            }),
            if loading() {
                CodeFileViewerSkeleton {}
            } else if let Some(err) = error() {
                div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                        icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                    }
                    h3 { class: "font-semibold text-base", "Unable to Load File" }
                    p { class: "text-sm text-muted-foreground", "{err}" }
                    div { class: "flex items-center justify-center gap-3 pt-1",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                        Link {
                            to: Route::CodeRepoTree {
                                naddr: naddr.clone(),
                                git_ref: encoded_ref.clone(),
                                path: vec![],
                            },
                            class: "px-4 py-2 text-sm font-medium border border-border hover:bg-accent rounded-lg transition",
                            "Back to Repository Root"
                        }
                    }
                }
            } else if let Some(ref data_url) = *image_data_url.read() {
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
                    div { class: "px-4 py-2.5 bg-muted/40 border-b border-border/60 flex items-center justify-between text-sm",
                        span { class: "font-mono font-medium", "{filename}" }
                        span { class: "text-xs text-muted-foreground", "Image preview" }
                    }
                    div { class: "p-6 flex items-center justify-center bg-muted/20",
                        img {
                            src: "{data_url}",
                            alt: "{filename}",
                            class: "max-w-full max-h-[70vh] rounded-lg border border-border/50 object-contain",
                        }
                    }
                }
            } else {
                CodeFileViewer {
                    content: content(),
                    filename: filename.clone(),
                    git_ref: decoded_ref.clone(),
                    extra_actions: ai_action,
                }
            }
        }
    }
}
