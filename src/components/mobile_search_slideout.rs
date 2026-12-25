use dioxus::prelude::Event as DioxusEvent;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

use crate::components::icons::{ExternalLinkIcon, SearchIcon, UserIcon, XIcon};
use crate::components::{Sheet, SheetContent, SheetSide, UserAvatar, WotAuthorCue};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::routes::Route;
use crate::services::profile_search::ProfileSearchResult;
use crate::services::search::query_parser;
use crate::stores::ui::search_history;

fn is_direct_nav_query(q: &str) -> bool {
    !q.is_empty()
        && matches!(
            query_parser::detect_search_type(q),
            query_parser::SearchType::ProfileLookup { .. }
                | query_parser::SearchType::NoteLookup { .. }
                | query_parser::SearchType::AddressLookup { .. }
                | query_parser::SearchType::HexLookup { .. }
        )
}

#[component]
pub fn MobileSearchSlideout(show: bool, on_close: EventHandler<()>) -> Element {
    let mut query = use_signal(String::new);
    let mut show_dropdown = use_signal(|| true);
    let mut selected_index = use_signal(|| 0usize);
    let history_version = use_stale_guard();
    let enabled = use_signal(|| true);
    let participants = use_signal(Vec::<PublicKey>::new);
    let typeahead =
        use_profile_typeahead(query, enabled, participants, TypeaheadOptions::default());
    let navigator = navigator();

    let results = typeahead.results();
    let is_searching = typeahead.is_searching();

    use_effect(use_reactive(&show, move |is_open| {
        if !is_open {
            query.set(String::new());
            selected_index.set(0);
        } else {
            show_dropdown.set(true);
        }
    }));

    let handle_input = move |evt: DioxusEvent<FormData>| {
        let new_value = evt.value().clone();
        query.set(new_value);
        show_dropdown.set(true);
        selected_index.set(0);
    };

    let typeahead_for_keys = typeahead;
    let handle_keydown = {
        move |evt: DioxusEvent<KeyboardData>| {
            let key = evt.key();

            if key == Key::Escape {
                on_close.call(());
                return;
            }

            let q = query.read().clone();
            let live_results = typeahead_for_keys.results();
            let has_profiles = !live_results.is_empty();
            let is_empty_query = q.is_empty();
            let history_items = search_history::get_items();
            let is_bech32_lookup = is_direct_nav_query(&q);
            let extra_items = if is_empty_query {
                0
            } else {
                1 + usize::from(is_bech32_lookup)
            };
            let total_items = if is_empty_query {
                history_items.len()
            } else {
                live_results.len() + extra_items
            };

            if *show_dropdown.read() {
                match key {
                    Key::ArrowDown => {
                        evt.prevent_default();
                        let current = *selected_index.read();
                        let max = total_items.saturating_sub(1);
                        if current < max {
                            selected_index.set(current + 1);
                        }
                    }
                    Key::ArrowUp => {
                        evt.prevent_default();
                        let current = *selected_index.read();
                        if current > 0 {
                            selected_index.set(current - 1);
                        }
                    }
                    Key::Enter => {
                        evt.prevent_default();
                        let idx = *selected_index.read();
                        if is_empty_query {
                            if let Some(item) = history_items.get(idx) {
                                match item {
                                    search_history::RecentSearchItem::Query(hq) => {
                                        navigator.push(Route::Search { q: hq.clone() });
                                    }
                                    search_history::RecentSearchItem::Profile { pubkey, .. } => {
                                        navigator.push(Route::AddressViewer {
                                            address: crate::utils::nips::nip19_urls::profile_route_id(
                                                pubkey,
                                            ),
                                        });
                                    }
                                }
                                on_close.call(());
                            }
                        } else if is_bech32_lookup && idx == 1 {
                            if matches!(
                                query_parser::detect_search_type(&q),
                                query_parser::SearchType::HexLookup { .. }
                            ) {
                                navigator.push(Route::Search { q });
                            } else {
                                navigator.push(Route::Nip19Handler { identifier: q });
                            }
                            on_close.call(());
                        } else if idx < extra_items {
                            search_history::add_query(q.clone());
                            navigator.push(Route::Search { q });
                            on_close.call(());
                        } else if has_profiles {
                            let profile_idx = idx - extra_items;
                            if let Some(profile) = live_results.get(profile_idx) {
                                let pubkey_hex = profile.pubkey.to_hex();
                                search_history::add_profile(
                                    pubkey_hex.clone(),
                                    profile.get_display_name(),
                                );
                                navigator.push(Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(
                                        &pubkey_hex,
                                    ),
                                });
                                on_close.call(());
                            }
                        } else {
                            if is_bech32_lookup {
                                navigator.push(Route::Nip19Handler { identifier: q });
                            } else {
                                search_history::add_query(q.clone());
                                navigator.push(Route::Search { q });
                            }
                            on_close.call(());
                        }
                    }
                    _ => {}
                }
            } else if key == Key::Enter {
                evt.prevent_default();
                if !q.is_empty() {
                    search_history::add_query(q.clone());
                    navigator.push(Route::Search { q });
                    on_close.call(());
                }
            }
        }
    };

    if !show {
        return rsx! {};
    }

    let has_query = !query.read().is_empty();

    rsx! {
        Sheet {
            open: true,
            class: "lg:hidden",
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Top,
                class: "bg-background/95 backdrop-blur-xl shadow-2xl lg:hidden pt-safe-top p-0 border-b border-border/80".to_string(),
                style: "gap: 0;",
                aria_label: "Search",

                div {
                    onkeydown: handle_keydown,
                    div { class: "flex items-center gap-2.5 px-3.5 py-3 border-b border-border/70",
                        div { class: "flex-1 relative",
                            div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                                SearchIcon { class: "w-4 h-4".to_string() }
                            }
                            input {
                                r#type: "text",
                                placeholder: "Search posts, tags, or people…",
                                value: "{query}",
                                class: "w-full pl-9 pr-9 py-2.5 bg-muted/70 border border-border/80 rounded-full text-base text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:border-blue-500/50 transition",
                                autofocus: true,
                                oninput: handle_input,
                                onkeydown: handle_keydown,
                            }
                            if has_query {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        query.set(String::new());
                                        selected_index.set(0);
                                    },
                                    XIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }

                        button {
                            r#type: "button",
                            class: "p-2 hover:bg-accent rounded-full text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            aria_label: "Close search",
                            XIcon { class: "w-5 h-5".to_string() }
                        }
                    }

                    if *show_dropdown.read() {
                        div { class: "max-h-[60vh] overflow-y-auto scrollbar-styled",
                            {render_mobile_results(
                                &results,
                                *selected_index.read(),
                                is_searching,
                                query,
                                on_close,
                                history_version,
                            )}
                        }
                    }
                }
            }
        }
    }
}

