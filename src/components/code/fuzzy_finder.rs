//! Fuzzy Finder Component
//!
//! Modal file finder with ranked fuzzy subsequence scoring (basename, word-boundary,
//! consecutive-match, and prefix bonuses), keyboard scroll-into-view, and Unicode-safe
//! match highlighting.
use nostrblue_protocol::CompactSortExt;
use super::file_tree::split_path;
use crate::components::modal::{DialogTitle, ModalAnchor, ModalSize};
use crate::components::Modal;
use crate::routes::Route;
use dioxus::prelude::*;

/// Compute a fuzzy subsequence match score (`None` if not a subsequence).
/// Higher scores rank better (basename match > prefix > word boundary > consecutive).
pub fn fuzzy_score(query: &str, path: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q_chars: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    let p_chars: Vec<char> = path.chars().flat_map(|c| c.to_lowercase()).collect();
    let basename_start = path
        .rfind('/')
        .map(|byte_idx| path[..=byte_idx].chars().count())
        .unwrap_or(0);

    let mut qi = 0usize;
    let mut score = 0i32;
    let mut prev_match_idx: Option<usize> = None;

    for (pi, &pc) in p_chars.iter().enumerate() {
        if qi < q_chars.len() && pc == q_chars[qi] {
            score += 10;
            if pi == 0 || pi == basename_start {
                score += 25;
            } else if matches!(p_chars.get(pi.saturating_sub(1)), Some('/' | '_' | '-' | '.')) {
                score += 15;
            }
            if pi >= basename_start {
                score += 12;
            }
            if prev_match_idx == Some(pi.saturating_sub(1)) {
                score += 14;
            }
            prev_match_idx = Some(pi);
            qi += 1;
        }
    }

    if qi == q_chars.len() {
        // Mild penalty for longer paths so shorter/closer matches win ties
        score -= (p_chars.len().min(200) as i32) / 4;
        Some(score)
    } else {
        None
    }
}

/// Modal fuzzy file finder for repository file navigation
#[component]
pub fn FuzzyFinder(
    files: Vec<String>,
    naddr: String,
    git_ref: String,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let mut selected_index = use_signal(|| 0usize);
    let nav = use_navigator();

    let naddr_nav = naddr.clone();
    let git_ref_nav = git_ref.clone();

    let filtered = use_memo(use_reactive((&files, &*query.read()), move |(files, q)| {
        let q_trim = q.trim();
        if q_trim.is_empty() {
            return files.iter().take(25).cloned().collect::<Vec<_>>();
        }
        let mut scored: Vec<(i32, &String)> = files
            .iter()
            .filter_map(|f| fuzzy_score(q_trim, f).map(|s| (s, f)))
            .collect();
        scored.sort_compact_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored.into_iter().take(25).map(|(_, f)| f.clone()).collect()
    }));

    // Scroll active item into view when keyboard selection changes
    use_effect(move || {
        let idx = *selected_index.read();
        #[cfg(feature = "web")]
        {
            if let Some(doc) = web_sys::window().and_then(|w| w.document())
                && let Some(el) = doc.get_element_by_id(&format!("fuzzy-item-{idx}"))
            {
                el.scroll_into_view();
            }
        }
        #[cfg(not(feature = "web"))]
        let _ = idx;
    });

    rsx! {
        Modal {
            open: open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Lg,
            class: "overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                on_close.call(());
            })),
            div { class: "flex flex-col",
                onkeydown: move |evt: Event<KeyboardData>| {
                    match evt.key() {
                        Key::ArrowDown => {
                            evt.prevent_default();
                            let max = filtered.read().len().saturating_sub(1);
                            let cur = *selected_index.read();
                            if cur < max {
                                selected_index.set(cur + 1);
                            }
                        }
                        Key::ArrowUp => {
                            evt.prevent_default();
                            let cur = *selected_index.read();
                            if cur > 0 {
                                selected_index.set(cur - 1);
                            }
                        }
                        Key::Enter => {
                            let items = filtered.read();
                            let idx = *selected_index.read();
                            if let Some(file_path) = items.get(idx) {
                                nav.push(Route::CodeRepoBlob {
                                    naddr: naddr_nav.clone(),
                                    git_ref: git_ref_nav.clone(),
                                    path: split_path(file_path),
                                });
                                on_close.call(());
                            }
                        }
                        _ => {}
                    }
                },
                DialogTitle { class: "sr-only", "Jump to file" }
                input {
                    class: "w-full px-4 py-3 bg-background text-foreground border-b border-border outline-none text-sm",
                    placeholder: "Search files (fuzzy match)...",
                    autofocus: true,
                    value: "{query}",
                    oninput: move |evt| {
                        query.set(evt.value().clone());
                        selected_index.set(0);
                    },
                }
                div { class: "max-h-80 overflow-y-auto scrollbar-styled",
                    for (idx , file_path) in filtered.read().iter().enumerate() {
                        {
                            let is_selected = idx == *selected_index.read();
                            let q = query.read().trim().to_string();
                            let nav_naddr = naddr.clone();
                            let nav_ref = git_ref.clone();
                            let nav_path = file_path.clone();
                            rsx! {
                                div {
                                    id: "fuzzy-item-{idx}",
                                    key: "{file_path}",
                                    class: if is_selected {
                                        "px-4 py-2 text-sm font-mono bg-accent text-accent-foreground cursor-pointer"
                                    } else {
                                        "px-4 py-2 text-sm font-mono cursor-pointer hover:bg-accent/60 transition"
                                    },
                                    onclick: move |_| {
                                        nav.push(Route::CodeRepoBlob {
                                            naddr: nav_naddr.clone(),
                                            git_ref: nav_ref.clone(),
                                            path: split_path(&nav_path),
                                        });
                                        on_close.call(());
                                    },
                                    onmouseenter: move |_| {
                                        selected_index.set(idx);
                                    },
                                    {highlight_matches(file_path, &q)}
                                }
                            }
                        }
                    }
                    if filtered.read().is_empty() {
                        div { class: "px-4 py-8 text-sm text-muted-foreground text-center",
                            "No files found"
                        }
                    }
                }
            }
        }
    }
}

/// Unicode-safe subsequence match highlighting.
fn highlight_matches(text: &str, query: &str) -> Element {
    if query.is_empty() {
        return rsx! { span { "{text}" } };
    }
    let q_lower: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut qi = 0usize;
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut current = String::new();

    for original in text.chars() {
        let mut matched = false;
        if qi < q_lower.len() {
            let orig_lower: Vec<char> = original.to_lowercase().collect();
            if orig_lower.len() == 1 && orig_lower[0] == q_lower[qi] {
                matched = true;
                qi += 1;
            }
        }
        if matched {
            if !current.is_empty() {
                parts.push((std::mem::take(&mut current), false));
            }
            parts.push((original.to_string(), true));
        } else {
            current.push(original);
        }
    }
    if !current.is_empty() {
        parts.push((current, false));
    }

    rsx! {
        span {
            for (idx , (segment , is_match)) in parts.iter().enumerate() {
                if *is_match {
                    span {
                        key: "{idx}",
                        class: "text-primary font-bold",
                        "{segment}"
                    }
                } else {
                    span { key: "{idx}", "{segment}" }
                }
            }
        }
    }
}
