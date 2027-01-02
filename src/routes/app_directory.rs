//! Shared frosted All-Apps directory and customizable **Fast Pass** shelf.
//!
//! Rendered both inside the Desktop/Tablet `All Apps` popover and inside the
//! Phone slide-out navigation drawer so navigation shares the exact same
//! theme-tinted circular orb aesthetic as the global `+` create launcher.

use super::sidebar_icons::render_sidebar_icon;
use super::Route;
use crate::components::icons::{SearchIcon, SettingsIcon, XIcon, ZapIcon};
use crate::components::nsite_card::NsiteIconOrb;
use crate::stores::nsite::NSITE_PREFS;
use crate::stores::sidebar_store::{
    self, AppDirectoryGroup, FastPassEntry, FastPassPreferencesData, SidebarItem, FAST_PASS_PREFS,
    MAX_FAST_PASS_SLOTS, MIN_FAST_PASS_SLOTS,
};
use crate::stores::{auth_store, back_navigation};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub(super) struct AppDirectoryPanelProps {
    /// Called after navigating to a destination (closes popover / drawer).
    pub on_select: EventHandler<()>,
    /// True when rendered inside the phone slide-out drawer.
    #[props(default = false)]
    pub is_drawer: bool,
}

#[component]
pub(super) fn AppDirectoryPanel(props: AppDirectoryPanelProps) -> Element {
    let navigator = navigator();
    let current_route = use_route::<Route>();
    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let pubkey = auth.pubkey.clone();
    let fast_pass = FAST_PASS_PREFS.read().clone();
    let mut filter_query = use_signal(String::new);
    let mut editing_fast_pass = use_signal(|| false);

    let fp_limit = fast_pass.normalized_limit();
    let fp_entries = fast_pass.resolved_entries(is_authenticated);
    let fp_builtin_items: Vec<SidebarItem> = fp_entries
        .iter()
        .filter_map(|e| match e {
            FastPassEntry::BuiltIn(item) => Some(*item),
            FastPassEntry::Nsite(_) => None,
        })
        .collect();
    let fp_wire_ids: Vec<String> = fp_entries.iter().map(FastPassEntry::wire_id).collect();
    let is_editing = *editing_fast_pass.read();
    let is_full = fp_entries.len() >= fp_limit;
    let empty_slots = fp_limit.saturating_sub(fp_entries.len());
    let fp_grid_cols = if fp_limit <= MIN_FAST_PASS_SLOTS {
        "grid-cols-3"
    } else {
        "grid-cols-4"
    };

    let visible_all = sidebar_store::compute_visible_items(SidebarItem::ALL, is_authenticated);
    let pinned_sites = NSITE_PREFS.read().pinned_sites.clone();
    let query_lower = filter_query.read().trim().to_lowercase();
    let matching_pinned_sites: Vec<crate::stores::nsite::PinnedNsite> = pinned_sites
        .iter()
        .filter(|p| {
            query_lower.is_empty()
                || p.title.to_lowercase().contains(&query_lower)
                || p.d_tag
                    .as_deref()
                    .is_some_and(|d| d.to_lowercase().contains(&query_lower))
        })
        .cloned()
        .collect();

    let grouped_apps: Vec<(AppDirectoryGroup, Vec<SidebarItem>)> = AppDirectoryGroup::ALL
        .iter()
        .copied()
        .filter_map(|group| {
            let items: Vec<SidebarItem> = visible_all
                .iter()
                .copied()
                .filter(|item| item.directory_group() == Some(group))
                .filter(|item| {
                    query_lower.is_empty()
                        || item.label().to_lowercase().contains(&query_lower)
                        || item.id().contains(&query_lower)
                })
                .collect();
            if items.is_empty() {
                None
            } else {
                Some((group, items))
            }
        })
        .collect();

    let on_select = props.on_select;
    let navigate_item = move |item: SidebarItem| {
        let pk = auth_store::get_pubkey();
        if let Some(route) = item.as_route(pk.as_deref()) {
            let mut edit_sig = editing_fast_pass;
            let mut filter_sig = filter_query;
            edit_sig.set(false);
            filter_sig.set(String::new());
            on_select.call(());
            navigator.push(route);
        }
    };

    let navigate_nsite = move |address_key: String| {
        let mut edit_sig = editing_fast_pass;
        let mut filter_sig = filter_query;
        edit_sig.set(false);
        filter_sig.set(String::new());
        on_select.call(());
        navigator.push(Route::SiteBrowser {
            address: address_key,
        });
    };

    let save_fp_wire_ids = move |next_ids: Vec<String>, next_limit: usize| {
        let prev = FAST_PASS_PREFS.peek().clone();
        let updated = FastPassPreferencesData::from_edited_entries_preserving_unavailable(
            &prev,
            &next_ids,
            next_limit,
        );
        spawn(async move {
            sidebar_store::save_fast_pass_preferences(updated).await;
        });
    };

    let item_is_active = |item: SidebarItem| -> bool {
        if let Some(route) = item.as_route(pubkey.as_deref()) {
            route == current_route || route.section() == current_route.section()
        } else {
            false
        }
    };

    rsx! {
        div { class: "flex flex-col flex-1 min-h-0",
            // Search / Jump input
            div { class: "px-3.5 py-2.5 border-b border-border shrink-0",
                div { class: "relative",
                    span { class: "absolute start-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                        SearchIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    input {
                        r#type: "text",
                        value: "{filter_query}",
                        placeholder: "Jump to any app (Recipes, Nests, Wiki…)",
                        aria_label: "Filter apps",
                        class: "w-full text-xs ps-8 pe-8 py-2 rounded-xl bg-background border border-border text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/45",
                        oninput: move |e| filter_query.set(e.value()),
                    }
                    if !filter_query.read().is_empty() {
                        button {
                            r#type: "button",
                            aria_label: "Clear app filter",
                            class: "absolute end-2 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| filter_query.set(String::new()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Scrollable body: Fast Pass (directly below Search & above Media & Live) + Categories
            div { class: "p-3.5 space-y-4 overflow-y-auto flex-1 scrollbar-minimal",
                if query_lower.is_empty() {
                    div {
                        class: if is_editing {
                            "rounded-2xl p-3 border border-blue-500/50 bg-blue-500/[0.06] space-y-2.5 transition-colors"
                        } else {
                            "rounded-2xl p-3 border border-border bg-background/65 space-y-2.5 transition-colors"
                        },
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-1.5",
                                ZapIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                                span { class: "text-xs font-bold tracking-tight text-foreground",
                                    "Fast Pass"
                                }
                                span { class: "text-xs text-muted-foreground",
                                    "{fp_entries.len()}/{fp_limit}"
                                }
                            }
                            div { class: "flex items-center gap-1.5",
                                if is_editing {
                                    div { class: "inline-flex items-center rounded-md border border-border bg-card p-0.5 text-xs",
                                        for cap in [MIN_FAST_PASS_SLOTS, MAX_FAST_PASS_SLOTS] {
                                            {
                                                let fp_for_cap = fp_wire_ids.clone();
                                                rsx! {
                                                    button {
                                                        key: "fp-cap-{cap}",
                                                        r#type: "button",
                                                        class: if fp_limit == cap {
                                                            "px-1.5 py-0.5 rounded bg-blue-500 text-white font-semibold cursor-pointer"
                                                        } else {
                                                            "px-1.5 py-0.5 rounded text-muted-foreground hover:text-foreground cursor-pointer"
                                                        },
                                                        onclick: move |_| save_fp_wire_ids(fp_for_cap.clone(), cap),
                                                        "{cap}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: if is_editing {
                                        "text-xs font-semibold px-2.5 py-0.5 rounded-full bg-blue-500 text-white cursor-pointer transition"
                                    } else {
                                        "text-xs font-semibold px-2 py-0.5 rounded-full text-blue-500 hover:bg-blue-500/12 cursor-pointer transition"
                                    },
                                    onclick: move |_| {
                                        let next = !*editing_fast_pass.peek();
                                        editing_fast_pass.set(next);
                                    },
                                    if is_editing { "Done" } else { "Edit" }
                                }
                            }
                        }

                        if is_editing {
                            p { class: "text-xs text-muted-foreground leading-snug",
                                "Tap × to remove, ‹ › to reorder, or tap + on any app below to pin it."
                            }
                        }

                        div { class: "grid {fp_grid_cols} gap-x-2 gap-y-3",
                            for (idx, entry) in fp_entries.iter().enumerate() {
                                {
                                    let wire = entry.wire_id();
                                    let entry_label = entry.label();
                                    let active = !is_editing && match entry {
                                        FastPassEntry::BuiltIn(item) => item_is_active(*item),
                                        FastPassEntry::Nsite(p) => matches!(
                                            &current_route,
                                            Route::SiteBrowser { address } if address == &p.address_key
                                        ),
                                    };
                                    let fp_for_remove = fp_wire_ids.clone();
                                    let fp_for_left = fp_wire_ids.clone();
                                    let fp_for_right = fp_wire_ids.clone();
                                    let wire_rm = wire.clone();
                                    let ring = if active { "nb-orb-context" } else { "" };
                                    let entry_click = entry.clone();
                                    rsx! {
                                        div {
                                            key: "fp-{wire}",
                                            class: "relative flex flex-col items-center gap-1 group",
                                            button {
                                                r#type: "button",
                                                aria_label: "{entry_label}",
                                                class: match entry {
                                                    FastPassEntry::BuiltIn(item) => format!(
                                                        "relative w-11 h-11 rounded-full nb-orb-surface {ring} {} flex items-center justify-center transition-transform cursor-pointer group-hover:scale-108",
                                                        item.accent_class()
                                                    ),
                                                    FastPassEntry::Nsite(_) => format!(
                                                        "relative rounded-full {ring} flex items-center justify-center transition-transform cursor-pointer group-hover:scale-108"
                                                    ),
                                                },
                                                onclick: move |_| {
                                                    if is_editing {
                                                        let next: Vec<String> = fp_for_remove
                                                            .iter()
                                                            .filter(|x| !x.eq_ignore_ascii_case(&wire_rm))
                                                            .cloned()
                                                            .collect();
                                                        save_fp_wire_ids(next, fp_limit);
                                                    } else {
                                                        match &entry_click {
                                                            FastPassEntry::BuiltIn(item) => navigate_item(*item),
                                                            FastPassEntry::Nsite(p) => navigate_nsite(p.address_key.clone()),
                                                        }
                                                    }
                                                },
                                                match entry {
                                                    FastPassEntry::BuiltIn(item) => rsx! {
                                                        {render_sidebar_icon(item, "w-5 h-5")}
                                                    },
                                                    FastPassEntry::Nsite(p) => rsx! {
                                                        NsiteIconOrb {
                                                            site_key: p.site_key.clone(),
                                                            title: p.title.clone(),
                                                            is_napplet: nostrblue_protocol::nsite::is_napplet_kind(p.kind),
                                                            offline_cached: p.offline_cached,
                                                            size_class: "w-11 h-11".to_string(),
                                                        }
                                                    },
                                                }
                                                if is_editing {
                                                    span { class: "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-red-500 text-white text-xs leading-none font-bold flex items-center justify-center shadow",
                                                        "×"
                                                    }
                                                }
                                            }
                                            span {
                                                class: if active {
                                                    "text-xs font-semibold text-blue-500 truncate max-w-full"
                                                } else {
                                                    "text-xs font-medium text-foreground truncate max-w-full"
                                                },
                                                "{entry_label}"
                                            }
                                            if is_editing {
                                                div { class: "flex items-center gap-1",
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move left",
                                                        disabled: idx == 0,
                                                        class: "px-1.5 rounded bg-card border border-border text-xs disabled:opacity-30 cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut next = fp_for_left.clone();
                                                            if idx > 0 && idx < next.len() {
                                                                next.swap(idx, idx - 1);
                                                                save_fp_wire_ids(next, fp_limit);
                                                            }
                                                        },
                                                        "‹"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move right",
                                                        disabled: idx + 1 >= fp_entries.len(),
                                                        class: "px-1.5 rounded bg-card border border-border text-xs disabled:opacity-30 cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut next = fp_for_right.clone();
                                                            if idx + 1 < next.len() {
                                                                next.swap(idx, idx + 1);
                                                                save_fp_wire_ids(next, fp_limit);
                                                            }
                                                        },
                                                        "›"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if is_editing && empty_slots > 0 {
                                for slot_idx in 0..empty_slots {
                                    div {
                                        key: "fp-empty-{slot_idx}",
                                        class: "flex flex-col items-center gap-1 opacity-65",
                                        span { class: "w-11 h-11 rounded-full border border-dashed border-blue-500/60 flex items-center justify-center text-blue-500 text-xs font-bold",
                                            "+"
                                        }
                                        span { class: "text-xs text-muted-foreground", "Open" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Pinned NIP-5A/5D Sites & Napplets quick section
                if !matching_pinned_sites.is_empty() {
                    div { class: "space-y-2.5",
                        div { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Pinned Sites & Apps"
                        }
                        div { class: "grid grid-cols-3 gap-x-2 gap-y-3",
                            for pinned in matching_pinned_sites {
                                {
                                    let wire = pinned.fast_pass_wire_id();
                                    let in_fp = fp_wire_ids.iter().any(|x| x.eq_ignore_ascii_case(&wire));
                                    let can_add = is_editing && !in_fp && !is_full;
                                    let fp_snap = fp_wire_ids.clone();
                                    let addr_go = pinned.address_key.clone();
                                    let wire_toggle = wire.clone();
                                    let dimmed = if is_editing && !in_fp && is_full { "opacity-45" } else { "" };
                                    rsx! {
                                        button {
                                            key: "dir-nsite-{pinned.address_key}",
                                            r#type: "button",
                                            aria_label: "{pinned.title}",
                                            class: "relative flex flex-col items-center gap-1.5 group cursor-pointer {dimmed}",
                                            onclick: move |_| {
                                                if is_editing {
                                                    let mut next = fp_snap.clone();
                                                    if in_fp {
                                                        next.retain(|x| !x.eq_ignore_ascii_case(&wire_toggle));
                                                        save_fp_wire_ids(next, fp_limit);
                                                    } else if next.len() < fp_limit {
                                                        next.push(wire_toggle.clone());
                                                        save_fp_wire_ids(next, fp_limit);
                                                    }
                                                } else {
                                                    navigate_nsite(addr_go.clone());
                                                }
                                            },
                                            span { class: "relative group-hover:scale-110 transition-transform",
                                                NsiteIconOrb {
                                                    site_key: pinned.site_key.clone(),
                                                    title: pinned.title.clone(),
                                                    is_napplet: nostrblue_protocol::nsite::is_napplet_kind(pinned.kind),
                                                    offline_cached: pinned.offline_cached,
                                                    size_class: "w-11 h-11".to_string(),
                                                }
                                                if is_editing {
                                                    if in_fp {
                                                        span { class: "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-blue-500 text-white text-xs leading-none font-bold flex items-center justify-center",
                                                            "✓"
                                                        }
                                                    } else {
                                                        span {
                                                            class: if can_add {
                                                                "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-blue-500/20 text-blue-500 border border-blue-500/60 text-xs leading-none font-bold flex items-center justify-center"
                                                            } else {
                                                                "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-muted text-muted-foreground text-xs leading-none font-bold flex items-center justify-center"
                                                            },
                                                            "+"
                                                        }
                                                    }
                                                }
                                            }
                                            span { class: "text-xs font-medium text-foreground truncate max-w-full",
                                                "{pinned.title}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Categorized sections starting with Media & Live
                if grouped_apps.is_empty() {
                    div { class: "py-6 text-center text-xs text-muted-foreground",
                        "No matching apps"
                    }
                } else {
                    for (group, items) in grouped_apps {
                        div {
                            key: "app-group-{group.title()}",
                            class: "space-y-2.5",
                            div { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "{group.title()}"
                            }
                            div { class: "grid grid-cols-3 gap-x-2 gap-y-3",
                                for item in items {
                                    {
                                        let active = item_is_active(item) && !is_editing;
                                        let in_fp = fp_builtin_items.contains(&item);
                                        let can_add = is_editing && !in_fp && !is_full;
                                        let fp_snapshot = fp_wire_ids.clone();
                                        let ring = if active { "nb-orb-context" } else { "" };
                                        let dimmed = if is_editing && !in_fp && is_full {
                                            "opacity-45"
                                        } else {
                                            ""
                                        };
                                        rsx! {
                                            button {
                                                key: "dir-{item.id()}",
                                                r#type: "button",
                                                aria_label: "{item.label()}",
                                                class: "relative flex flex-col items-center gap-1.5 group cursor-pointer {dimmed}",
                                                onclick: move |_| {
                                                    if is_editing {
                                                        let mut next = fp_snapshot.clone();
                                                        let item_id = item.id();
                                                        if in_fp {
                                                            next.retain(|x| x != item_id);
                                                            save_fp_wire_ids(next, fp_limit);
                                                        } else if next.len() < fp_limit {
                                                            next.push(item_id.to_string());
                                                            save_fp_wire_ids(next, fp_limit);
                                                        }
                                                    } else {
                                                        navigate_item(item);
                                                    }
                                                },
                                                span {
                                                    class: "relative w-11 h-11 rounded-full nb-orb-surface {ring} {item.accent_class()} flex items-center justify-center group-hover:scale-110 transition-transform",
                                                    {render_sidebar_icon(&item, "w-5 h-5")}
                                                    if is_editing {
                                                        if in_fp {
                                                            span { class: "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-blue-500 text-white text-xs leading-none font-bold flex items-center justify-center",
                                                                "✓"
                                                            }
                                                        } else {
                                                            span {
                                                                class: if can_add {
                                                                    "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-blue-500/20 text-blue-500 border border-blue-500/60 text-xs leading-none font-bold flex items-center justify-center"
                                                                } else {
                                                                    "absolute -top-1 -end-1 w-4 h-4 rounded-full bg-muted text-muted-foreground text-xs leading-none font-bold flex items-center justify-center"
                                                                },
                                                                "+"
                                                            }
                                                        }
                                                    }
                                                }
                                                span {
                                                    class: if active {
                                                        "text-xs font-semibold text-blue-500 truncate max-w-full"
                                                    } else {
                                                        "text-xs font-medium text-foreground truncate max-w-full"
                                                    },
                                                    "{item.label()}"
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

            // Always-visible Customize Sidebar footer (never buried on Page 4!)
            div { class: "px-3.5 py-2.5 border-t border-border flex items-center justify-between bg-background/55 shrink-0",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 text-xs font-semibold text-blue-500 hover:underline cursor-pointer",
                    onclick: move |_| {
                        editing_fast_pass.set(false);
                        props.on_select.call(());
                        *back_navigation::SIDEBAR_CUSTOMIZER_OPEN.write() = true;
                    },
                    SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "{crate::stores::ui::i18n::tr(\"nav.edit_sidebar\")}" }
                }
                if props.is_drawer {
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            editing_fast_pass.set(false);
                            props.on_select.call(());
                            *back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                        },
                        "Edit + Menu"
                    }
                } else {
                    span { class: "text-xs text-muted-foreground",
                        "{visible_all.len()} apps"
                    }
                }
            }
        }
    }
}
