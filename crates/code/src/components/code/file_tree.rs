//! Code File Tree & Branch/Tag Selector Components
//!
//! Displays a repository file tree, breadcrumb navigation, and searchable
//! branch/tag switcher with safe percent-encoding for slashed refs (`feature/foo`).
use crate::components::icons;
use crate::services::git_types::FileEntry;
use dioxus::prelude::*;

/// Encode a git ref name for safe single-segment URL routing (percent-encodes `/`, `#`, `?`, spaces, etc.).
///
/// Decodes once first so passing an already-encoded ref segment is idempotent and never
/// produces double-encoded `%252F` sequences.
pub fn encode_git_ref_param(git_ref: &str) -> String {
    let decoded = decode_git_ref_param(git_ref);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        "HEAD".to_string()
    } else {
        urlencoding::encode(trimmed).into_owned()
    }
}

/// Decode a URL-encoded git ref parameter back into its original logical git ref name.
pub fn decode_git_ref_param(encoded: &str) -> String {
    let decoded = urlencoding::decode(encoded)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| encoded.to_string());
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        "HEAD".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Split a slash-separated path string into safe route segments.
pub fn split_path(path: &str) -> Vec<String> {
    if path.is_empty() {
        Vec::new()
    } else {
        path.split('/')
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .map(|s| s.to_string())
            .collect()
    }
}

fn get_indent_class(depth: usize) -> &'static str {
    match depth {
        0 => "pl-0",
        1 => "pl-4",
        2 => "pl-8",
        3 => "pl-12",
        4 => "pl-16",
        _ => "pl-20",
    }
}

/// File/folder icon based on entry type and extension.
#[component]
fn FileIcon(is_directory: bool, name: String) -> Element {
    if is_directory {
        rsx! {
            icons::FolderIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
        }
    } else {
        let extension = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let icon_class = match extension.as_str() {
            "rs" => "text-orange-500 dark:text-orange-400",
            "js" | "jsx" | "mjs" => "text-amber-600 dark:text-yellow-400",
            "ts" | "tsx" => "text-blue-600 dark:text-blue-400",
            "py" => "text-emerald-600 dark:text-green-400",
            "go" => "text-cyan-600 dark:text-cyan-400",
            "rb" => "text-red-500 dark:text-red-400",
            "java" | "kt" => "text-orange-600 dark:text-orange-500",
            "c" | "cpp" | "h" | "hpp" => "text-blue-600 dark:text-blue-500",
            "json" | "yaml" | "yml" | "toml" => "text-purple-600 dark:text-purple-400",
            "md" | "mdx" => "text-muted-foreground",
            "html" | "htm" => "text-orange-500 dark:text-orange-400",
            "css" | "scss" | "sass" => "text-pink-600 dark:text-pink-400",
            "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp" => {
                "text-emerald-600 dark:text-green-400"
            }
            "sh" | "bash" | "zsh" => "text-emerald-600 dark:text-green-500",
            _ => "text-muted-foreground",
        };
        rsx! {
            icons::FileSheetIcon { class: format!("w-4 h-4 shrink-0 {icon_class}") }
        }
    }
}

/// Single file/directory entry row.
#[component]
pub fn FileTreeEntry(
    entry: FileEntry,
    naddr: String,
    git_ref: String,
    #[props(default = 0)] depth: usize,
) -> Element {
    let indent_class = get_indent_class(depth);
    let is_dir = entry.is_directory();
    let logical_ref = decode_git_ref_param(&git_ref);
    let route = if is_dir {
        crate::route_paths::code_repo_path(&(naddr.clone()), "tree", &logical_ref, &(split_path(&entry.path)))
    } else {
        crate::route_paths::code_repo_path(&(naddr.clone()), "blob", &logical_ref, &(split_path(&entry.path)))
    };
    rsx! {
        Link {
            to: route,
            class: "flex items-center gap-2.5 px-3 py-2 hover:bg-accent/50 transition {indent_class}",
            FileIcon { is_directory: is_dir, name: entry.name.clone() }
            span { class: "text-sm truncate font-mono", "{entry.name}" }
            if is_dir {
                icons::ChevronRightAlt2Icon { class: "w-3.5 h-3.5 text-muted-foreground ml-auto shrink-0".to_string() }
            }
        }
    }
}

