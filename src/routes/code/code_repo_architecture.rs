//! Code Repository Architecture Visualization
//!
//! Pure-Rust offline SVG architecture diagram (zero external CDN scripts) with
//! Light/Dark theme support, clickable file navigation, and optional Quick AI explanation.
use nostrblue_protocol::CompactSortExt;
use crate::components::code::{encode_git_ref_param, CodeRepoShell};
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_repository, file_fetcher, git_service};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::Repository;
use dioxus::prelude::*;
use std::collections::{BTreeMap, HashSet};

/// Classify a file path into an architecture category.
fn classify_path(path: &str) -> &'static str {
    let lower = path.to_lowercase();
    if lower.contains("/routes/")
        || lower.contains("/pages/")
        || lower.contains("/app/")
        || lower.starts_with("routes/")
        || lower.starts_with("pages/")
        || lower.starts_with("app/")
    {
        return "Routes";
    }
    if lower.contains("/components/") || lower.starts_with("components/") {
        return "Components";
    }
    if lower.contains("/services/")
        || lower.contains("/api/")
        || lower.starts_with("services/")
        || lower.starts_with("api/")
    {
        return "Services";
    }
    if lower.contains("/utils/")
        || lower.contains("/helpers/")
        || lower.starts_with("utils/")
        || lower.starts_with("helpers/")
    {
        return "Utils";
    }
    if lower.contains("/tests/")
        || lower.contains("/spec/")
        || lower.contains("/__tests__/")
        || lower.starts_with("tests/")
        || lower.starts_with("spec/")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
    {
        return "Tests";
    }
    if lower.contains("/docs/") || lower.starts_with("docs/") {
        return "Documentation";
    }
    if !lower.contains('/') && lower.ends_with(".md") {
        return "Documentation";
    }
    if lower == "cargo.toml"
        || lower == "package.json"
        || lower == "tsconfig.json"
        || lower == "dioxus.toml"
        || lower == "tailwind.config.js"
        || lower == "tailwind.config.ts"
        || lower.ends_with(".config.js")
        || lower.ends_with(".config.ts")
        || lower.ends_with(".config.mjs")
        || (lower.ends_with(".toml") && !lower.contains('/'))
        || lower == ".gitignore"
        || lower == ".env"
        || lower == ".env.example"
    {
        return "Config";
    }
    if lower.contains("/public/")
        || lower.contains("/static/")
        || lower.contains("/assets/")
        || lower.starts_with("public/")
        || lower.starts_with("static/")
        || lower.starts_with("assets/")
    {
        return "Assets";
    }
    if lower.contains("/hooks/") || lower.starts_with("hooks/") {
        return "Hooks";
    }
    if lower.contains("/stores/")
        || lower.contains("/store/")
        || lower.starts_with("stores/")
        || lower.starts_with("store/")
    {
        return "Stores";
    }
    "Source"
}

/// Category display info: (label, accent hex, tailwind text color class)
fn category_info(cat: &str) -> (&'static str, &'static str, &'static str) {
    match cat {
        "Routes" => ("Routes", "#3b82f6", "text-blue-600 dark:text-blue-400"),
        "Components" => ("Components", "#10b981", "text-emerald-600 dark:text-emerald-400"),
        "Services" => ("Services", "#ec4899", "text-pink-600 dark:text-pink-400"),
        "Utils" => ("Utils", "#8b5cf6", "text-violet-600 dark:text-violet-400"),
        "Hooks" => ("Hooks", "#f97316", "text-orange-600 dark:text-orange-400"),
        "Stores" => ("Stores", "#eab308", "text-amber-600 dark:text-amber-400"),
        "Tests" => ("Tests", "#22c55e", "text-green-600 dark:text-green-400"),
        "Documentation" => ("Docs", "#64748b", "text-slate-600 dark:text-slate-400"),
        "Config" => ("Config", "#94a3b8", "text-slate-600 dark:text-slate-300"),
        "Assets" => ("Assets", "#06b6d4", "text-cyan-600 dark:text-cyan-400"),
        _ => ("Source", "#6366f1", "text-indigo-600 dark:text-indigo-400"),
    }
}

