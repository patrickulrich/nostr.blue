//! Publication Table of Contents Component (NKBIP-01 Kind 30040/30041)
//!
//! - Zero render-body `spawn`: strictly driven by `use_effect` + `use_stale_guard()`
//! - Uses batched parallel `publication_store::fetch_sections_batch` + `SECTIONS_CACHE`
//! - True deduplicated `PublicationProgress` (never >100%)
//! - Design-system compliant `.scrollbar-minimal` (desktop sidebar) & `.scrollbar-hide` (mobile pills).
use crate::components::icons::{ArrowLeftIcon, ChevronDownIcon};
use crate::hooks::use_stale_guard;
use crate::stores::publication_store::{
    self, PublicationSection, PublicationTree, SectionReference,
};
use dioxus::prelude::*;

/// Dynamic Table of Contents that navigates arbitrary-depth `30040` sub-indexes.
#[component]
pub fn PublicationTocDynamic(
    tree: PublicationTree,
    selected: Option<String>,
    current_parent: Option<PublicationSection>,
    on_select: EventHandler<String>,
    on_back: EventHandler<()>,
    #[props(default)] on_sections_resolved: Option<EventHandler<Vec<PublicationSection>>>,
) -> Element {
    let parent_key = current_parent
        .as_ref()
        .map(|p| p.a_tag.clone())
        .unwrap_or_else(|| tree.root.a_tag.clone());
    let ancestors = tree.ancestor_set_for(&parent_key);
    let raw_refs = if let Some(ref parent) = current_parent {
        &parent.child_addresses
    } else {
        &tree.root.section_addresses
    };
    let mut seen_refs = std::collections::HashSet::new();
    let refs_to_show: Vec<SectionReference> = raw_refs
        .iter()
        .filter(|r| !ancestors.contains(&r.address) && seen_refs.insert(r.address.as_str()))
        .cloned()
        .collect();
    let current_title = current_parent
        .as_ref()
        .map(|p| p.title.clone())
        .unwrap_or_else(|| tree.root.title.clone());
    let item_count = refs_to_show.len();
    let has_parent = current_parent.is_some();

    rsx! {
        nav { class: "publication-toc flex flex-col h-full",
            if has_parent {
                div { class: "px-3 py-2 border-b border-border/70 shrink-0",
                    button {
                        r#type: "button",
                        class: "flex items-center gap-2 text-xs font-medium text-muted-foreground hover:text-foreground transition w-full cursor-pointer",
                        onclick: move |_| on_back.call(()),
                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "truncate", "Up one level" }
                    }
                }
            }
            div { class: "px-3.5 py-3 border-b border-border/70 shrink-0",
                h2 { class: "font-semibold text-sm text-foreground truncate", "{current_title}" }
                p { class: "text-[11px] text-muted-foreground mt-0.5",
                    if item_count == 1 { "1 section" } else { "{item_count} sections" }
                }
            }
            div { class: "flex-1 py-2 overflow-y-auto scrollbar-minimal",
                for section_refs in std::iter::once(refs_to_show) {
                    DynamicTocList {
                        key: "{parent_key}",
                        section_refs,
                        ancestors: ancestors.clone(),
                        tree: tree.clone(),
                        selected: selected.clone(),
                        on_select,
                        on_sections_resolved,
                    }
                }
            }
        }
    }
}