/// File tree loading skeleton.
#[component]
pub fn FileTreeSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-1 p-2",
            for i in 0..8 {
                div { key: "{i}", class: "flex items-center gap-2.5 px-3 py-2",
                    div { class: "w-4 h-4 bg-muted rounded" }
                    div {
                        class: "h-4 bg-muted rounded",
                        style: "width: {55 + (i * 13) % 35}%",
                    }
                }
            }
        }
    }
}

/// File tree container component.
#[component]
pub fn CodeFileTree(
    entries: Vec<FileEntry>,
    naddr: String,
    git_ref: String,
    #[props(default = "".to_string())] current_path: String,
) -> Element {
    let logical_ref = decode_git_ref_param(&git_ref);
    if entries.is_empty() {
        return rsx! {
            div { class: "text-sm text-muted-foreground text-center py-6", "No files found" }
        };
    }
    rsx! {
        div { class: "divide-y divide-border/50",
            if !current_path.is_empty() {
                {
                    let parent_path = current_path
                        .rsplit_once('/')
                        .map(|(p, _)| p.to_string())
                        .unwrap_or_default();
                    rsx! {
                        Link {
                            to: crate::route_paths::code_repo_path(&(naddr.clone()), "tree", &logical_ref, &(split_path(&parent_path))),
                            class: "flex items-center gap-2.5 px-3 py-2 hover:bg-accent/50 transition text-muted-foreground",
                            icons::ArrowUpIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "text-sm font-mono", ".." }
                        }
                    }
                }
            }
            for entry in entries {
                FileTreeEntry {
                    key: "{entry.path}",
                    entry,
                    naddr: naddr.clone(),
                    git_ref: logical_ref.clone(),
                }
            }
        }
    }
}

