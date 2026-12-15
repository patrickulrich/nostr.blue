use super::*;

/// Tier 2 tablet navigation rail (`640px..1024px`): compact icon-only column
/// preserving fast access to core destinations + full drawer overflow.
#[component]
pub(super) fn CompactNavRail() -> Element {
    use crate::stores::{auth_store, back_navigation, notifications as notif_store, sidebar_store::SidebarItem};

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });

    rsx! {
        button {
            r#type: "button",
            title: "Home",
            aria_label: "Home",
            class: "w-11 h-11 bg-blue-500 hover:bg-blue-600 rounded-full flex items-center justify-center text-white font-bold text-lg transition cursor-pointer",
            onclick: move |_| {
                if is_home {
                    spawn(async move {
                        crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                    });
                } else {
                    navigator.push(Route::Home { list: String::new() });
                }
            },
            "N"
        }
        Link {
            to: Route::Home { list: String::new() },
            title: "Home",
            aria_label: "Home",
            class: if is_home {
                "p-3 rounded-full bg-accent text-foreground transition"
            } else {
                "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
            },
            {render_sidebar_icon(&SidebarItem::Home, "w-6 h-6")}
        }
        button {
            r#type: "button",
            title: "Search",
            aria_label: "Search",
            class: "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
            onclick: move |_| mobile_search_open.set(true),
            crate::components::icons::SearchIcon { class: "w-6 h-6".to_string() }
        }
        Link {
            to: Route::Explore {},
            title: "Explore",
            aria_label: "Explore",
            class: if matches!(current_route, Route::Explore {}) {
                "p-3 rounded-full bg-accent text-foreground transition"
            } else {
                "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
            },
            {render_sidebar_icon(&SidebarItem::Explore, "w-6 h-6")}
        }
        if auth.is_authenticated {
            Link {
                to: Route::Notifications {},
                title: "Notifications",
                aria_label: "Notifications",
                class: if matches!(current_route, Route::Notifications {}) {
                    "relative p-3 rounded-full bg-accent text-foreground transition"
                } else {
                    "relative p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Notifications, "w-6 h-6")}
                if *notif_count.read() > 0 {
                    span { class: "absolute top-1.5 right-1.5 min-w-[18px] h-[18px] px-1 rounded-full bg-red-500 text-white text-[10px] font-bold flex items-center justify-center",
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
                    "relative p-3 rounded-full bg-accent text-foreground transition"
                } else {
                    "relative p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Messages, "w-6 h-6")}
                if *dm_unread.read() > 0 {
                    span { class: "absolute top-1.5 right-1.5 min-w-[18px] h-[18px] px-1 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
                        {
                            let c = *dm_unread.read();
                            if c > 99 { "99+".to_string() } else { c.to_string() }
                        }
                    }
                }
            }
            if let Some(ref pubkey) = auth.pubkey {
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                    },
                    title: "Profile",
                    aria_label: "Profile",
                    class: "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
                    {render_sidebar_icon(&SidebarItem::Profile, "w-6 h-6")}
                }
            }
            Link {
                to: Route::NoteNew { quote: None },
                title: "New Post",
                aria_label: "New Post",
                class: "mt-2 w-12 h-12 rounded-full bg-blue-500 hover:bg-blue-600 text-white flex items-center justify-center shadow transition",
                crate::components::icons::PenSquareIcon { class: "w-5 h-5" }
            }
        }
        button {
            r#type: "button",
            title: "All navigation",
            aria_label: "Open navigation menu",
            class: "mt-auto p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
            onclick: move |_| sidebar_open.set(true),
            "☰"
        }
    }
}

