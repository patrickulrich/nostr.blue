//! Code Repository Tree Page
//!
//! Displays the file tree for a repository at a specific path and ref.
//! Uses NIP-34 RepoState (30618) + forge REST fast-paths before falling back to
//! `GitService` clone, preserves slashed branch names (`feature/foo`), and exposes
//! "Find file", "New File", and "Upload" actions inside `CodeRepoShell`.
use crate::components::code::{
    decode_git_ref_param, encode_git_ref_param, CodeRepoShell, FuzzyFinder,
};
use crate::components::icons;
use crate::components::{BranchSelector, CodeFileTree, FilePathBreadcrumb, FileTreeSkeleton};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::{
    fetch_repo_state, fetch_repository,
    file_fetcher::{self, EntryType},
    git_service,
};
use crate::services::git_types::FileEntry;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{auth_store, nostr_client};
use crate::utils::is_safe_path;
use crate::utils::nip34::{decode_naddr, Repository};
use dioxus::prelude::*;
use dioxus::core::use_drop;
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

#[component]
pub fn CodeRepoTree(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    let path = path.join("/");
    let decoded_ref = decode_git_ref_param(&git_ref);
    let encoded_ref = encode_git_ref_param(&decoded_ref);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut files = use_signal(Vec::<FileEntry>::new);
    let mut branches = use_signal(Vec::<String>::new);
    let mut tags = use_signal(Vec::<String>::new);
    let mut repo_signal = use_signal(|| None::<Repository>);
    let mut show_fuzzy_finder = use_signal(|| false);
    let mut all_file_paths = use_signal(Vec::<String>::new);
    let mut reload_tick = use_signal(|| 0u32);

    #[allow(unused_variables, unused_mut)]
    #[cfg(feature = "web")]
    let mut t_key_closure =
        use_signal(|| None::<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::KeyboardEvent)>>);
    #[allow(unused_variables, unused_mut)]
    #[cfg(not(feature = "web"))]
    let mut t_key_closure = use_signal(|| None::<()>);

    // Keyboard shortcut: press 't' to open fuzzy finder
    use_hook(move || {
        #[cfg(feature = "web")]
        {
            let Some(window) = web_sys::window() else {
                return;
            };
            let closure = Closure::wrap(Box::new(move |event: web_sys::KeyboardEvent| {
                if let Some(target) = event.target()
                    && let Some(element) = target.dyn_ref::<web_sys::HtmlElement>()
                {
                    let tag = element.tag_name().to_lowercase();
                    if tag == "input" || tag == "textarea" || tag == "select" {
                        return;
                    }
                    if element.is_content_editable() {
                        return;
                    }
                }
                if event.key() == "t" && !event.ctrl_key() && !event.meta_key() && !event.alt_key()
                {
                    event.prevent_default();
                    show_fuzzy_finder.set(true);
                }
            }) as Box<dyn FnMut(_)>);

            if window
                .add_event_listener_with_callback("keydown", closure.as_ref().unchecked_ref())
                .is_ok()
            {
                t_key_closure.set(Some(closure));
            }
        }
    });

    use_drop(move || {
        #[cfg(feature = "web")]
        if let Some(closure) = t_key_closure.write().take()
            && let Some(window) = web_sys::window()
        {
            let _ = window
                .remove_event_listener_with_callback("keydown", closure.as_ref().unchecked_ref());
        }
    });

    // Clear cached file paths when repo or ref changes
    let finder_cache_key = use_memo(use_reactive((&naddr, &decoded_ref), |(n, g)| {
        format!("{n}:{g}")
    }));
    use_effect(move || {
        let _key = finder_cache_key.read();
        all_file_paths.set(Vec::new());
    });

    // Fetch all file paths lazily when the fuzzy finder opens
    {
        let ref_for_finder = decoded_ref.clone();
        use_effect(move || {
            let is_open = *show_fuzzy_finder.read();
            let paths_empty = all_file_paths.read().is_empty();
            if is_open
                && paths_empty
                && let Some(repo) = repo_signal.read().clone()
            {
                let ref_str = ref_for_finder.clone();
                let cache_key = finder_cache_key.read().clone();
                spawn(async move {
                    if let Ok(paths) =
                        file_fetcher::fetch_all_file_paths(&repo, Some(&ref_str)).await
                    {
                        if *finder_cache_key.peek() == cache_key {
                            all_file_paths.set(paths);
                        }
                        return;
                    }
                    if git_service::GitService::is_initialized()
                        || git_service::GitService::init().await.is_ok()
                    {
                        if let Ok(paths) = git_service::git_service()
                            .list_all_files(&repo, Some(&ref_str))
                            .await
                        {
                            if *finder_cache_key.peek() == cache_key {
                                all_file_paths.set(paths);
                            }
                        } else {
                            log::warn!("Failed to load file paths for fuzzy finder");
                        }
                    }
                });
            }
        });
    }

    let stale_gen = use_stale_guard();
    use_effect(use_reactive(
        (&naddr, &decoded_ref, &path, &reload_tick),
        move |(naddr, git_ref, path, _tick)| {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            if !client_initialized {
                return;
            }
            let current_gen = stale_gen.bump();
            spawn(async move {
                loading.set(true);
                error.set(None);
                if !path.is_empty() && !is_safe_path(&path) {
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
                        error.set(Some(format!("Repository not found: {e}")));
                        loading.set(false);
                        return;
                    }
                };
                if stale_gen.current() != current_gen {
                    return;
                }
                repo_signal.set(Some(repo.clone()));

                // Fast-path 1: hydrate branches & tags from NIP-34 Kind 30618 RepoState
                let mut resolved_ref = git_ref.clone();
                let mut state_branches: Vec<String> = Vec::new();
                let mut state_tags: Vec<String> = Vec::new();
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

                // Fast-path 2: REST directory listing (GitHub/GitLab/Codeberg) — zero git clone!
                let mut loaded_via_rest = false;
                if let Ok(rest_entries) =
                    file_fetcher::fetch_directory(&repo, &path, Some(&resolved_ref)).await
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    let converted: Vec<FileEntry> = rest_entries
                        .into_iter()
                        .map(|e| FileEntry {
                            name: e.name,
                            entry_type: match e.entry_type {
                                EntryType::Directory => "tree".to_string(),
                                _ => "blob".to_string(),
                            },
                            path: e.path,
                        })
                        .collect();
                    files.set(converted);
                    loaded_via_rest = true;

                    // Fill branches & tags via REST in parallel if RepoState didn't have them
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
                        branches.set(state_branches.clone());
                    }
                    if let Ok(t) = rest_tags
                        && !t.is_empty()
                    {
                        tags.set(t);
                    } else if !state_tags.is_empty() {
                        tags.set(state_tags.clone());
                    }
                }

                // Fallback: full GitService clone (GRASP, self-hosted, non-REST hosts)
                if !loaded_via_rest {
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
                    match git_service().list_files(&repo, &path, Some(&resolved_ref)).await {
                        Ok(entries) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            files.set(entries);
                        }
                        Err(e) => {
                            if stale_gen.current() != current_gen {
                                return;
                            }
                            error.set(Some(format!("Failed to load files: {e}")));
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
                }

                loading.set(false);
            });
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
    let has_signer = *HAS_SIGNER.read();

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: repo_name,
            subtitle: if path.is_empty() { Some(decoded_ref.clone()) } else { Some(format!("{decoded_ref} · {path}")) },
            title_icon: Some(rsx! { icons::FolderIcon { class: "w-5 h-5".to_string() } }),
            active_tab: Some("code".to_string()),
            is_owner,
            trailing: Some(rsx! {
                div { class: "flex items-center gap-1.5",
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition inline-flex items-center gap-1.5 cursor-pointer",
                        title: "Fuzzy file finder (press t)",
                        onclick: move |_| show_fuzzy_finder.set(true),
                        icons::MagnifierAltIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline", "Find file" }
                        kbd { class: "hidden md:inline text-[10px] text-muted-foreground font-mono border border-border rounded px-1", "t" }
                    }
                    if has_signer {
                        Link {
                            to: crate::route_paths::code_repo_sub(&(naddr.clone()), "new-file"),
                            class: "px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition inline-flex items-center gap-1",
                            title: "Create a new file patch",
                            icons::FilePlusIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "New File" }
                        }
                        Link {
                            to: crate::route_paths::code_repo_sub(&(naddr.clone()), "upload"),
                            class: "px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition inline-flex items-center gap-1",
                            title: "Upload files via Blossom",
                            icons::UploadIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Upload" }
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
                        path: path.clone(),
                    }
                    FilePathBreadcrumb {
                        naddr: naddr.clone(),
                        git_ref: encoded_ref.clone(),
                        path: path.clone(),
                    }
                }
            }),
            if loading() {
                FileTreeSkeleton {}
            } else if let Some(err) = error() {
                div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                        icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                    }
                    h3 { class: "font-semibold text-base", "Unable to Load Files" }
                    p { class: "text-sm text-muted-foreground", "{err}" }
                    div { class: "flex items-center justify-center gap-3 pt-1",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "px-4 py-2 text-sm font-medium border border-border hover:bg-accent rounded-lg transition",
                            "Back to Repository"
                        }
                    }
                }
            } else {
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
                    CodeFileTree {
                        entries: files(),
                        naddr: naddr.clone(),
                        git_ref: encoded_ref.clone(),
                        current_path: path.clone(),
                    }
                }
            }
            if *show_fuzzy_finder.read() {
                FuzzyFinder {
                    files: all_file_paths(),
                    naddr: naddr.clone(),
                    git_ref: encoded_ref.clone(),
                    on_close: move |_| show_fuzzy_finder.set(false),
                }
            }
        }
    }
}