#[component]
pub fn CodeRepoArchitecture(naddr: String) -> Element {
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut file_paths = use_signal(Vec::<String>::new);
    let mut repo_signal = use_signal(|| None::<Repository>);
    let mut reload_tick = use_signal(|| 0u32);
    let stale_gen = use_stale_guard();
    let mut open_categories = use_signal(HashSet::<String>::new);
    let tick = *reload_tick.read();

    use_effect(use_reactive((&naddr, &tick), move |(naddr, _)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let current_gen = stale_gen.bump();
        loading.set(true);
        error.set(None);
        repo_signal.set(None);
        file_paths.set(Vec::new());
        spawn(async move {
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

            let paths = if let Ok(p) = file_fetcher::fetch_all_file_paths(&repo, None).await {
                p
            } else {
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
                match git_service::git_service().list_all_files(&repo, None).await {
                    Ok(p) => p,
                    Err(e) => {
                        if stale_gen.current() != current_gen {
                            return;
                        }
                        error.set(Some(format!("Failed to list files: {e}")));
                        loading.set(false);
                        return;
                    }
                }
            };
            if stale_gen.current() != current_gen {
                return;
            }
            file_paths.set(paths);
            loading.set(false);
        });
    }));

    let grouped = use_memo(move || {
        let paths = file_paths.read();
        let mut cat_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in paths.iter() {
            let cat = classify_path(p);
            cat_groups.entry(cat.to_string()).or_default().push(p.clone());
        }
        let mut sorted_cats: Vec<(String, usize)> = cat_groups
            .iter()
            .map(|(k, v)| (k.clone(), v.len()))
            .collect();
        sorted_cats.sort_compact_by_key(|b| std::cmp::Reverse(b.1));
        (paths.len(), sorted_cats, cat_groups)
    });

    let (total, sorted_cats, cat_groups) = grouped.read().clone();
    let repo_opt = repo_signal.read().clone();
    let repo_name = repo_opt
        .as_ref()
        .map(|r| r.display_name().to_string())
        .unwrap_or_else(|| "Repository".to_string());
    let is_owner = auth_store::get_pubkey()
        .zip(repo_opt.as_ref())
        .is_some_and(|(pk, r)| pk.eq_ignore_ascii_case(&r.pubkey));
    let default_ref_param = encode_git_ref_param("HEAD");

    let ai_trailing = {
        #[cfg(feature = "ai_chat")]
        {
            if !sorted_cats.is_empty() {
                let summary_lines: String = sorted_cats
                    .iter()
                    .map(|(c, n)| format!("- {c}: {n} files"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let sample_files: String = file_paths
                    .read()
                    .iter()
                    .take(80)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                let ai_repo = repo_name.clone();
                let ai_naddr = naddr.clone();
                let cat_count = sorted_cats.len();
                Some(rsx! {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |_| {
                            crate::stores::ui::ai_chat_seed_store::open_quick_ai(
                                crate::stores::ui::ai_chat_seed_store::AiContextPayload {
                                    kind: crate::stores::ui::ai_chat_seed_store::AiContextKind::CodeRepo,
                                    title: format!("{ai_repo} Architecture"),
                                    subtitle: Some(format!("{total} files across {cat_count} modules")),
                                    excerpt: summary_lines.clone(),
                                    system_context: format!(
                                        "Repository: {ai_repo}\nTotal files: {total}\n\nModule Breakdown:\n{summary_lines}\n\nSample Paths:\n{sample_files}"
                                    ),
                                    source_route: Some(Route::CodeRepoArchitecture { naddr: ai_naddr.clone() }),
                                    suggested_prompts: vec![
                                        crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                            "Explain architecture",
                                            "Explain how this codebase is structured and how its layers interact.",
                                        ),
                                        crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                            "Where to start reading",
                                            "Which files should a new contributor read first?",
                                        ),
                                    ],
                                    auto_prompt: None,
                                },
                            );
                        },
                        icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline", "Explain with AI" }
                    }
                })
            } else {
                None
            }
        }
        #[cfg(not(feature = "ai_chat"))]
        {
            None
        }
    };

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Architecture".to_string(),
            subtitle: Some(repo_name.clone()),
            title_icon: Some(rsx! { icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("architecture".to_string()),
            is_owner,
            trailing: ai_trailing,
            div { class: "space-y-6",
                if loading() {
                    div { class: "space-y-4 animate-pulse",
                        div { class: "h-8 bg-muted rounded w-64" }
                        div { class: "h-64 bg-muted rounded-2xl" }
                        div { class: "grid grid-cols-2 md:grid-cols-4 gap-4",
                            for i in 0..8 {
                                div { key: "{i}", class: "h-20 bg-muted rounded-xl" }
                            }
                        }
                    }
                } else if let Some(err) = error() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        icons::InfoCircleIcon { class: "w-10 h-10 mx-auto text-destructive".to_string() }
                        p { class: "text-sm text-muted-foreground", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else if sorted_cats.is_empty() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 py-12 text-center text-sm text-muted-foreground",
                        "No files found in repository."
                    }
                } else {
                    div {
                        h2 { class: "text-lg font-semibold text-foreground", "Project Architecture" }
                        p { class: "text-muted-foreground text-xs sm:text-sm mt-0.5",
                            "{total} files across {sorted_cats.len()} categories"
                        }
                    }

                    // Offline, theme-aware pure SVG module graph (zero external CDN)
                    OfflineArchitectureSvg {
                        repo_name: repo_name.clone(),
                        total,
                        categories: sorted_cats.clone(),
                    }

                    // Category breakdown cards
                    div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-3",
                        for (cat, count) in sorted_cats.iter() {
                            {
                                let (label, hex_color, tw_color) = category_info(cat);
                                let pct = if total > 0 {
                                    (*count as f64 / total as f64 * 100.0).round() as u32
                                } else {
                                    0
                                };
                                rsx! {
                                    div {
                                        key: "{cat}",
                                        class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                                        div { class: "flex items-center justify-between mb-2",
                                            span { class: "text-sm font-medium {tw_color}", "{label}" }
                                            span { class: "text-xs text-muted-foreground tabular-nums", "{pct}%" }
                                        }
                                        div { class: "text-2xl font-bold text-foreground tabular-nums", "{count}" }
                                        div { class: "text-xs text-muted-foreground", "files" }
                                        div { class: "mt-2 h-1.5 bg-muted rounded-full overflow-hidden",
                                            div {
                                                class: "h-full rounded-full transition-all",
                                                style: "width: {pct}%; background-color: {hex_color};",
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Clickable file breakdown per category
                    div { class: "space-y-2.5",
                        h3 { class: "text-base font-semibold text-foreground", "File Breakdown" }
                        for (cat, _count) in sorted_cats.iter() {
                            {
                                let (label, _, tw_color) = category_info(cat);
                                let cat_files = cat_groups.get(cat).cloned().unwrap_or_default();
                                let is_open = open_categories.read().contains(cat);
                                let cat_key = cat.clone();
                                rsx! {
                                    details {
                                        key: "{cat_key}-details",
                                        class: "rounded-2xl bg-card border border-border/60 overflow-hidden",
                                        open: is_open,
                                        ontoggle: {
                                            let cat_key = cat_key.clone();
                                            move |_| {
                                                let mut set = open_categories.write();
                                                if set.contains(&cat_key) {
                                                    set.remove(&cat_key);
                                                } else {
                                                    set.insert(cat_key.clone());
                                                }
                                            }
                                        },
                                        summary { class: "px-4 py-3 cursor-pointer select-none hover:bg-accent/50 transition text-sm",
                                            span { class: "font-semibold {tw_color}", "{label}" }
                                            span { class: "ml-2 text-muted-foreground text-xs tabular-nums", "({cat_files.len()} files)" }
                                        }
                                        if is_open {
                                            div { class: "px-3 pb-3 max-h-64 overflow-y-auto scrollbar-styled divide-y divide-border/40",
                                                for file in cat_files.iter() {
                                                    {
                                                        let path_segs: Vec<String> = file
                                                            .split('/')
                                                            .filter(|s| !s.is_empty())
                                                            .map(str::to_string)
                                                            .collect();
                                                        rsx! {
                                                            Link {
                                                                key: "{file}",
                                                                to: Route::CodeRepoBlob {
                                                                    naddr: naddr.clone(),
                                                                    git_ref: default_ref_param.clone(),
                                                                    path: path_segs,
                                                                },
                                                                class: "flex items-center gap-2 py-1.5 px-2 rounded-lg text-xs text-muted-foreground hover:text-primary hover:bg-accent/50 font-mono truncate transition",
                                                                icons::FileIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                span { class: "truncate", "{file}" }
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
                    }
                }
            }
        }
    }
}

/// Theme-aware pure-SVG layered architecture diagram (works completely offline in Light & Dark modes).
#[component]
fn OfflineArchitectureSvg(
    repo_name: String,
    total: usize,
    categories: Vec<(String, usize)>,
) -> Element {
    let count = categories.len().max(1);
    let node_w = 136usize;
    let gap = 16usize;
    let pad = 24usize;
    let total_w = (count * node_w + count.saturating_sub(1) * gap + pad * 2).max(520);
    let root_x = total_w / 2;
    let root_y = 44usize;
    let row_y = 152usize;
    let svg_h = 224usize;
    let start_x = (total_w - (count * node_w + count.saturating_sub(1) * gap)) / 2;

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 overflow-x-auto scrollbar-styled",
            svg {
                class: "mx-auto text-foreground block",
                width: "{total_w}",
                height: "{svg_h}",
                view_box: "0 0 {total_w} {svg_h}",
                role: "img",
                "aria-label": "Repository architecture graph for {repo_name}",

                // Connecting cubic Bezier edges from root to each module
                for (idx, (cat, _)) in categories.iter().enumerate() {
                    {
                        let cx = start_x + idx * (node_w + gap) + node_w / 2;
                        let (_, color, _) = category_info(cat);
                        let mid_y = (root_y + 28 + row_y) / 2;
                        let d = format!(
                            "M {root_x} {} C {root_x} {mid_y}, {cx} {mid_y}, {cx} {row_y}",
                            root_y + 26
                        );
                        rsx! {
                            path {
                                key: "edge-{cat}",
                                d: "{d}",
                                fill: "none",
                                stroke: "{color}",
                                stroke_opacity: "0.55",
                                stroke_width: "2",
                            }
                        }
                    }
                }

                // Root node
                g {
                    rect {
                        x: "{root_x.saturating_sub(100)}",
                        y: "{root_y.saturating_sub(24)}",
                        width: "200",
                        height: "50",
                        rx: "14",
                        fill: "currentColor",
                        fill_opacity: "0.06",
                        stroke: "currentColor",
                        stroke_opacity: "0.25",
                        stroke_width: "1.5",
                    }
                    text {
                        x: "{root_x}",
                        y: "{root_y - 3}",
                        text_anchor: "middle",
                        fill: "currentColor",
                        font_size: "13",
                        font_weight: "700",
                        "{repo_name.chars().take(24).collect::<String>()}"
                    }
                    text {
                        x: "{root_x}",
                        y: "{root_y + 15}",
                        text_anchor: "middle",
                        fill: "currentColor",
                        fill_opacity: "0.65",
                        font_size: "11",
                        "{total} files"
                    }
                }

                // Category nodes
                for (idx, (cat, file_count)) in categories.iter().enumerate() {
                    {
                        let x = start_x + idx * (node_w + gap);
                        let cx = x + node_w / 2;
                        let (label, color, _) = category_info(cat);
                        let pct = if total > 0 {
                            (*file_count as f64 / total as f64 * 100.0).round() as u32
                        } else {
                            0
                        };
                        rsx! {
                            g { key: "node-{cat}",
                                rect {
                                    x: "{x}",
                                    y: "{row_y}",
                                    width: "{node_w}",
                                    height: "54",
                                    rx: "12",
                                    fill: "{color}",
                                    fill_opacity: "0.12",
                                    stroke: "{color}",
                                    stroke_opacity: "0.65",
                                    stroke_width: "1.5",
                                }
                                text {
                                    x: "{cx}",
                                    y: "{row_y + 23}",
                                    text_anchor: "middle",
                                    fill: "currentColor",
                                    font_size: "12",
                                    font_weight: "600",
                                    "{label}"
                                }
                                text {
                                    x: "{cx}",
                                    y: "{row_y + 41}",
                                    text_anchor: "middle",
                                    fill: "currentColor",
                                    fill_opacity: "0.7",
                                    font_size: "11",
                                    "{file_count} ({pct}%)"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