/// Tier 3 phone bottom navigation bar (`< 640px`): thumb-friendly 5-slot bar.
#[component]
pub(super) fn MobileBottomBar() -> Element {
    use crate::stores::{auth_store, back_navigation, notifications as notif_store, sidebar_store::SidebarItem};

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });

    rsx! {
        nav {
            aria_label: "Mobile bottom navigation",
            class: "fixed bottom-0 inset-x-0 z-40 sm:hidden bg-background/95 backdrop-blur-md border-t border-border pb-safe-bottom",
            div { class: "grid grid-cols-5 items-center h-14 max-w-lg mx-auto px-1",
                button {
                    r#type: "button",
                    aria_label: "Home",
                    class: if is_home {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-primary font-semibold"
                    } else {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                    },
                    onclick: move |_| {
                        if is_home {
                            spawn(async move {
                                crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                            });
                        } else {
                            navigator.push(Route::Home { list: String::new() });
                        }
                    },
                    {render_sidebar_icon(&SidebarItem::Home, "w-6 h-6")}
                }
                button {
                    r#type: "button",
                    aria_label: "Search",
                    class: "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground",
                    onclick: move |_| mobile_search_open.set(true),
                    crate::components::icons::SearchIcon { class: "w-6 h-6".to_string() }
                }
                if auth.is_authenticated {
                    Link {
                        to: Route::NoteNew { quote: None },
                        aria_label: "New Post",
                        class: "flex items-center justify-center",
                        span { class: "w-10 h-10 rounded-full bg-blue-500 text-white flex items-center justify-center shadow",
                            crate::components::icons::PenSquareIcon { class: "w-5 h-5" }
                        }
                    }
                } else {
                    Link {
                        to: Route::Explore {},
                        aria_label: "Explore",
                        class: if matches!(current_route, Route::Explore {}) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                        } else {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Explore, "w-6 h-6")}
                    }
                }
                Link {
                    to: Route::Notifications {},
                    aria_label: "Notifications",
                    class: if matches!(current_route, Route::Notifications {}) {
                        "relative flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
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
                        class: if matches!(current_route, Route::DMs {}) {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                        } else {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Messages, "w-6 h-6")}
                        if *dm_unread.read() > 0 {
                            span { class: "absolute top-1 right-3 min-w-[16px] h-[16px] px-1 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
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
                        class: if matches!(current_route, Route::Settings {}) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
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

/// The sidebar's list of items, a page at a time: the logo or the back
/// button, the page's items, then "More" and "Edit Sidebar". The desktop
/// sidebar and the mobile drawer show the same list; `mobile` is what
/// differs between them — choosing a place closes the drawer, and its first
/// page carries a close button and the app's name.
#[component]
pub(super) fn SidebarNav(mobile: bool) -> Element {
    use crate::stores::{
        auth_store, back_navigation, notifications as notif_store,
        sidebar_store::{self, SidebarItem},
    };

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let navigator = navigator();
    let current_route = use_route::<Route>();
    let sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let sidebar_items = sidebar_store::SIDEBAR_ITEMS.read();
    let sidebar_slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.read();
    let _sidebar_state = sidebar_store::SIDEBAR_STATE.read();
    let sidebar_visible =
        sidebar_store::compute_visible_items(&sidebar_items, auth.is_authenticated);
    let sidebar_total_pages =
        sidebar_store::compute_total_pages(sidebar_visible.len(), sidebar_slot_count);
    let current_page = (*sidebar_page.read()).min(sidebar_total_pages.saturating_sub(1));
    let is_last_page = current_page >= sidebar_total_pages.saturating_sub(1);
    let has_more = sidebar_total_pages > 1 && !is_last_page;
    let page_items =
        sidebar_store::compute_page_items(&sidebar_visible, sidebar_slot_count, current_page);

    // Each handler writes the page through its own copy of the signal, so
    // they are plain `Fn` closures and can all share `choose`.
    // Choosing a place: the list returns to its first page, and on a phone
    // the drawer closes.
    let choose = move || {
        let mut page = sidebar_page;
        if mobile {
            let mut open = sidebar_open;
            open.set(false);
        }
        page.set(0);
    };
    // The logo, and Home: back to the top of the feed, or to the feed.
    let is_home_page = matches!(current_route, Route::Home { .. });
    let home_font_weight = if is_home_page { "font-bold" } else { "" };
    let open_home = move |_| {
        choose();
        if is_home_page {
            spawn(async move {
                crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
            });
        } else {
            navigator.push(Route::Home { list: String::new() });
        }
    };
    let edit_sidebar = move |e: MouseEvent| {
        e.stop_propagation();
        choose();
        let mut customizer = sidebar_customizer_open;
        customizer.set(true);
    };
    let go_back = move |e: MouseEvent| {
        e.stop_propagation();
        let mut page = sidebar_page;
        let prev = page.read().saturating_sub(1);
        page.set(prev);
    };
    let more = move |e: MouseEvent| {
        e.stop_propagation();
        let mut page = sidebar_page;
        let next = *page.read() + 1;
        page.set(next);
    };
    // What differs in the look: the drawer's logo is smaller and named, its
    // list has more air.
    let (logo_space, logo_size, list_gap) = if mobile {
        ("mb-8", "w-10 h-10", "gap-2")
    } else {
        ("mb-6", "w-12 h-12", "gap-1")
    };

    rsx! {
        if current_page == 0 {
            if mobile {
                button {
                    class: "mb-4 p-2 rounded-lg hover:bg-accent",
                    onclick: move |_| choose(),
                    "✕ Close"
                }
            }
            div {
                class: "flex items-center gap-2 hover:opacity-80 transition {logo_space} cursor-pointer",
                onclick: open_home,
                div {
                    class: "{logo_size} bg-blue-500 hover:bg-blue-600 rounded-full flex items-center justify-center text-white font-bold text-xl transition",
                    "N"
                }
                if mobile {
                    span { class: "text-2xl font-bold text-foreground", "nostr.blue" }
                }
            }
        } else {
            button {
                class: "flex items-center gap-2 mb-4 p-2 rounded-lg hover:bg-accent transition cursor-pointer",
                onclick: go_back,
                "← Back"
            }
        }
        nav { class: "flex flex-col {list_gap}",
            for item in page_items {
                {
                    // Bug #8 fix: wire TRADE_UNREAD badge to the Mostro
                    // sidebar entry. Cleared on navigation to /mostro.
                    // B2: also include unread Mostro notifications
                    // (persisted notification history) in the badge.
                    // D5: also include unread chat messages.
                    match item {
                        SidebarItem::Home => rsx! {
                            div {
                                key: "{item:?}",
                                class: "flex items-center justify-start gap-4 px-4 py-2 rounded-full hover:bg-accent transition text-xl w-full cursor-pointer {home_font_weight}",
                                onclick: open_home,
                                {render_sidebar_icon(&SidebarItem::Home, "w-7 h-7")}
                                span { "{SidebarItem::Home.label()}" }
                            }
                        },
                        SidebarItem::Profile => {
                            if let Some(pubkey) = &auth.pubkey {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| choose(),
                                        NavLink {
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                                            },
                                            icon: render_sidebar_icon(&SidebarItem::Profile, "w-7 h-7"),
                                            label: SidebarItem::Profile.label(),
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        SidebarItem::Notifications => rsx! {
                            div {
                                key: "{item:?}",
                                onclick: move |_| choose(),
                                NavLink {
                                    to: Route::Notifications {},
                                    icon: render_sidebar_icon(&SidebarItem::Notifications, "w-7 h-7"),
                                    label: SidebarItem::Notifications.label(),
                                    badge: Some(*notif_count.read()),
                                }
                            }
                        },
                        SidebarItem::Messages => {
                            let unread = *dm_unread.read();
                            rsx! {
                                div {
                                    key: "{item:?}",
                                    onclick: move |_| choose(),
                                    NavLink {
                                        to: Route::DMs {},
                                        icon: render_sidebar_icon(&SidebarItem::Messages, "w-7 h-7"),
                                        label: SidebarItem::Messages.label(),
                                        badge: if unread > 0 { Some(unread) } else { None },
                                    }
                                }
                            }
                        }
                        #[cfg(feature = "mostro")]
                        SidebarItem::Mostro => {
                            let trade_unread = *crate::stores::mostro::TRADE_UNREAD.read();
                            let notif_unread = crate::stores::mostro::notification_store::unread_count();
                            let chat_unread = crate::stores::mostro::chat_read_state::total_unread_count();
                            let unread = trade_unread
                                .saturating_add(notif_unread)
                                .saturating_add(chat_unread);
                            if let Some(route) = item.as_route(auth.pubkey.as_deref()) {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| {
                                            choose();
                                            // Cleared here, where the user
                                            // has come to look.
                                            *crate::stores::mostro::TRADE_UNREAD.write() = 0;
                                        },
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&SidebarItem::Mostro, "w-7 h-7"),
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
                                        onclick: move |_| choose(),
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&item, "w-7 h-7"),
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
            if has_more {
                button {
                    class: if mobile {
                        "flex items-center gap-4 px-4 py-3 rounded-full hover:bg-accent transition text-xl w-full"
                    } else {
                        "flex items-center justify-start gap-4 px-4 py-2 rounded-full hover:bg-accent transition text-xl w-full"
                    },
                    onclick: more,
                    crate::components::icons::MoreHorizontalIcon { class: "w-7 h-7".to_string() }
                    span { "{crate::stores::ui::i18n::tr(\"nav.more\")}" }
                    if mobile {
                        span { class: "ml-auto text-muted-foreground", "→" }
                    }
                }
            }
            if is_last_page && current_page > 0 {
                div { class: "border-t border-border my-2" }
                button {
                    class: "flex items-center gap-4 px-4 py-3 rounded-full hover:bg-accent transition text-xl w-full text-left",
                    onclick: edit_sidebar,
                    crate::components::icons::SettingsIcon { class: "w-7 h-7" }
                    span { "{crate::stores::ui::i18n::tr(\"nav.edit_sidebar\")}" }
                }
            }
        }
    }
}

