use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, ChevronDownIcon, FilterIcon, GlobeIcon, RefreshIcon, SearchIcon,
    XIcon,
};
use crate::components::{PopoverBackdrop, RelayDiscoveryCard, SettingsPageHeader};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::utils::nips::nip66;
use dioxus::prelude::*;

const NETWORK_TYPES: &[(&str, &str)] = &[
    ("all", "All"),
    ("clearnet", "Clearnet"),
    ("tor", "Tor"),
    ("i2p", "I2P"),
    ("loki", "Loki"),
];

const SORT_OPTIONS: &[(&str, &str)] = &[
    ("rtt", "Fastest (RTT)"),
    ("nips", "Most NIPs"),
    ("name", "Alphabetical"),
];

#[component]
pub fn RelayExplorer() -> Element {
    let mut discoveries = use_signal(Vec::<nip66::RelayDiscoveryData>::new);
    let mut is_loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let fetch_gen = use_stale_guard();
    let mut search_query = use_signal(String::new);
    let mut filter_network = use_signal(|| "all".to_string());
    let mut sort_by = use_signal(|| "rtt".to_string());
    let mut show_sort_menu = use_signal(|| false);
    let mut refetch_trigger = use_signal(|| 0u32);

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let _ = refetch_trigger.read();
        if !client_initialized || (has_signer && !user_relays_applied) {
            return;
        }
        let generation = fetch_gen.bump();
        is_loading.set(true);
        error.set(None);

        spawn(async move {
            let filter = nip66::discovery_filter(1000);
            let result = nostr_client::fetch(filter, nostr_client::FetchProfile::Discovery).await;

            if fetch_gen.current() != generation {
                return;
            }

            match result {
                Ok(events) => {
                    let parsed: Vec<nip66::RelayDiscoveryData> = events
                        .iter()
                        .filter_map(nip66::parse_relay_discovery)
                        .collect();
                    let aggregated = nip66::aggregate_discoveries(&parsed);
                    discoveries.set(aggregated);
                }
                Err(e) => {
                    error.set(Some(e.to_string()));
                }
            }
            is_loading.set(false);
        });
    });

    let filtered = use_memo(move || {
        let query = search_query.read().trim().to_lowercase();
        let network = filter_network.read().clone();
        let sort = sort_by.read().clone();
        let mut items: Vec<nip66::RelayDiscoveryData> = discoveries
            .read()
            .iter()
            .filter(|d| {
                if !query.is_empty() {
                    let matches_url = d.relay_url.to_lowercase().contains(&query);
                    let matches_topic = d.topics.iter().any(|t| t.to_lowercase().contains(&query));
                    if !matches_url && !matches_topic {
                        return false;
                    }
                }
                if network != "all" {
                    match &d.network_type {
                        Some(nt) if nt.eq_ignore_ascii_case(network.as_str()) => {}
                        _ => return false,
                    }
                }
                true
            })
            .cloned()
            .collect();

        match sort.as_str() {
            "rtt" => {
                items.sort_compact_by(|a, b| {
                    let a_rtt = a.rtt_open.unwrap_or(u64::MAX);
                    let b_rtt = b.rtt_open.unwrap_or(u64::MAX);
                    a_rtt.cmp(&b_rtt)
                });
            }
            "nips" => {
                items.sort_compact_by_key(|b| std::cmp::Reverse(b.supported_nips.len()));
            }
            "name" => {
                items.sort_compact_by(|a, b| a.relay_url.cmp(&b.relay_url));
            }
            _ => {}
        }

        items
    });

    let total_count = discoveries.read().len();
    let active_sort_label = SORT_OPTIONS
        .iter()
        .find(|(k, _)| *k == sort_by.read().as_str())
        .map(|(_, l)| *l)
        .unwrap_or("Fastest (RTT)");
    let has_search = !search_query.read().is_empty();
    let loading_now = *is_loading.read();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            SettingsPageHeader {
                title: "Relay Explorer".to_string(),
                subtitle: Some(format!("Discover relays via NIP-66 monitors · {total_count} found")),
                back_to: Some(Route::SettingsRelays {}),
                icon: Some(rsx! {
                    div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center",
                        GlobeIcon { class: "w-4 h-4".to_string() }
                    }
                }),
                right: Some(rsx! {
                    button {
                        r#type: "button",
                        aria_label: "Refresh relay discoveries",
                        title: "Refresh",
                        disabled: loading_now,
                        class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let next = refetch_trigger().wrapping_add(1);
                            refetch_trigger.set(next);
                        },
                        RefreshIcon {
                            class: if loading_now {
                                "w-4 h-4 animate-spin".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                        }
                    }
                }),
            }

            div { class: "max-w-5xl mx-auto px-4 py-4 space-y-4",
                div { class: "flex flex-col sm:flex-row sm:items-center gap-3",
                    div { class: "relative flex-1 min-w-0",
                        div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        input {
                            r#type: "text",
                            aria_label: "Filter relays or topics",
                            class: "w-full h-9 pl-9 pr-8 bg-muted/70 border border-border/80 rounded-full text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:border-blue-500/50 transition",
                            placeholder: "Filter relays or topics…",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                        if has_search {
                            button {
                                r#type: "button",
                                aria_label: "Clear filter",
                                class: "absolute right-2 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| search_query.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }

                    div { class: "flex items-center justify-between sm:justify-end gap-2",
                        div { class: "flex items-center gap-1 overflow-x-auto scrollbar-hide",
                            for (key, label) in NETWORK_TYPES {
                                {
                                    let is_active = filter_network.read().as_str() == *key;
                                    let nt_val = (*key).to_string();
                                    rsx! {
                                        button {
                                            key: "{key}",
                                            r#type: "button",
                                            class: if is_active {
                                                "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 whitespace-nowrap transition cursor-pointer"
                                            } else {
                                                "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer"
                                            },
                                            onclick: move |_| filter_network.set(nt_val.clone()),
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "relative shrink-0",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *show_sort_menu.peek();
                                    show_sort_menu.set(!cur);
                                },
                                FilterIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                span { "{active_sort_label}" }
                                ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            }
                            if *show_sort_menu.read() {
                                PopoverBackdrop {
                                    on_close: move |_| show_sort_menu.set(false),
                                }
                                div {
                                    class: "absolute right-0 top-full mt-1.5 w-44 rounded-2xl bg-card border border-border shadow-xl z-50 py-1.5 scrollbar-styled overflow-y-auto",
                                    role: "menu",
                                    aria_label: "Sort relays",
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Sort by"
                                    }
                                    for (key, label) in SORT_OPTIONS {
                                        {
                                            let is_selected = sort_by.read().as_str() == *key;
                                            let key_val = (*key).to_string();
                                            rsx! {
                                                button {
                                                    key: "{key}",
                                                    r#type: "button",
                                                    role: "menuitem",
                                                    class: if is_selected {
                                                        "w-full px-3.5 py-2 text-sm text-left bg-blue-500/12 text-blue-600 dark:text-blue-400 font-medium flex items-center justify-between cursor-pointer"
                                                    } else {
                                                        "w-full px-3.5 py-2 text-sm text-left hover:bg-accent/60 text-foreground flex items-center justify-between transition cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        sort_by.set(key_val.clone());
                                                        show_sort_menu.set(false);
                                                    },
                                                    span { "{label}" }
                                                    if is_selected {
                                                        CheckIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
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

                if loading_now {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for idx in 0..9 {
                            div { key: "relay-sk-{idx}", class: "bg-card border border-border/70 rounded-2xl p-4 animate-pulse space-y-3",
                                div { class: "h-4 bg-muted rounded-full w-3/4" }
                                div { class: "h-3 bg-muted rounded-full w-1/2" }
                                div { class: "flex gap-1.5",
                                    div { class: "h-5 bg-muted rounded-full w-16" }
                                    div { class: "h-5 bg-muted rounded-full w-16" }
                                    div { class: "h-5 bg-muted rounded-full w-16" }
                                }
                            }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "rounded-2xl bg-destructive/10 border border-destructive/30 p-6 text-center space-y-3",
                        div { class: "w-12 h-12 rounded-full nb-orb-surface text-destructive flex items-center justify-center mx-auto",
                            AlertTriangleIcon { class: "w-5 h-5".to_string() }
                        }
                        p { class: "text-sm font-medium text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                let next = refetch_trigger().wrapping_add(1);
                                refetch_trigger.set(next);
                            },
                            "Try Again"
                        }
                    }
                } else if filtered.read().is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                            GlobeIcon { class: "w-6 h-6".to_string() }
                        }
                        if has_search || filter_network.read().as_str() != "all" {
                            h3 { class: "text-base font-semibold text-foreground mb-1",
                                "No matching relays"
                            }
                            p { class: "text-sm text-muted-foreground mb-4",
                                "Try clearing your search query or switching network filters."
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-card border border-border hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    filter_network.set("all".to_string());
                                },
                                "Reset filters"
                            }
                        } else {
                            h3 { class: "text-base font-semibold text-foreground mb-1",
                                "No relay discovery data found"
                            }
                            p { class: "text-sm text-muted-foreground max-w-md",
                                "Make sure you're connected to relays that carry NIP-66 monitor events."
                            }
                        }
                    }
                } else {
                    div { class: "text-xs text-muted-foreground",
                        "Showing {filtered.read().len()} of {total_count} relays"
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for data in filtered.read().iter().cloned() {
                            RelayDiscoveryCard { key: "{data.relay_url}", data }
                        }
                    }
                }
            }
        }
    }
}