fn render_mobile_results(
    results: &[ProfileSearchResult],
    selected_index: usize,
    is_searching: bool,
    mut query: Signal<String>,
    on_close: EventHandler<()>,
    history_version: StaleGuard,
) -> Element {
    let navigator = navigator();
    let q = query.read().clone();
    let _history_version = history_version.track();
    let is_empty = q.is_empty();
    let history_items = search_history::get_items();
    let has_history = !history_items.is_empty();
    let direct_nav = is_direct_nav_query(&q);
    let extra_items = 1 + usize::from(direct_nav);

    rsx! {
        if is_empty {
            if has_history {
                div { class: "px-4 py-2.5 flex items-center justify-between",
                    span { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                        "Recent"
                    }
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            search_history::clear_all();
                            history_version.bump();
                        },
                        "Clear all"
                    }
                }
                for (i, item) in history_items.iter().enumerate() {
                    {
                        let item_clone = item.clone();
                        let is_selected = i == selected_index;
                        rsx! {
                            div {
                                key: "history-{i}",
                                class: if is_selected {
                                    "w-full px-4 py-3 flex items-center gap-3 bg-accent/80 transition text-left"
                                } else {
                                    "w-full px-4 py-3 flex items-center gap-3 hover:bg-accent/50 transition text-left"
                                },
                                button {
                                    r#type: "button",
                                    class: "flex-1 min-w-0 flex items-center gap-3 cursor-pointer text-left",
                                    onclick: move |_| {
                                        match &item_clone {
                                            search_history::RecentSearchItem::Query(q) => {
                                                navigator.push(Route::Search { q: q.clone() });
                                            }
                                            search_history::RecentSearchItem::Profile { pubkey, .. } => {
                                                navigator.push(Route::AddressViewer {
                                                    address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                                                });
                                            }
                                        }
                                        query.set(String::new());
                                        on_close.call(());
                                    },
                                    match &item {
                                        search_history::RecentSearchItem::Query(q) => rsx! {
                                            SearchIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                            span { class: "text-sm text-foreground truncate", "{q}" }
                                        },
                                        search_history::RecentSearchItem::Profile { display_name, .. } => rsx! {
                                            UserIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                            span { class: "text-sm text-foreground truncate", "{display_name}" }
                                        },
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "shrink-0 p-1.5 rounded-full text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                    aria_label: "Remove from history",
                                    title: "Remove",
                                    onclick: move |evt: dioxus::prelude::Event<MouseData>| {
                                        evt.stop_propagation();
                                        search_history::remove_item(i);
                                        history_version.bump();
                                    },
                                    XIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "px-4 py-6 text-sm text-muted-foreground text-center",
                    "Type to search posts, hashtags, or people"
                }
            }
        } else {
            if !q.is_empty() {
                {
                    let is_selected = 0 == selected_index;
                    let q_for_click = q.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            class: if is_selected {
                                "w-full px-4 py-3 flex items-center gap-3 bg-accent/80 cursor-pointer transition text-left"
                            } else {
                                "w-full px-4 py-3 flex items-center gap-3 hover:bg-accent/50 cursor-pointer transition text-left"
                            },
                            onclick: move |_| {
                                search_history::add_query(q_for_click.clone());
                                navigator.push(Route::Search { q: q_for_click.clone() });
                                query.set(String::new());
                                on_close.call(());
                            },
                            SearchIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            span { class: "text-sm text-foreground truncate",
                                "Search posts for \"{q}\""
                            }
                        }
                    }
                }
            }
            if direct_nav {
                {
                    let is_selected = 1 == selected_index;
                    let q_for_click = q.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            class: if is_selected {
                                "w-full px-4 py-3 flex items-center gap-3 bg-accent/80 cursor-pointer transition text-left"
                            } else {
                                "w-full px-4 py-3 flex items-center gap-3 hover:bg-accent/50 cursor-pointer transition text-left"
                            },
                            onclick: move |_| {
                                if matches!(
                                    query_parser::detect_search_type(&q_for_click),
                                    query_parser::SearchType::HexLookup { .. }
                                ) {
                                    navigator.push(Route::Search {
                                        q: q_for_click.clone(),
                                    });
                                } else {
                                    navigator.push(Route::Nip19Handler {
                                        identifier: q_for_click.clone(),
                                    });
                                }
                                query.set(String::new());
                                on_close.call(());
                            },
                            ExternalLinkIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            span { class: "text-sm text-blue-600 dark:text-blue-400 font-medium truncate",
                                "Go to {q}"
                            }
                        }
                    }
                }
            }
            if is_searching {
                div { class: "px-4 py-4 text-sm text-muted-foreground flex items-center justify-center gap-2",
                    span { class: "inline-block w-4 h-4 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                    "Searching people…"
                }
            }
            for (index, profile) in results.iter().enumerate() {
                {
                    let profile_clone = profile.clone();
                    let pubkey_hex = profile.pubkey.to_hex();
                    let display_name = profile.get_display_name();
                    let is_selected = index + extra_items == selected_index;

                    rsx! {
                        button {
                            key: "{pubkey_hex}",
                            r#type: "button",
                            class: if is_selected {
                                "w-full px-4 py-3 flex items-center gap-3 bg-accent/80 cursor-pointer transition text-left"
                            } else {
                                "w-full px-4 py-3 flex items-center gap-3 hover:bg-accent/50 cursor-pointer transition text-left"
                            },
                            onmousedown: move |evt| {
                                evt.prevent_default();
                                let pk_hex = profile_clone.pubkey.to_hex();
                                search_history::add_profile(
                                    pk_hex.clone(),
                                    profile_clone.get_display_name(),
                                );
                                navigator.push(Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&pk_hex),
                                });
                                query.set(String::new());
                                on_close.call(());
                            },
                            UserAvatar {
                                picture: profile.picture.clone(),
                                name: display_name.clone(),
                                class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(pubkey_hex.clone()),
                            }
                            div { class: "flex-1 text-left min-w-0",
                                div { class: "font-semibold text-sm text-foreground flex items-center gap-1.5 min-w-0",
                                    span { class: "truncate", "{display_name}" }
                                    WotAuthorCue { author_pubkey: pubkey_hex.clone() }
                                }
                                if let Some(username) = profile.get_username().filter(|u| u != &display_name) {
                                    div { class: "text-xs text-muted-foreground truncate",
                                        "@{username}"
                                    }
                                }
                            }
                            if profile.is_contact {
                                span { class: "shrink-0 text-[11px] font-medium px-2 py-0.5 bg-blue-500/12 text-blue-600 dark:text-blue-400 rounded-full",
                                    "Following"
                                }
                            }
                        }
                    }
                }
            }
            if !is_searching && results.is_empty() && !q.is_empty() {
                div { class: "px-4 py-4 text-sm text-muted-foreground text-center",
                    "No profiles found. Press Enter to search all content."
                }
            }
        }
    }
}
