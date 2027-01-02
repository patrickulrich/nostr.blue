use super::*;
use crate::stores::back_navigation::{
    self, CreateLauncherAnchor, ALL_APPS_OPEN, CREATE_LAUNCHER_PHASE, MOBILE_SIDEBAR_OPEN,
};
use crate::stores::create_menu_store::{
    resolve_effective_menu, CREATE_MENU_PREFS, KEYSTONE_SLOT_INDEX,
};

/// Compact reactive avatar for the signed-in user (falls back to a neutral
/// nostr.blue glyph when logged out).
#[component]
pub(crate) fn CurrentUserAvatar(
    #[props(default = "w-8 h-8 rounded-full".to_string())] class: String,
) -> Element {
    let auth = crate::stores::auth_store::AUTH_STATE.read();
    if let Some(ref pubkey) = auth.pubkey {
        let profile = crate::stores::profiles::get_profile_tracked(pubkey);
        let roster_preview = crate::stores::account_roster::cached_account_preview(pubkey);
        let picture = profile
            .as_ref()
            .and_then(|p| p.picture.as_ref().filter(|s| !s.trim().is_empty()).cloned())
            .or_else(|| roster_preview.as_ref().and_then(|r| r.picture.clone()));
        let name = profile
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .or_else(|| roster_preview.as_ref().and_then(|r| r.display_name.clone()))
            .unwrap_or_else(|| crate::utils::format::format_npub_short(pubkey));
        rsx! {
            crate::components::UserAvatar {
                picture,
                name,
                class,
                disc_class: "bg-blue-500/20 text-blue-500 font-bold text-xs".to_string(),
                alt: "Account avatar".to_string(),
                author_pubkey: Some(pubkey.clone()),
            }
        }
    } else {
        rsx! {
            span {
                class: "{class} bg-blue-500/15 text-blue-500 font-bold text-xs flex items-center justify-center shrink-0",
                "N"
            }
        }
    }
}

/// Resolve display name + optional secondary handle for the signed-in account
/// footer and mobile drawer.
///
/// Priority: live `PROFILE_REGISTRY` -> persisted frame-0 `account_roster`
/// preview -> truncated `npub1…` (never raw hex, never duplicating the same
/// truncated key across both lines).
pub(super) fn current_account_labels(pubkey: &str) -> (String, Option<String>) {
    let profile = crate::stores::profiles::get_profile_tracked(pubkey);
    let roster_preview = crate::stores::account_roster::cached_account_preview(pubkey);
    let short_npub = crate::utils::format::format_npub_short(pubkey);

    let live_name = profile
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .or_else(|| roster_preview.as_ref().and_then(|r| r.display_name.clone()));

    let live_nip05 = profile
        .as_ref()
        .and_then(|p| p.nip05.as_ref().filter(|s| !s.trim().is_empty()).cloned())
        .or_else(|| roster_preview.as_ref().and_then(|r| r.nip05.clone()))
        .map(|n| crate::utils::format::format_nip05_display(&n));

    let live_handle = profile
        .as_ref()
        .and_then(|p| p.name.as_ref().filter(|s| !s.trim().is_empty()).cloned())
        .map(|h| format!("@{h}"));

    match live_name {
        Some(display) => {
            let secondary = live_nip05
                .or_else(|| {
                    live_handle.filter(|h| !h.trim_start_matches('@').eq_ignore_ascii_case(&display))
                })
                .unwrap_or(short_npub);
            (display, Some(secondary))
        }
        None => (short_npub, live_nip05),
    }
}