#[component]
fn DynamicTocList(
    section_refs: Vec<SectionReference>,
    ancestors: std::collections::HashSet<String>,
    tree: PublicationTree,
    selected: Option<String>,
    on_select: EventHandler<String>,
    #[props(default)] on_sections_resolved: Option<EventHandler<Vec<PublicationSection>>>,
) -> Element {
    let mut loaded_map = use_signal(std::collections::HashMap::<String, PublicationSection>::new);
    let mut loading = use_signal(|| false);
    let guard = use_stale_guard();

    let auto_update = tree.root.auto_update;
    let auto_update_key = match auto_update {
        publication_store::AutoUpdate::No => "no",
        publication_store::AutoUpdate::Yes => "yes",
        publication_store::AutoUpdate::Ask => "ask",
    };
    let refs_key: String = format!(
        "{auto_update_key}::{}",
        section_refs
            .iter()
            .map(|r| match r.event_id.as_deref() {
                Some(eid) => format!("{}@{eid}", r.address),
                None => r.address.clone(),
            })
            .collect::<Vec<_>>()
            .join("|")
    );
    let latest_tree_sections =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(tree.sections.clone())));
    *latest_tree_sections.borrow_mut() = tree.sections.clone();
    let latest_tree_sections_for_effect = latest_tree_sections.clone();
    let root_seen_on_for_effect = tree.root.seen_on.clone();
    let root_author_for_effect = tree.root.event.pubkey.to_hex();

    use_effect(use_reactive(
        (&refs_key, &section_refs, &auto_update),
        move |(_key, refs_for_effect, auto_update)| {
            let token = guard.bump();
            let tree_sections_snapshot = latest_tree_sections_for_effect.borrow().clone();
            let parent_seen_on = root_seen_on_for_effect.clone();
            let parent_author = root_author_for_effect.clone();
            // Seed synchronously from `tree.sections` + `SECTIONS_CACHE` honoring version pinning.
            let mut initial = std::collections::HashMap::new();
            let mut missing = Vec::new();
            for r in &refs_for_effect {
                let from_tree = tree_sections_snapshot
                    .get(&r.address)
                    .filter(|sec| {
                        if auto_update == publication_store::AutoUpdate::No
                            && let Some(ref pinned) = r.event_id
                        {
                            sec.event.id.to_hex().eq_ignore_ascii_case(pinned)
                        } else {
                            true
                        }
                    })
                    .cloned();
                if let Some(sec) = from_tree
                    .or_else(|| publication_store::get_cached_section_for_ref(r, auto_update))
                {
                    initial.insert(r.address.clone(), sec);
                } else {
                    missing.push(r.clone());
                }
            }
            loaded_map.set(initial);

            if missing.is_empty() {
                loading.set(false);
                return;
            }
            loading.set(true);
            spawn(async move {
                match publication_store::fetch_sections_batch_with_fallback(
                    &missing,
                    auto_update,
                    &parent_seen_on,
                    Some(&parent_author),
                )
                .await
                {
                    Ok(fetched) => {
                        if guard.is_stale(token) {
                            return;
                        }
                        if !fetched.is_empty() {
                            {
                                let mut map = loaded_map.write();
                                for sec in &fetched {
                                    map.insert(sec.a_tag.clone(), sec.clone());
                                    map.insert(sec.event.id.to_hex(), sec.clone());
                                }
                            }
                            if let Some(cb) = on_sections_resolved {
                                cb.call(fetched);
                            }
                        }
                        loading.set(false);
                    }
                    Err(e) => {
                        log::warn!("Failed to hydrate TOC sections: {e}");
                        if !guard.is_stale(token) {
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let map_read = loaded_map.read();
    let is_loading = *loading.read();

    rsx! {
        ul { class: "space-y-0.5 px-2",
            for (idx, sref) in section_refs.iter().enumerate() {
                {
                    let resolved = map_read
                        .get(&sref.address)
                        .or_else(|| tree.sections.get(&sref.address))
                        .cloned();
                    let target_addr = resolved
                        .as_ref()
                        .map(|s| s.a_tag.clone())
                        .unwrap_or_else(|| sref.address.clone());
                    let is_selected = selected.as_deref() == Some(target_addr.as_str())
                        || selected.as_deref() == Some(sref.address.as_str());
                    let label = resolved
                        .as_ref()
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| tree.title_for(&sref.address));
                    let (is_index, child_count) = match resolved.as_ref() {
                        Some(s) if s.is_index => {
                            let mut item_ancestors = ancestors.clone();
                            item_ancestors.extend(tree.ancestor_set_for(&s.a_tag));
                            let mut seen = std::collections::HashSet::new();
                            let valid_children = s
                                .child_addresses
                                .iter()
                                .filter(|c| {
                                    !item_ancestors.contains(&c.address)
                                        && seen.insert(c.address.as_str())
                                })
                                .count();
                            (valid_children > 0, valid_children)
                        }
                        Some(_) => (false, 0),
                        None => (sref.address.starts_with("30040:"), 0),
                    };
                    let click_addr = target_addr.clone();
                    rsx! {
                        li { key: "{sref.address}-{idx}",
                            button {
                                r#type: "button",
                                class: format!(
                                    "w-full flex items-center gap-2 px-2.5 py-2 rounded-xl text-left transition cursor-pointer {}",
                                    if is_selected {
                                        "bg-primary/12 text-primary font-semibold"
                                    } else {
                                        "hover:bg-accent text-foreground"
                                    },
                                ),
                                onclick: move |_| on_select.call(click_addr.clone()),
                                span { class: "text-[11px] font-mono text-muted-foreground/80 w-5 shrink-0 tabular-nums",
                                    "{idx + 1}."
                                }
                                span { class: "flex-1 text-sm truncate", "{label}" }
                                if is_index && child_count > 0 {
                                    span { class: "text-[11px] text-muted-foreground tabular-nums",
                                        "{child_count}"
                                    }
                                    ChevronDownIcon { class: "w-3.5 h-3.5 -rotate-90 text-muted-foreground shrink-0".to_string() }
                                } else if is_loading && resolved.is_none() {
                                    span { class: "w-2 h-2 rounded-full bg-muted-foreground/30 animate-pulse shrink-0" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compact horizontal TOC pills for mobile/narrow viewports (uses `.scrollbar-hide`).
#[component]
pub fn PublicationTocHorizontal(
    tree: PublicationTree,
    selected: Option<String>,
    on_select: EventHandler<String>,
) -> Element {
    let ordered = tree.ordered_reading_addresses();
    if ordered.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "flex gap-1.5 overflow-x-auto pb-1 scrollbar-hide",
            for (idx, addr) in ordered.iter().enumerate() {
                {
                    let title = tree.title_for(addr);
                    let is_active = selected.as_deref() == Some(addr.as_str());
                    let click_addr = addr.clone();
                    rsx! {
                        button {
                            key: "{addr}-{idx}",
                            r#type: "button",
                            class: format!(
                                "px-3 py-1 text-xs font-medium rounded-full whitespace-nowrap transition shrink-0 cursor-pointer {}",
                                if is_active {
                                    "bg-primary text-primary-foreground"
                                } else {
                                    "bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent"
                                },
                            ),
                            onclick: move |_| on_select.call(click_addr.clone()),
                            "{idx + 1}. {title}"
                        }
                    }
                }
            }
        }
    }
}

/// Deduplicated, clamped (0–100%) reading progress indicator.
#[component]
pub fn PublicationProgress(tree: PublicationTree, current_section: Option<String>) -> Element {
    let (cur, total, progress) = tree.progress_for(current_section.as_deref());
    rsx! {
        div { class: "flex items-center gap-3 text-xs text-muted-foreground",
            div { class: "flex-1 h-1.5 bg-muted rounded-full overflow-hidden",
                div {
                    class: "h-full bg-primary transition-all duration-300 rounded-full",
                    style: "width: {progress}%",
                }
            }
            if total > 0 {
                span { class: "tabular-nums shrink-0 font-medium",
                    "{cur} / {total} · {progress}%"
                }
            }
        }
    }
}

/// Skeleton loader for TOC.
#[component]
pub fn PublicationTocSkeleton() -> Element {
    rsx! {
        nav { class: "publication-toc animate-pulse",
            div { class: "px-3.5 py-3 border-b border-border/70",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/3 mt-1.5" }
            }
            div { class: "py-2 space-y-2 px-3",
                for _ in 0..8 {
                    div { class: "flex items-center gap-2 py-1",
                        div { class: "w-4 h-4 bg-muted rounded" }
                        div { class: "h-3 bg-muted rounded flex-1" }
                    }
                }
            }
        }
    }
}
