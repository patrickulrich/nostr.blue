//! NIP-29 Relay-Hosted Groups Workspace (`/groups`).
//!
//! Features:
//! - Unified `52px` frosted header (`has_custom_mobile_header`, zero redundant page `+` button)
//! - `My Groups | Discover` segmented switcher + synced `By Relay | Flat` toggle (`GROUP_VIEW_MODE`)
//! - Triple-gate readiness (`CLIENT_INITIALIZED` + `HAS_SIGNER` + `USER_RELAYS_APPLIED`)
//! - NIP-11 Relay-Rail clustering with subgroup tree nesting (`parent_id`)
//! - Desktop `xl:` split-pane workspace (live `GroupWorkspace` side-by-side when a group is selected)

use crate::components::groups::card::{GroupCard, GroupCardSkeleton};
use crate::components::groups::explore::GroupExplore;
use crate::components::icons::{
    ChevronDownIcon, ChevronRightIcon, GlobeIcon, LayersIcon, ListIcon, RefreshIcon, SearchIcon,
    ShieldIcon, UsersIcon, XIcon,
};
use crate::components::ClientInitializing;
use crate::hooks::use_stale_guard;
use crate::routes::groups::group_detail::GroupWorkspace;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::relay::{nip11_info, USER_RELAYS_APPLIED};
use crate::stores::social::group_store::{
    encode_relay_url, fetch_user_groups, set_group_view_mode, Group, GroupViewMode, GROUPS_LOADING,
    GROUP_VIEW_MODE,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroupsTab {
    MyGroups,
    Discover,
}

fn short_relay_label(url: &str) -> String {
    url.trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/')
        .to_string()
}

#[component]
pub fn Groups() -> Element {
    let nav = use_navigator();
    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let relays_applied = *USER_RELAYS_APPLIED.read();

    let mut groups = use_signal(Vec::<Group>::new);
    let mut loading = use_signal(|| true);
    let mut error_msg = use_signal(|| None::<String>);
    let mut active_tab = use_signal(move || {
        if *HAS_SIGNER.peek() {
            GroupsTab::MyGroups
        } else {
            GroupsTab::Discover
        }
    });
    let mut show_search = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut collapsed_relays = use_signal(HashSet::<String>::new);
    let mut selected_split = use_signal(|| None::<(String, String)>);
    let refresh_guard = use_stale_guard();
    let fetch_guard = use_stale_guard();

    // Switch to Discover automatically if logged out
    use_effect(move || {
        if !*HAS_SIGNER.read() && *active_tab.peek() == GroupsTab::MyGroups {
            active_tab.set(GroupsTab::Discover);
        }
    });

    // Triple-gate readiness for kind:10009 user groups fetch
    let rev = refresh_guard.track();
    use_effect(use_reactive(
        (&client_ready, &has_signer, &relays_applied, &rev),
        move |(ready, signed_in, applied, _r)| {
            if !ready || !signed_in || !applied {
                if ready && !signed_in {
                    loading.set(false);
                    groups.set(Vec::new());
                }
                return;
            }
            let stamp = fetch_guard.bump();
            spawn(async move {
                loading.set(true);
                error_msg.set(None);
                match fetch_user_groups().await {
                    Ok(g) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        let relays: Vec<String> = g.iter().map(|gr| gr.relay_url.clone()).collect();
                        nip11_info::ensure_nip11_for(relays);
                        if selected_split.peek().is_none()
                            && let Some(first) = g.first()
                        {
                            selected_split.set(Some((first.relay_url.clone(), first.id.clone())));
                        }
                        groups.set(g);
                    }
                    Err(e) => {
                        if !fetch_guard.is_stale(stamp) {
                            log::warn!("Failed to fetch groups: {e}");
                            error_msg.set(Some(e));
                        }
                    }
                }
                if !fetch_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        },
    ));

    // Selecting a group: on wide desktop (xl: >= 1280px), switches the right split-pane;
    // on smaller viewports navigates directly to Route::GroupDetail.
    let handle_select_desktop = use_callback(move |g: Group| {
        selected_split.set(Some((g.relay_url, g.id)));
    });
    let handle_select_mobile = use_callback(move |g: Group| {
        nav.push(crate::route_paths::group_detail(&(encode_relay_url(&g.relay_url)), &(g.id), None));
    });

    if !client_ready {
        return rsx! { ClientInitializing {} };
    }

    let cur_tab = *active_tab.read();
    let cur_view = *GROUP_VIEW_MODE.read();
    let loading_global = *GROUPS_LOADING.read();
    let q = search_query.read().trim().to_ascii_lowercase();

    let filtered_groups: Vec<Group> = groups
        .read()
        .iter()
        .filter(|g| {
            if q.is_empty() {
                return true;
            }
            g.name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
                || g.about
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(&q))
                || g.id.to_ascii_lowercase().contains(&q)
                || g.relay_url.to_ascii_lowercase().contains(&q)
        })
        .cloned()
        .collect();

    // Group by host relay URL for Relay-Rail clustering
    let by_relay: BTreeMap<String, Vec<Group>> = {
        let mut map: BTreeMap<String, Vec<Group>> = BTreeMap::new();
        for g in &filtered_groups {
            map.entry(g.relay_url.clone()).or_default().push(g.clone());
        }
        map
    };

    let active_split = selected_split.read().clone();

    rsx! {
        div { class: "flex flex-col min-h-dynamic-screen xl:h-dynamic-screen pb-mobile-shell xl:pb-0 bg-background",
            // Unified 52px frosted sticky header (Design System §8A)
            header { class: "shrink-0 sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "px-3 sm:px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "flex items-center gap-2 min-w-0",
                            UsersIcon { class: "w-5 h-5 text-indigo-500 shrink-0 hidden sm:block".to_string() }
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "Groups" }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        // My Groups | Discover segmented control
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: if cur_tab == GroupsTab::MyGroups {
                                        "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| active_tab.set(GroupsTab::MyGroups),
                                    "My Groups"
                                }
                            }
                            button {
                                r#type: "button",
                                class: if cur_tab == GroupsTab::Discover {
                                    "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(GroupsTab::Discover),
                                {tr("spaces.discover")}
                            }
                        }

                        // Synced By Relay | Flat toggle on My Groups
                        if cur_tab == GroupsTab::MyGroups && has_signer {
                            div { class: "hidden sm:inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                                button {
                                    r#type: "button",
                                    title: "Cluster by relay",
                                    aria_label: "Group by relay",
                                    class: if cur_view == GroupViewMode::ByRelay {
                                        "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                    } else {
                                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| set_group_view_mode(GroupViewMode::ByRelay),
                                    LayersIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    title: "Flat list",
                                    aria_label: "Flat list view",
                                    class: if cur_view == GroupViewMode::Flat {
                                        "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                    } else {
                                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| set_group_view_mode(GroupViewMode::Flat),
                                    ListIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }

                        if cur_tab == GroupsTab::MyGroups {
                            button {
                                r#type: "button",
                                aria_label: "Filter groups",
                                aria_expanded: *show_search.read(),
                                class: if *show_search.read() {
                                    "p-2 rounded-lg bg-blue-500/12 text-blue-600 dark:text-blue-400 transition cursor-pointer"
                                } else {
                                    "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let next = !*show_search.peek();
                                    show_search.set(next);
                                    if !next {
                                        search_query.set(String::new());
                                    }
                                },
                                SearchIcon { class: "w-4 h-4".to_string() }
                            }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Refresh groups",
                            class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                refresh_guard.bump();
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                if *show_search.read() && cur_tab == GroupsTab::MyGroups {
                    div { class: "px-3 sm:px-4 pb-2.5",
                        div { class: "relative max-w-md",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-8 py-1.5 text-sm rounded-xl bg-muted/60 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Filter your groups or relays…",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "p-1 text-muted-foreground hover:text-foreground absolute right-2 top-1/2 -translate-y-1/2 cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            // Main Body: Split-pane on xl: for My Groups; full responsive width on < xl and Discover
            if cur_tab == GroupsTab::Discover {
                div { class: "flex-1 overflow-y-auto px-3 sm:px-4 py-4 max-w-5xl w-full mx-auto scrollbar-minimal",
                    GroupExplore {}
                }
            } else {
                div { class: "flex-1 min-h-0 flex",
                    // Left rail (full width on < xl, 360px fixed split-pane column on xl:)
                    div { class: "w-full xl:w-[370px] xl:shrink-0 xl:border-r xl:border-border/70 overflow-y-auto px-3 sm:px-4 py-4 space-y-4 scrollbar-minimal",
                        if *loading.read() || loading_global {
                            div { class: "space-y-3",
                                for i in 0..5 {
                                    GroupCardSkeleton { key: "my-skel-{i}" }
                                }
                            }
                        } else if let Some(ref err) = *error_msg.read() {
                            div { class: "p-4 rounded-2xl bg-destructive/10 border border-destructive/30 text-xs text-destructive space-y-2",
                                p { "{err}" }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg bg-background border border-border text-foreground font-medium cursor-pointer",
                                    onclick: move |_| {
                                        refresh_guard.bump();
                                    },
                                    {tr("common.retry")}
                                }
                            }
                        } else if filtered_groups.is_empty() {
                            div { class: "flex flex-col items-center justify-center py-16 text-center px-4",
                                div { class: "w-12 h-12 rounded-2xl bg-muted/70 text-muted-foreground flex items-center justify-center mb-3",
                                    UsersIcon { class: "w-6 h-6".to_string() }
                                }
                                p { class: "text-sm font-semibold text-foreground",
                                    if !q.is_empty() {
                                        "No groups match your filter"
                                    } else {
                                        "No joined groups yet"
                                    }
                                }
                                p { class: "text-xs text-muted-foreground mt-1 max-w-xs",
                                    "Discover NIP-29 relay-hosted rooms or create a new group via the + button."
                                }
                                button {
                                    r#type: "button",
                                    class: "mt-4 px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| active_tab.set(GroupsTab::Discover),
                                    "Explore Group Relays"
                                }
                            }
                        } else if cur_view == GroupViewMode::Flat {
                            div { class: "space-y-2.5",
                                for group in filtered_groups.iter() {
                                    {
                                        let is_sel = active_split.as_ref().is_some_and(|(r, id)| {
                                            r == &group.relay_url && id == &group.id
                                        });
                                        rsx! {
                                            div { key: "flat-{group.relay_url}-{group.id}",
                                                // Mobile / tablet navigates directly
                                                div { class: "xl:hidden",
                                                    GroupCard {
                                                        group: group.clone(),
                                                        on_select: handle_select_mobile,
                                                    }
                                                }
                                                // Desktop xl: selects in split pane
                                                div { class: "hidden xl:block",
                                                    GroupCard {
                                                        group: group.clone(),
                                                        on_select: handle_select_desktop,
                                                        selected: is_sel,
                                                        compact: true,
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            // By-Relay clustering with NIP-11 headers + subgroup indentation
                            div { class: "space-y-4",
                                for (relay_url, relay_groups) in by_relay {
                                    {
                                        let is_collapsed = collapsed_relays.read().contains(&relay_url);
                                        let info = nip11_info::lookup(&relay_url);
                                        let relay_title = info
                                            .as_ref()
                                            .and_then(|i| i.name.clone())
                                            .unwrap_or_else(|| short_relay_label(&relay_url));
                                        let relay_key = relay_url.clone();

                                        // Nest subgroups under their parent on this relay
                                        let id_set: HashSet<String> =
                                            relay_groups.iter().map(|g| g.id.clone()).collect();
                                        let mut children_map: HashMap<String, Vec<Group>> =
                                            HashMap::new();
                                        let mut roots: Vec<Group> = Vec::new();
                                        for g in relay_groups {
                                            if let Some(ref pid) = g.parent_id
                                                && id_set.contains(pid)
                                            {
                                                children_map.entry(pid.clone()).or_default().push(g);
                                                continue;
                                            }
                                            roots.push(g);
                                        }

                                        rsx! {
                                            section { key: "rail-{relay_url}", class: "space-y-2",
                                                button {
                                                    r#type: "button",
                                                    class: "w-full flex items-center justify-between gap-2 px-2 py-1.5 rounded-xl hover:bg-muted/60 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let mut set = collapsed_relays.write();
                                                        if set.contains(&relay_key) {
                                                            set.remove(&relay_key);
                                                        } else {
                                                            set.insert(relay_key.clone());
                                                        }
                                                    },
                                                    div { class: "flex items-center gap-2 min-w-0",
                                                        if is_collapsed {
                                                            ChevronRightIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                        } else {
                                                            ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                        }
                                                        if let Some(ref icon) = info.as_ref().and_then(|i| i.icon.clone()) {
                                                            img {
                                                                src: "{icon}",
                                                                class: "w-4 h-4 rounded object-cover shrink-0",
                                                                alt: "",
                                                            }
                                                        } else {
                                                            GlobeIcon { class: "w-3.5 h-3.5 text-indigo-500 shrink-0".to_string() }
                                                        }
                                                        span { class: "text-xs font-semibold text-foreground truncate",
                                                            "{relay_title}"
                                                        }
                                                        if info.as_ref().and_then(|i| i.signing_pubkey_hex()).is_some() {
                                                            ShieldIcon { class: "w-3 h-3 text-emerald-500 shrink-0".to_string() }
                                                        }
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0",
                                                        "{id_set.len()}"
                                                    }
                                                }

                                                if !is_collapsed {
                                                    div { class: "space-y-2",
                                                        for group in roots {
                                                            {
                                                                let children = children_map.remove(&group.id).unwrap_or_default();
                                                                let is_sel = active_split.as_ref().is_some_and(|(r, id)| {
                                                                    r == &group.relay_url && id == &group.id
                                                                });
                                                                rsx! {
                                                                    div { key: "grp-{group.relay_url}-{group.id}", class: "space-y-1.5",
                                                                        div { class: "xl:hidden",
                                                                            GroupCard {
                                                                                group: group.clone(),
                                                                                on_select: handle_select_mobile,
                                                                            }
                                                                        }
                                                                        div { class: "hidden xl:block",
                                                                            GroupCard {
                                                                                group: group.clone(),
                                                                                on_select: handle_select_desktop,
                                                                                selected: is_sel,
                                                                                compact: true,
                                                                            }
                                                                        }
                                                                        if !children.is_empty() {
                                                                            div { class: "pl-4 border-l-2 border-border/60 space-y-1.5",
                                                                                for child in children {
                                                                                    {
                                                                                        let c_sel = active_split.as_ref().is_some_and(|(r, id)| {
                                                                                            r == &child.relay_url && id == &child.id
                                                                                        });
                                                                                        rsx! {
                                                                                            div { key: "sub-{child.relay_url}-{child.id}",
                                                                                                div { class: "xl:hidden",
                                                                                                    GroupCard {
                                                                                                        group: child.clone(),
                                                                                                        on_select: handle_select_mobile,
                                                                                                        compact: true,
                                                                                                    }
                                                                                                }
                                                                                                div { class: "hidden xl:block",
                                                                                                    GroupCard {
                                                                                                        group: child.clone(),
                                                                                                        on_select: handle_select_desktop,
                                                                                                        selected: c_sel,
                                                                                                        compact: true,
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
                                    }
                                }
                            }
                        }
                    }

                    // Right desktop split-pane (xl: only)
                    div { class: "hidden xl:flex flex-1 min-w-0 min-h-0 flex-col bg-background",
                        if let Some((ref r_url, ref gid)) = active_split {
                            for _ in std::iter::once(()) {
                                GroupWorkspace {
                                    key: "split-{r_url}-{gid}",
                                    relay_url: r_url.clone(),
                                    group_id: gid.clone(),
                                    invite: None,
                                    embedded: true,
                                }
                            }
                        } else {
                            div { class: "flex-1 flex flex-col items-center justify-center text-center p-8 text-muted-foreground",
                                div { class: "w-14 h-14 rounded-2xl bg-muted/60 flex items-center justify-center mb-3",
                                    UsersIcon { class: "w-7 h-7".to_string() }
                                }
                                p { class: "text-sm font-semibold text-foreground", "Select a group" }
                                p { class: "text-xs mt-1 max-w-xs",
                                    "Choose any group from the relay rail on the left to read chat, threads, and member activity."
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
