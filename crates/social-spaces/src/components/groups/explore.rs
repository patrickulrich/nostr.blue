//! NIP-29 Relay Browser & Group Discovery with NIP-11 relay headers,
//! saved `kind:10009` `r` server bookmarks, and subgroup tree nesting.

use crate::components::groups::card::{GroupCard, GroupCardSkeleton};
use crate::components::icons::{GlobeIcon, LockIcon, PlusIcon, SearchIcon, ShieldIcon};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::relay::nip11_info;
use crate::stores::social::group_store::{
    add_group_relay_server, fetch_groups_from_relay, Group, RECOMMENDED_GROUP_RELAYS,
    USER_GROUP_RELAYS,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

fn relay_label(url: &str) -> String {
    url.trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/')
        .to_string()
}

#[component]
pub fn GroupExplore(
    /// Optional selection callback when hosted inside the desktop split-pane.
    #[props(default)]
    on_select: Option<EventHandler<Group>>,
) -> Element {
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let mut relay_input = use_signal(String::new);
    let mut groups = use_signal(Vec::<Group>::new);
    let mut loading = use_signal(|| false);
    let mut saving_relay = use_signal(|| false);
    let mut selected_relay = use_signal(|| None::<String>);
    let mut search_query = use_signal(String::new);
    let mut error_msg = use_signal(|| None::<String>);

    // Combine recommended + user's saved `r` group servers (deduped)
    let saved_relays = USER_GROUP_RELAYS.read().clone();
    let mut all_relays: Vec<String> = Vec::new();
    let mut seen_relays: HashSet<String> = HashSet::new();
    for r in saved_relays
        .iter()
        .map(String::as_str)
        .chain(RECOMMENDED_GROUP_RELAYS.iter().copied())
    {
        let norm = r.trim_end_matches('/').to_ascii_lowercase();
        if seen_relays.insert(norm) {
            all_relays.push(r.to_string());
        }
    }

    // Fetch NIP-11 docs for preset & saved group relays
    let relays_for_nip11 = all_relays.clone();
    use_effect(move || {
        nip11_info::ensure_nip11_for(relays_for_nip11.clone());
    });

    let load_groups = move |relay_url: String| {
        let trimmed = relay_url.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        nip11_info::ensure_nip11_for(vec![trimmed.clone()]);
        spawn(async move {
            loading.set(true);
            error_msg.set(None);
            selected_relay.set(Some(trimmed.clone()));
            match fetch_groups_from_relay(&trimmed).await {
                Ok(g) => groups.set(g),
                Err(e) => {
                    log::warn!("Failed to fetch groups from {trimmed}: {e}");
                    error_msg.set(Some(e));
                    groups.set(Vec::new());
                }
            }
            loading.set(false);
        });
    };

    // Auto-load the first relay on initial mount
    let initial_relay = all_relays.first().cloned();
    use_effect(move || {
        if selected_relay.peek().is_none()
            && let Some(ref first) = initial_relay
        {
            load_groups(first.clone());
        }
    });

    let cur_relay = selected_relay.read().clone();
    let cur_nip11 = cur_relay.as_deref().and_then(nip11_info::lookup);
    let is_cur_saved = cur_relay.as_deref().is_some_and(|r| {
        let norm = r.trim_end_matches('/');
        saved_relays
            .iter()
            .any(|s| s.trim_end_matches('/').eq_ignore_ascii_case(norm))
    });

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
        })
        .cloned()
        .collect();

    // Cluster subgroups underneath their parent on this relay
    let id_set: HashSet<String> = filtered_groups.iter().map(|g| g.id.clone()).collect();
    let mut children_by_parent: HashMap<String, Vec<Group>> = HashMap::new();
    let mut root_groups: Vec<Group> = Vec::new();
    for g in filtered_groups {
        if let Some(ref pid) = g.parent_id
            && id_set.contains(pid)
        {
            children_by_parent.entry(pid.clone()).or_default().push(g);
            continue;
        }
        root_groups.push(g);
    }

    rsx! {
        div { class: "space-y-4",
            // Relay picker rail + custom wss:// input
            div { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
                div { class: "flex items-center gap-2",
                    input {
                        class: "flex-1 px-3 py-2 text-sm rounded-xl bg-background border border-border focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 font-mono",
                        r#type: "text",
                        placeholder: "wss://groups.example.com",
                        value: "{relay_input}",
                        oninput: move |e| relay_input.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                        disabled: relay_input.read().trim().is_empty() || *loading.read(),
                        onclick: move |_| {
                            let url = relay_input.peek().trim().to_string();
                            if !url.is_empty() {
                                load_groups(url);
                            }
                        },
                        if *loading.read() { "Browsing…" } else { "Browse" }
                    }
                }

                div { class: "flex flex-wrap gap-1.5",
                    for relay in all_relays.iter() {
                        {
                            let r_str = relay.clone();
                            let active = cur_relay.as_deref() == Some(relay.as_str());
                            let info = nip11_info::lookup(relay);
                            let chip_name = info
                                .as_ref()
                                .and_then(|i| i.name.clone())
                                .unwrap_or_else(|| relay_label(relay));
                            rsx! {
                                button {
                                    key: "relay-{relay}",
                                    r#type: "button",
                                    class: if active {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/40 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                    },
                                    onclick: move |_| load_groups(r_str.clone()),
                                    GlobeIcon { class: "w-3 h-3 shrink-0".to_string() }
                                    span { class: "truncate max-w-[180px]", "{chip_name}" }
                                }
                            }
                        }
                    }
                }
            }

            // Active relay NIP-11 header card
            if let Some(ref relay_url) = cur_relay {
                div { class: "bg-card border border-border/60 rounded-2xl p-3.5 flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        if let Some(ref icon) = cur_nip11
                            .as_ref()
                            .and_then(|i| i.icon.as_deref())
                            .filter(|u| crate::utils::is_valid_http_url(u))
                        {
                            img {
                                src: "{icon}",
                                class: "w-9 h-9 rounded-xl object-cover bg-muted shrink-0",
                                alt: "",
                            }
                        } else {
                            div { class: "w-9 h-9 rounded-xl bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 flex items-center justify-center shrink-0",
                                GlobeIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                h3 { class: "text-sm font-semibold text-foreground truncate",
                                    {cur_nip11.as_ref().and_then(|i| i.name.clone()).unwrap_or_else(|| relay_label(relay_url))}
                                }
                                if cur_nip11.as_ref().is_some_and(|i| i.nip29_subgroups) {
                                    span { class: "px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold",
                                        "Subgroups"
                                    }
                                }
                                if cur_nip11.as_ref().is_some_and(|i| i.paid) {
                                    span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                        "Paid"
                                    }
                                }
                                if cur_nip11.as_ref().is_some_and(|i| i.auth_required) {
                                    span { class: "inline-flex items-center gap-0.5 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold",
                                        LockIcon { class: "w-2.5 h-2.5".to_string() }
                                        "Auth"
                                    }
                                }
                                if cur_nip11.as_ref().and_then(|i| i.signing_pubkey_hex()).is_some() {
                                    ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                }
                            }
                            p { class: "text-[11px] font-mono text-muted-foreground truncate", "{relay_url}" }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        if has_signer && !is_cur_saved {
                            button {
                                r#type: "button",
                                disabled: *saving_relay.read(),
                                class: "px-2.5 py-1.5 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                onclick: {
                                    let r = relay_url.clone();
                                    move |_| {
                                        let r = r.clone();
                                        let toast_c = toast;
                                        saving_relay.set(true);
                                        spawn(async move {
                                            match add_group_relay_server(&r).await {
                                                Ok(_) => toast_c.success(
                                                    "Relay saved to your NIP-29 list".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                ),
                                                Err(err) => toast_c.error(
                                                    err,
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                ),
                                            }
                                            saving_relay.set(false);
                                        });
                                    }
                                },
                                "Save Relay"
                            }
                        }
                        if has_signer {
                            Link {
                                to: crate::route_paths::group_new((Some(relay_url.clone())).as_deref(), None),
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition",
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "New Group" }
                            }
                        }
                    }
                }
            }

            // Filter bar
            if !groups.read().is_empty() {
                div { class: "relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        class: "w-full pl-9 pr-3 py-2 text-sm rounded-xl bg-muted/50 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        placeholder: "Filter groups on this relay…",
                        value: "{search_query}",
                        oninput: move |e| search_query.set(e.value()),
                    }
                }
            }

            if let Some(ref err) = *error_msg.read() {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive",
                    "{err}"
                }
            }

            if *loading.read() {
                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                    for i in 0..4 {
                        GroupCardSkeleton { key: "exp-skel-{i}" }
                    }
                }
            } else if root_groups.is_empty() {
                div { class: "text-center py-12 text-muted-foreground text-sm",
                    "No public groups found on this relay."
                }
            } else {
                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                    for group in root_groups {
                        {
                            let children = children_by_parent.remove(&group.id).unwrap_or_default();
                            rsx! {
                                div { key: "{group.relay_url}-{group.id}", class: "space-y-2",
                                    GroupCard {
                                        group: group.clone(),
                                        on_select,
                                    }
                                    if !children.is_empty() {
                                        div { class: "pl-4 border-l-2 border-border/60 space-y-2",
                                            for child in children {
                                                GroupCard {
                                                    key: "{child.relay_url}-{child.id}",
                                                    group: child,
                                                    on_select,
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