/// Tier 2 tablet navigation rail (`640px..1024px`): compact icon-only column
/// with All-Apps launcher, rightward double-arc `+`, and account avatar footer.
#[component]
pub(super) fn CompactNavRail() -> Element {
    use crate::stores::{
        auth_store, notifications as notif_store, sidebar_store::SidebarItem,
    };

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });
    let all_apps_open = *ALL_APPS_OPEN.read();
    let launcher_open = CREATE_LAUNCHER_PHASE.read().is_open();

    rsx! {
        button {
            r#type: "button",
            title: "Home",
            aria_label: "Home",
            class: "w-10 h-10 bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 rounded-full flex items-center justify-center text-white font-bold text-base shadow-sm shadow-blue-500/25 transition cursor-pointer",
            onclick: move |_| {
                if is_home {
                    back_navigation::request_home_scroll_top();
                } else {
                    navigator.push(Route::Home { list: String::new() });
                }
            },
            "N"
        }
        button {
            r#type: "button",
            title: "Home",
            aria_label: "Home",
            class: if is_home {
                "p-2.5 rounded-xl bg-blue-600/15 text-blue-700 dark:text-blue-400 transition cursor-pointer"
            } else {
                "p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer"
            },
            onclick: move |_| {
                back_navigation::close_create_launcher();
                if is_home {
                    back_navigation::request_home_scroll_top();
                } else {
                    navigator.push(Route::Home { list: String::new() });
                }
            },
            {render_sidebar_icon(&SidebarItem::Home, "w-5 h-5")}
        }
        button {
            r#type: "button",
            title: "Search",
            aria_label: "Search",
            class: "p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer",
            onclick: move |_| mobile_search_open.set(true),
            crate::components::icons::SearchIcon { class: "w-5 h-5".to_string() }
        }
        Link {
            to: Route::Explore { dvm: None },
            title: "Explore",
            aria_label: "Explore",
            class: if matches!(current_route, Route::Explore { .. }) {
                "p-2.5 rounded-xl bg-blue-600/15 text-blue-700 dark:text-blue-400 transition"
            } else {
                "p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition"
            },
            {render_sidebar_icon(&SidebarItem::Explore, "w-5 h-5")}
        }
        if auth.is_authenticated {
            Link {
                to: Route::Notifications {},
                title: "Notifications",
                aria_label: "Notifications",
                class: if matches!(current_route, Route::Notifications {}) {
                    "relative p-2.5 rounded-xl bg-blue-600/15 text-blue-700 dark:text-blue-400 transition"
                } else {
                    "relative p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Notifications, "w-5 h-5")}
                if *notif_count.read() > 0 {
                    span { class: "absolute top-1 right-1 min-w-[16px] h-[16px] px-1 rounded-full bg-red-600 text-white text-[10px] font-bold flex items-center justify-center",
                        {
                            let c = *notif_count.read();
                            if c > 99 { "99+".to_string() } else { c.to_string() }
                        }
                    }
                }
            }
            Link {
                to: Route::DMs {},
                title: "Messages",
                aria_label: "Messages",
                class: if matches!(current_route, Route::DMs {}) {
                    "relative p-2.5 rounded-xl bg-blue-600/15 text-blue-700 dark:text-blue-400 transition"
                } else {
                    "relative p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Messages, "w-5 h-5")}
                if *dm_unread.read() > 0 {
                    span { class: "absolute top-1 right-1 min-w-[16px] h-[16px] px-1 rounded-full bg-blue-600 text-white text-[10px] font-bold flex items-center justify-center",
                        {
                            let c = *dm_unread.read();
                            if c > 99 { "99+".to_string() } else { c.to_string() }
                        }
                    }
                }
            }
        }
        button {
            r#type: "button",
            title: "All Apps & Fast Pass",
            aria_label: "All Apps",
            aria_expanded: all_apps_open,
            class: if all_apps_open {
                "p-2.5 rounded-xl bg-blue-600/15 text-blue-700 dark:text-blue-400 transition cursor-pointer"
            } else {
                "p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer"
            },
            onclick: move |_| {
                back_navigation::close_create_launcher();
                let next = !*ALL_APPS_OPEN.peek();
                if next {
                    back_navigation::close_account_switcher();
                }
                *ALL_APPS_OPEN.write() = next;
            },
            crate::components::icons::GridIcon { class: "w-5 h-5".to_string() }
        }
        {
            let pinned_rail = crate::stores::nsite::NSITE_PREFS.read().pinned_sites.clone();
            if !pinned_rail.is_empty() {
                rsx! {
                    div { class: "w-7 h-px bg-border my-0.5" }
                    for pinned in pinned_rail.into_iter().take(4) {
                        {
                            let addr = pinned.address_key.clone();
                            let is_active_site = matches!(
                                &current_route,
                                Route::SiteBrowser { address } if address == &addr
                            );
                            rsx! {
                                Link {
                                    key: "rail-nsite-{pinned.address_key}",
                                    to: Route::SiteBrowser { address: addr },
                                    title: "{pinned.title}",
                                    aria_label: "{pinned.title}",
                                    class: if is_active_site {
                                        "p-0.5 rounded-full ring-2 ring-blue-500 transition"
                                    } else {
                                        "p-0.5 rounded-full hover:ring-2 hover:ring-border transition"
                                    },
                                    crate::components::nsite_card::NsiteIconOrb {
                                        site_key: pinned.site_key,
                                        title: pinned.title,
                                        is_napplet: nostrblue_protocol::nsite::is_napplet_kind(pinned.kind),
                                        offline_cached: pinned.offline_cached,
                                        size_class: "w-9 h-9".to_string(),
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                rsx! {}
            }
        }

        // Bottom anchored controls: Blue + trigger + Account / Settings
        div { class: "mt-auto flex flex-col items-center gap-3 pb-2",
            if auth.is_authenticated {
                button {
                    r#type: "button",
                    title: if launcher_open { "Close create menu" } else { "Create new post" },
                    aria_label: if launcher_open { "Close create menu" } else { "Create new post" },
                    aria_expanded: launcher_open,
                    class: format!(
                        "w-12 h-12 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white flex items-center justify-center shadow-lg shadow-blue-500/35 active:scale-95 transition-transform cursor-pointer relative z-[46] {}",
                        if launcher_open { "nb-create-trigger-open" } else { "" }
                    ),
                    onclick: move |e| {
                        e.stop_propagation();
                        back_navigation::toggle_create_launcher(CreateLauncherAnchor::TabletRail);
                    },
                    span { class: "nb-create-plus-icon flex items-center justify-center",
                        crate::components::icons::PlusIcon { class: "w-6 h-6".to_string() }
                    }
                }
            }
            if auth.pubkey.is_some() {
                {
                    let switcher_open = *back_navigation::ACCOUNT_SWITCHER_OPEN.read();
                    rsx! {
                        button {
                            r#type: "button",
                            title: "Switch account",
                            aria_label: "Switch account",
                            aria_expanded: switcher_open,
                            class: if switcher_open {
                                "rounded-full ring-2 ring-blue-500 transition cursor-pointer"
                            } else {
                                "rounded-full hover:ring-2 hover:ring-blue-500/40 transition cursor-pointer"
                            },
                            onclick: move |e| {
                                e.stop_propagation();
                                back_navigation::toggle_account_switcher();
                            },
                            CurrentUserAvatar { class: "w-9 h-9 rounded-full".to_string() }
                        }
                    }
                }
            } else {
                {
                    let roster_count = crate::stores::account_roster::load_roster().len();
                    let switcher_open = *back_navigation::ACCOUNT_SWITCHER_OPEN.read();
                    rsx! {
                        if roster_count > 0 {
                            button {
                                r#type: "button",
                                title: "Saved accounts",
                                aria_label: "Saved accounts",
                                aria_expanded: switcher_open,
                                class: "relative p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    back_navigation::toggle_account_switcher();
                                },
                                crate::components::icons::UsersIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        Link {
                            to: Route::Settings {},
                            title: "Settings",
                            aria_label: "Settings",
                            class: "p-2.5 rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition",
                            crate::components::icons::SettingsIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
            }
        }
    }
}

/// Tier 3 phone bottom navigation bar (`< 640px`): thumb-friendly 5-slot bar
/// with an elevated nostr.blue `+` middle button opening the raised 4 + 3 arc.
/// Docks cleanly above the true-bottom `PersistentMusicPlayer` when playing.
#[component]
pub(super) fn MobileBottomBar(music_bar_active: bool) -> Element {
    use crate::stores::{
        auth_store, notifications as notif_store, sidebar_store::SidebarItem,
    };

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });
    let launcher_open = CREATE_LAUNCHER_PHASE.read().is_open();
    // Scope-owned callback shared across all bottom-bar `Link`s so an `if / else`
    // branch swap never transitions `LinkProps.onclick` from `None` to an
    // ephemeral `PropsWithOwner`-backed closure (dioxus-core 0.7.10 panic at
    // `events.rs:556`).
    let close_launcher = use_callback(move |_: MouseEvent| {
        back_navigation::close_create_launcher();
    });
    let safe_pad = if music_bar_active {
        ""
    } else {
        "pb-safe-bottom"
    };

    rsx! {
        nav {
            aria_label: "Mobile bottom navigation",
            class: "fixed inset-x-0 z-[46] sm:hidden bg-background/95 backdrop-blur-md border-t border-border transition-all duration-200 {safe_pad}",
            style: "bottom: var(--mobile-nav-bottom-offset, 0px);",
            div { class: "grid grid-cols-5 items-center h-14 max-w-lg mx-auto px-1",
                button {
                    r#type: "button",
                    aria_label: "Home",
                    class: if is_home {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-blue-500 font-semibold cursor-pointer"
                    } else {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground cursor-pointer"
                    },
                    onclick: move |_| {
                        back_navigation::close_create_launcher();
                        if is_home {
                            back_navigation::request_home_scroll_top();
                        } else {
                            navigator.push(Route::Home { list: String::new() });
                        }
                    },
                    {render_sidebar_icon(&SidebarItem::Home, "w-6 h-6")}
                }
                button {
                    r#type: "button",
                    aria_label: "Search",
                    class: "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground cursor-pointer",
                    onclick: move |_| {
                        back_navigation::close_create_launcher();
                        mobile_search_open.set(true);
                    },
                    crate::components::icons::SearchIcon { class: "w-6 h-6".to_string() }
                }
                if auth.is_authenticated {
                    div { class: "flex items-center justify-center",
                        button {
                            r#type: "button",
                            aria_label: if launcher_open { "Close create menu" } else { "Create new post" },
                            aria_expanded: launcher_open,
                            class: format!(
                                "-mt-4 w-12 h-12 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white shadow-lg shadow-blue-500/40 ring-4 ring-background flex items-center justify-center cursor-pointer active:scale-95 transition-transform {}",
                                if launcher_open { "nb-create-trigger-open" } else { "" }
                            ),
                            onclick: move |e| {
                                e.stop_propagation();
                                back_navigation::toggle_create_launcher(
                                    CreateLauncherAnchor::PhoneCenter,
                                );
                            },
                            span { class: "nb-create-plus-icon flex items-center justify-center",
                                crate::components::icons::PlusIcon { class: "w-6 h-6".to_string() }
                            }
                        }
                    }
                } else {
                    Link {
                        to: Route::Explore { dvm: None },
                        aria_label: "Explore",
                        onclick: close_launcher,
                        class: if matches!(current_route, Route::Explore { .. }) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-blue-500"
                        } else {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Explore, "w-6 h-6")}
                    }
                }
                Link {
                    to: Route::Notifications {},
                    aria_label: "Notifications",
                    onclick: close_launcher,
                    class: if matches!(current_route, Route::Notifications {}) {
                        "relative flex flex-col items-center justify-center gap-0.5 py-1 text-blue-500"
                    } else {
                        "relative flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                    },
                    {render_sidebar_icon(&SidebarItem::Notifications, "w-6 h-6")}
                    if *notif_count.read() > 0 {
                        span { class: "absolute top-1 right-3 min-w-[16px] h-[16px] px-1 rounded-full bg-red-500 text-white text-[10px] font-bold flex items-center justify-center",
                            {
                                let c = *notif_count.read();
                                if c > 99 { "99+".to_string() } else { c.to_string() }
                            }
                        }
                    }
                }
                if auth.is_authenticated {
                    Link {
                        to: Route::DMs {},
                        aria_label: "Messages",
                        onclick: close_launcher,
                        class: if matches!(current_route, Route::DMs {}) {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-blue-700 dark:text-blue-400"
                        } else {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Messages, "w-6 h-6")}
                        if *dm_unread.read() > 0 {
                            span { class: "absolute top-1 right-3 min-w-[16px] h-[16px] px-1 rounded-full bg-blue-600 text-white text-[10px] font-bold flex items-center justify-center",
                                {
                                    let c = *dm_unread.read();
                                    if c > 99 { "99+".to_string() } else { c.to_string() }
                                }
                            }
                        }
                    }
                } else {
                    Link {
                        to: Route::Settings {},
                        aria_label: "Settings",
                        onclick: close_launcher,
                        class: if matches!(current_route, Route::Settings {}) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-blue-500"
                        } else {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Settings, "w-6 h-6")}
                    }
                }
            }
        }
    }
}

/// Desktop pinned primary navigation rail (`>= 1024px`).
///
/// Displays the brand header, the user's pinned destinations with theme-tinted
/// active pills, and a single `All Apps` trigger that opens the frosted
/// Fast Pass + categorized app directory popover.
#[component]
pub(super) fn SidebarNav() -> Element {
    use crate::stores::{
        auth_store, notifications as notif_store,
        sidebar_store::{self, SidebarItem},
    };

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let marmot_unread =
        use_memo(|| crate::stores::social::unified_messages::total_marmot_badge_count() as usize);
    let navigator = navigator();
    let current_route = use_route::<Route>();
    let sidebar_items = sidebar_store::SIDEBAR_ITEMS.read();
    let sidebar_slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.read();
    let _sidebar_state = sidebar_store::SIDEBAR_STATE.read();
    let all_apps_open = *ALL_APPS_OPEN.read();

    // Filter out Profile & Settings from the main desktop rail when signed in
    // because they have dedicated slots in `SidebarFooter`.
    let sidebar_visible: Vec<SidebarItem> =
        sidebar_store::compute_visible_items(&sidebar_items, auth.is_authenticated)
            .into_iter()
            .filter(|item| {
                !auth.is_authenticated
                    || !matches!(item, SidebarItem::Profile | SidebarItem::Settings)
            })
            .collect();
    let mut pinned_items =
        sidebar_store::compute_page_items(&sidebar_visible, sidebar_slot_count, 0);
    // Guarantee `/dms` (`SidebarItem::Messages`) is always accessible on the
    // desktop sidebar whenever signed in, even if custom ordering pushed it
    // past `sidebar_slot_count` (`P0-9`).
    if auth.is_authenticated && !pinned_items.contains(&SidebarItem::Messages) {
        let insert_at = pinned_items.len().min(3);
        pinned_items.insert(insert_at, SidebarItem::Messages);
    }
    let total_app_count = sidebar_visible.len();

    let is_home_page = matches!(current_route, Route::Home { .. });
    let open_home = move |_| {
        *ALL_APPS_OPEN.write() = false;
        back_navigation::close_create_launcher();
        if is_home_page {
            back_navigation::request_home_scroll_top();
        } else {
            navigator.push(Route::Home { list: String::new() });
        }
    };

    rsx! {
        // Brand header + Publish queue indicator
        div { class: "px-3 pt-4 pb-3 flex items-center justify-between gap-2 shrink-0",
            button {
                r#type: "button",
                class: "flex items-center gap-2.5 hover:opacity-85 transition cursor-pointer",
                onclick: open_home,
                span { class: "w-9 h-9 bg-gradient-to-br from-blue-500 to-blue-600 rounded-full flex items-center justify-center text-white font-bold text-base shadow-sm shadow-blue-500/25 shrink-0",
                    "N"
                }
                span { class: "text-base font-bold tracking-tight text-foreground",
                    "nostr.blue"
                }
            }
            div { class: "flex items-center gap-1",
                crate::components::PublishQueueIndicator {}
            }
        }

        // Scrollable pinned links + single All Apps button
        nav { class: "px-3 flex-1 min-h-0 overflow-y-auto scrollbar-minimal space-y-0.5 pb-3",
            for item in pinned_items {
                {
                    match item {
                        SidebarItem::Home => rsx! {
                            button {
                                key: "{item:?}",
                                r#type: "button",
                                class: if is_home_page {
                                    "flex items-center justify-start gap-3 px-3 py-2 rounded-xl transition text-[15px] w-full cursor-pointer bg-blue-600/12 text-blue-700 dark:text-blue-400 font-semibold"
                                } else {
                                    "flex items-center justify-start gap-3 px-3 py-2 rounded-xl transition text-[15px] w-full cursor-pointer text-foreground/85 hover:bg-accent font-medium"
                                },
                                onclick: open_home,
                                span {
                                    class: if is_home_page { "text-blue-700 dark:text-blue-400 shrink-0" } else { "text-muted-foreground shrink-0" },
                                    {render_sidebar_icon(&SidebarItem::Home, "w-5 h-5")}
                                }
                                span { class: "truncate", "{SidebarItem::Home.label()}" }
                            }
                        },
                        SidebarItem::Notifications => rsx! {
                            div {
                                key: "{item:?}",
                                onclick: move |_| *ALL_APPS_OPEN.write() = false,
                                NavLink {
                                    to: Route::Notifications {},
                                    icon: render_sidebar_icon(&SidebarItem::Notifications, "w-5 h-5"),
                                    label: SidebarItem::Notifications.label(),
                                    badge: Some(*notif_count.read()),
                                    badge_class: "bg-red-600 text-white",
                                }
                            }
                        },
                        SidebarItem::Messages => {
                            let unread = *dm_unread.read();
                            rsx! {
                                div {
                                    key: "{item:?}",
                                    onclick: move |_| *ALL_APPS_OPEN.write() = false,
                                    NavLink {
                                        to: Route::DMs {},
                                        icon: render_sidebar_icon(&SidebarItem::Messages, "w-5 h-5"),
                                        label: SidebarItem::Messages.label(),
                                        badge: if unread > 0 { Some(unread) } else { None },
                                        badge_class: "bg-blue-600 text-white",
                                    }
                                }
                            }
                        }
                        SidebarItem::Marmot => {
                            let unread = *marmot_unread.read();
                            rsx! {
                                div {
                                    key: "{item:?}",
                                    onclick: move |_| *ALL_APPS_OPEN.write() = false,
                                    NavLink {
                                        to: Route::MarmotHome {},
                                        icon: render_sidebar_icon(&SidebarItem::Marmot, "w-5 h-5"),
                                        label: SidebarItem::Marmot.label(),
                                        badge: if unread > 0 { Some(unread) } else { None },
                                        badge_class: "bg-emerald-700 text-white",
                                    }
                                }
                            }
                        }
                        #[cfg(feature = "mostro")]
                        SidebarItem::Mostro => {
                            let unread = *nostrblue_core::lifecycle::MOSTRO_UNREAD_TOTAL.read();
                            if let Some(route) = item.as_route(auth.pubkey.as_deref()) {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| {
                                            *ALL_APPS_OPEN.write() = false;
                                        },
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&SidebarItem::Mostro, "w-5 h-5"),
                                            label: item.label(),
                                            badge: if unread > 0 { Some(unread) } else { None },
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        _ => {
                            if let Some(route) = item.as_route(auth.pubkey.as_deref()) {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| *ALL_APPS_OPEN.write() = false,
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&item, "w-5 h-5"),
                                            label: item.label(),
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                    }
                }
            }

            // Single All Apps & Fast Pass trigger (replaces multi-page More pagination)
            button {
                r#type: "button",
                aria_expanded: all_apps_open,
                class: if all_apps_open {
                    "flex items-center justify-start gap-3 px-3 py-2 rounded-xl transition text-[15px] w-full cursor-pointer bg-blue-600/12 text-blue-700 dark:text-blue-400 font-semibold"
                } else {
                    "flex items-center justify-start gap-3 px-3 py-2 rounded-xl transition text-[15px] w-full cursor-pointer text-muted-foreground hover:bg-accent hover:text-foreground font-medium"
                },
                onclick: move |e| {
                    e.stop_propagation();
                    back_navigation::close_create_launcher();
                    let next = !*ALL_APPS_OPEN.peek();
                    if next {
                        back_navigation::close_account_switcher();
                    }
                    *ALL_APPS_OPEN.write() = next;
                },
                crate::components::icons::GridIcon { class: "w-5 h-5 shrink-0".to_string() }
                span { "All Apps" }
                span { class: "ml-auto text-xs px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground font-medium",
                    "{total_app_count}"
                }
            }

            // Pinned NIP-5A Sites & NIP-5D Napplets
            {
                let pinned_desktop = crate::stores::nsite::NSITE_PREFS.read().pinned_sites.clone();
                if !pinned_desktop.is_empty() {
                    rsx! {
                        div { class: "pt-3 mt-2 border-t border-border/70 space-y-1",
                            div { class: "px-3 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                "Pinned Apps"
                            }
                            for pinned in pinned_desktop.into_iter().take(6) {
                                {
                                    let addr = pinned.address_key.clone();
                                    let is_active = matches!(
                                        &current_route,
                                        Route::SiteBrowser { address } if address == &addr
                                    );
                                    rsx! {
                                        Link {
                                            key: "sb-nsite-{pinned.address_key}",
                                            to: Route::SiteBrowser { address: addr },
                                            onclick: move |_| *ALL_APPS_OPEN.write() = false,
                                            class: if is_active {
                                                "flex items-center gap-2.5 px-3 py-1.5 rounded-xl bg-blue-600/12 text-blue-700 dark:text-blue-400 font-semibold text-sm transition"
                                            } else {
                                                "flex items-center gap-2.5 px-3 py-1.5 rounded-xl text-foreground/85 hover:bg-accent font-medium text-sm transition"
                                            },
                                            crate::components::nsite_card::NsiteIconOrb {
                                                site_key: pinned.site_key,
                                                title: pinned.title.clone(),
                                                is_napplet: nostrblue_protocol::nsite::is_napplet_kind(pinned.kind),
                                                offline_cached: pinned.offline_cached,
                                                size_class: "w-6 h-6".to_string(),
                                            }
                                            span { class: "truncate flex-1", "{pinned.title}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
        }
    }
}

/// Sticky desktop sidebar footer holding the luminous nostr.blue `+ Create`
/// button (anchored cleanly outside the scroll container) and the compact
/// Profile / Settings pill.
#[component]
pub(super) fn SidebarFooter() -> Element {
    let auth = crate::stores::auth_store::AUTH_STATE.read();
    let current_route = use_route::<Route>();
    let launcher_open = CREATE_LAUNCHER_PHASE.read().is_open();
    let prefs = CREATE_MENU_PREFS.read().clone();
    let effective = resolve_effective_menu(&prefs, &current_route);
    let ctx_badge = effective
        .context_highlight
        .map(|a| a.label())
        .filter(|_| effective.keystone_swapped || effective.context_highlight.is_some());
    let _keystone = effective.primary[KEYSTONE_SLOT_INDEX];
    let close_all_apps = use_callback(move |_: MouseEvent| {
        *ALL_APPS_OPEN.write() = false;
        back_navigation::close_account_switcher();
    });

    rsx! {
        div { class: "p-3 border-t border-border space-y-2.5 shrink-0 bg-background",
            if auth.is_authenticated {
                button {
                    r#type: "button",
                    aria_label: if launcher_open { "Close create menu" } else { "Create new post" },
                    aria_expanded: launcher_open,
                    class: format!(
                        "w-full py-2.5 px-4 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white font-semibold text-sm shadow-lg shadow-blue-500/30 flex items-center justify-center gap-2 cursor-pointer active:scale-[0.98] transition-transform relative z-[46] {}",
                        if launcher_open { "nb-create-trigger-open" } else { "" }
                    ),
                    onclick: move |e| {
                        e.stop_propagation();
                        back_navigation::toggle_create_launcher(
                            CreateLauncherAnchor::DesktopSidebar,
                        );
                    },
                    span { class: "nb-create-plus-icon flex items-center justify-center",
                        crate::components::icons::PlusIcon { class: "w-5 h-5".to_string() }
                    }
                    span {
                        if launcher_open { "Close" } else { "Create" }
                    }
                    if !launcher_open {
                        if let Some(badge_label) = ctx_badge {
                            span { class: "text-xs px-2 py-0.5 rounded-full bg-white/20 font-medium",
                                "{badge_label}"
                            }
                        }
                    }
                }
            }

            if let Some(ref pubkey) = auth.pubkey {
                {
                    let (display, handle) = current_account_labels(pubkey);
                    let profile_route = Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                    };
                    let roster_count = crate::stores::account_roster::load_roster().len();
                    let switcher_open = *back_navigation::ACCOUNT_SWITCHER_OPEN.read();
                    rsx! {
                        div { class: "flex items-center justify-between gap-1 px-2 py-1.5 rounded-xl hover:bg-accent/60 transition",
                            Link {
                                to: profile_route,
                                onclick: close_all_apps,
                                class: "flex items-center gap-2.5 min-w-0 flex-1",
                                CurrentUserAvatar { class: "w-8 h-8 rounded-full shrink-0".to_string() }
                                div { class: "min-w-0",
                                    div { class: "text-xs font-semibold text-foreground truncate",
                                        "{display}"
                                    }
                                    if let Some(sub) = handle {
                                        div { class: "text-xs text-muted-foreground truncate",
                                            "{sub}"
                                        }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                title: "Switch account",
                                aria_label: "Switch account",
                                aria_expanded: switcher_open,
                                class: if switcher_open {
                                    "relative p-1.5 rounded-lg bg-accent text-foreground transition shrink-0 cursor-pointer"
                                } else {
                                    "relative p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-card transition shrink-0 cursor-pointer"
                                },
                                onclick: move |e| {
                                    e.stop_propagation();
                                    back_navigation::toggle_account_switcher();
                                },
                                crate::components::icons::ChevronDownIcon {
                                    class: if switcher_open {
                                        "w-4 h-4 transition-transform rotate-180".to_string()
                                    } else {
                                        "w-4 h-4 transition-transform".to_string()
                                    },
                                }
                                if roster_count > 1 {
                                    span { class: "absolute -top-1 -right-1 min-w-[15px] h-[15px] px-1 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center leading-none",
                                        "{roster_count}"
                                    }
                                }
                            }
                            Link {
                                to: Route::Settings {},
                                title: "Settings",
                                aria_label: "Settings",
                                onclick: close_all_apps,
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-card transition shrink-0",
                                crate::components::icons::SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            } else {
                {
                    let roster_count = crate::stores::account_roster::load_roster().len();
                    let switcher_open = *back_navigation::ACCOUNT_SWITCHER_OPEN.read();
                    rsx! {
                        div { class: "flex items-center justify-between gap-2",
                            Link {
                                to: Route::Welcome {},
                                onclick: close_all_apps,
                                class: "flex-1 py-2 px-3 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold text-center transition",
                                "Sign in"
                            }
                            if roster_count > 0 {
                                button {
                                    r#type: "button",
                                    title: "Saved accounts",
                                    aria_label: "Saved accounts",
                                    aria_expanded: switcher_open,
                                    class: "relative p-2 rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        back_navigation::toggle_account_switcher();
                                    },
                                    crate::components::icons::UsersIcon { class: "w-4 h-4".to_string() }
                                    span { class: "absolute -top-1 -right-1 min-w-[15px] h-[15px] px-1 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center leading-none",
                                        "{roster_count}"
                                    }
                                }
                            }
                            Link {
                                to: Route::Settings {},
                                title: "Settings",
                                aria_label: "Settings",
                                onclick: close_all_apps,
                                class: "p-2 rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                crate::components::icons::SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Mobile top-left avatar trigger that opens the slide-out App & Fast Pass drawer.
#[component]
pub(crate) fn MobileMenuAvatarTrigger() -> Element {
    rsx! {
        button {
            r#type: "button",
            aria_label: "Open menu and apps",
            class: "relative flex items-center justify-center rounded-full hover:ring-2 hover:ring-blue-500/40 transition cursor-pointer shrink-0",
            onclick: move |_| {
                back_navigation::close_create_launcher();
                *MOBILE_SIDEBAR_OPEN.write() = true;
            },
            CurrentUserAvatar { class: "w-8 h-8 rounded-full".to_string() }
        }
    }
}

#[cfg(test)]
mod account_label_tests {
    use super::*;

    #[test]
    fn current_account_labels_never_exposes_raw_hex_or_duplicates_fallback() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let pk = nostr::key::Keys::generate().public_key().to_hex();
        let (primary, secondary) = current_account_labels(&pk);
        assert!(primary.starts_with("npub1"), "expected npub1, got {primary}");
        assert!(!primary.contains(&pk[..8]));
        assert_eq!(secondary, None, "fallback should not duplicate pubkey on both lines");

        let meta = nostr::nips::nip01::Metadata::new()
            .display_name("Alice")
            .nip05("_@alice.example");
        crate::stores::profiles::cache_profile(&pk, &meta, Some(1_700_000_000));
        let (primary2, secondary2) = current_account_labels(&pk);
        assert_eq!(primary2, "Alice");
        assert_eq!(secondary2.as_deref(), Some("alice.example"));
        crate::stores::profiles::evict_profile(&pk);
    }
}