/// Breadcrumb navigation for file path.
#[component]
pub fn FilePathBreadcrumb(naddr: String, git_ref: String, path: String) -> Element {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let logical_ref = decode_git_ref_param(&git_ref);
    rsx! {
        nav {
            aria_label: "File path",
            class: "flex items-center gap-1 text-sm overflow-x-auto scrollbar-hide font-mono",
            Link {
                to: crate::route_paths::code_repo_path(&(naddr.clone()), "tree", &logical_ref, &[]),
                class: "text-primary hover:underline shrink-0",
                "root"
            }
            for (i , part) in parts.iter().enumerate() {
                {
                    let accumulated_path = parts[..=i].join("/");
                    let is_last = i == parts.len() - 1;
                    rsx! {
                        span { key: "sep-{i}", class: "text-muted-foreground shrink-0", "/" }
                        if is_last {
                            span { key: "part-{i}", class: "text-foreground font-semibold truncate", "{part}" }
                        } else {
                            Link {
                                key: "part-{i}",
                                to: crate::route_paths::code_repo_path(&(naddr.clone()), "tree", &logical_ref, &(split_path(&accumulated_path))),
                                class: "text-primary hover:underline truncate",
                                "{part}"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefTab {
    Branches,
    Tags,
}

/// Searchable branch & tag selector dropdown that preserves blob routes and
/// safely encodes slashed branch names (`feature/foo`).
#[component]
pub fn BranchSelector(
    branches: Vec<String>,
    current_ref: String,
    naddr: String,
    path: String,
    #[props(default = Vec::new())] tags: Vec<String>,
    #[props(default = false)] is_blob: bool,
) -> Element {
    let mut is_open = use_signal(|| false);
    let mut active_tab = use_signal(|| RefTab::Branches);
    let mut query = use_signal(String::new);

    let decoded_current = decode_git_ref_param(&current_ref);
    let q_lower = query.read().trim().to_ascii_lowercase();
    let visible_items: Vec<String> = match *active_tab.read() {
        RefTab::Branches => branches
            .iter()
            .filter(|b| q_lower.is_empty() || b.to_ascii_lowercase().contains(&q_lower))
            .cloned()
            .collect(),
        RefTab::Tags => tags
            .iter()
            .filter(|t| q_lower.is_empty() || t.to_ascii_lowercase().contains(&q_lower))
            .cloned()
            .collect(),
    };

    rsx! {
        div { class: "relative",
            button {
                r#type: "button",
                class: "flex items-center gap-2 px-3 py-1.5 bg-muted/80 border border-border/60 rounded-xl hover:bg-accent transition text-sm font-mono cursor-pointer",
                aria_expanded: "{is_open()}",
                onclick: move |_| {
                    let next = !*is_open.peek();
                    is_open.set(next);
                    if !next {
                        query.set(String::new());
                    }
                },
                icons::GitBranchIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                span { class: "max-w-[140px] truncate", "{decoded_current}" }
                icons::ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
            }
            if is_open() {
                crate::components::ActionMenuPanel {
                    label: "Switch branch or tag".to_string(),
                    is_open,
                    class: Some("absolute top-full left-0 mt-1.5 w-64 bg-card border border-border rounded-2xl shadow-xl z-50 overflow-hidden".to_string()),
                    div { class: "p-2 border-b border-border/70 space-y-2",
                        input {
                            r#type: "text",
                            class: "w-full px-2.5 py-1.5 bg-muted/60 border border-border/60 rounded-lg text-xs focus:outline-hidden focus:ring-1 focus:ring-primary",
                            placeholder: "Filter branches or tags...",
                            value: "{query}",
                            oninput: move |e| query.set(e.value()),
                        }
                        if !tags.is_empty() {
                            div { class: "grid grid-cols-2 p-0.5 rounded-lg bg-muted/70 text-xs font-medium",
                                button {
                                    r#type: "button",
                                    class: if *active_tab.read() == RefTab::Branches {
                                        "py-1 rounded-md bg-background text-foreground shadow-2xs"
                                    } else {
                                        "py-1 text-muted-foreground hover:text-foreground"
                                    },
                                    onclick: move |_| active_tab.set(RefTab::Branches),
                                    "Branches ({branches.len()})"
                                }
                                button {
                                    r#type: "button",
                                    class: if *active_tab.read() == RefTab::Tags {
                                        "py-1 rounded-md bg-background text-foreground shadow-2xs"
                                    } else {
                                        "py-1 text-muted-foreground hover:text-foreground"
                                    },
                                    onclick: move |_| active_tab.set(RefTab::Tags),
                                    "Tags ({tags.len()})"
                                }
                            }
                        }
                    }
                    div { class: "max-h-60 overflow-y-auto scrollbar-styled py-1",
                        if visible_items.is_empty() {
                            div { class: "px-3 py-4 text-xs text-muted-foreground text-center",
                                "No matching refs"
                            }
                        } else {
                            for item in visible_items.iter() {
                                {
                                    let target_route = if is_blob && !path.is_empty() {
                                        crate::route_paths::code_repo_path(&(naddr.clone()), "blob", item, &(split_path(&path)))
                                    } else {
                                        crate::route_paths::code_repo_path(&(naddr.clone()), "tree", item, &(split_path(&path)))
                                    };
                                    let is_selected = *item == decoded_current;
                                    rsx! {
                                        Link {
                                            key: "{item}",
                                            to: target_route,
                                            onclick: move |_| {
                                                is_open.set(false);
                                                query.set(String::new());
                                            },
                                            class: if is_selected {
                                                "flex items-center gap-2 px-3 py-1.5 bg-primary/12 text-primary font-medium"
                                            } else {
                                                "flex items-center gap-2 px-3 py-1.5 hover:bg-accent/60 transition"
                                            },
                                            if is_selected {
                                                icons::CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                            } else {
                                                div { class: "w-3.5 shrink-0" }
                                            }
                                            span { class: "text-xs font-mono truncate", "{item}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "border-t border-border/70 p-1.5",
                        Link {
                            to: crate::route_paths::code_repo_sub(&(naddr.clone()), "compare"),
                            onclick: move |_| is_open.set(false),
                            class: "flex items-center justify-center gap-1.5 w-full py-1.5 rounded-lg text-xs text-primary hover:bg-primary/10 transition font-medium",
                            icons::GitBranchIcon { class: "w-3.5 h-3.5".to_string() }
                            "Compare branches"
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

    #[test]
    fn slashed_branch_round_trips_without_double_encoding() {
        let branch = "feature/sub/branch";
        let encoded = encode_git_ref_param(branch);
        assert_eq!(encoded, "feature%2Fsub%2Fbranch");
        assert_eq!(decode_git_ref_param(&encoded), branch);
        // Re-encoding an already-encoded segment must remain single-encoded.
        assert_eq!(encode_git_ref_param(&encoded), encoded);

        let tree_path = crate::route_paths::code_repo_path(
            "naddr1repo",
            "tree",
            &decode_git_ref_param(&encoded),
            &split_path("src/components/mod.rs"),
        );
        assert_eq!(
            tree_path.as_str(),
            "/code/repo/naddr1repo/tree/feature%2Fsub%2Fbranch/src/components/mod.rs"
        );
        assert!(!tree_path.as_str().contains("%252F"));
    }
}
