use super::app_directory::AppDirectoryPanel;
use super::command_palette::CommandPalette;
use super::sidebar::{
    current_account_labels, CompactNavRail, CurrentUserAvatar, MobileBottomBar,
    MobileMenuAvatarTrigger, SidebarFooter, SidebarNav,
};
use super::watchers::LayoutBackgroundWatchers;
use super::*;

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
fn handle_android_back(navigator: dioxus::router::Navigator, current_route: &Route) {
    if crate::stores::back_navigation::close_topmost_mobile_overlay() {
        return;
    }

    if navigator.can_go_back() {
        navigator.go_back();
        return;
    }

    if let Some(target) = current_route.fallback_route() {
        let _ = navigator.replace(target);
    } else {
        #[cfg(feature = "mobile_platform")]
        {
            if let Err(error) = crate::platform::mobile::finish_app() {
                log::error!("Failed to finish Android activity: {}", error);
            }
        }
    }
}

fn mobile_header_title(route: &Route) -> &'static str {
    match route.section() {
        Section::Home => "nostr.blue",
        Section::Explore => "Explore",
        Section::Maps => "Maps",
        Section::Places => "Places",
        Section::Trending => "Trending",
        Section::Articles => "Articles",
        Section::Videos => "Videos",
        Section::VideosLive => "Livestreams",
        Section::Music => "Music",
        Section::Podcast => "Podcasts",
        Section::Radio => "Radio",
        Section::Nests => "Nests",
        Section::Nips => "NIPs",
        Section::Badges => "Badges",
        Section::Attestations => "Attestations",
        Section::Packs => "Packs",
        Section::Citations => "Citations",
        Section::Code => "Code",
        Section::Mostro => "Mostro",
        Section::Chats => "Chats",
        Section::Communities => "Communities",
        Section::Groups => "Groups",
        Section::Topics => "Topics",
        Section::Recipes => "Recipes",
        Section::PinBoards => "Pinboards",
        Section::Wiki => "Wiki",
        Section::Publications => "Publications",
        Section::Events => "Events",
        Section::Calendar => "Calendar",
        Section::Shop => "Marketplace",
        Section::Standalone => "nostr.blue",
        Section::Bookmarks => "Bookmarks",
        Section::Highlights => "Highlights",
        Section::WebBookmarks => "Web Bookmarks",
        Section::Dvm => "DVMs",
        Section::AIChat => "AI Chat",
        Section::DMs => "Messages",
        Section::Marmot => "Marmot",
        Section::Photos => "Photos",
        Section::VoiceMessages => "Voice",
        Section::Polls => "Polls",
        Section::Workouts => "Workouts",
        Section::WalletHub => "Wallet",
        Section::Lists => "Lists",
        Section::Blossom => "Blossom",
        Section::Sites => "Sites",
        Section::Faith => "Faith",
        Section::Settings => "Settings",
        Section::Relays => "Relays",
        Section::ZapGoals => "Zap Goals",
        Section::Weather => "Weather",
        Section::Games | Section::Chess => "Games",
    }
}

fn browser_title(route: &Route) -> String {
    match route {
        Route::Home { .. } => "nostr.blue".to_string(),
        Route::Notifications {} => "Notifications · nostr.blue".to_string(),
        Route::PublishQueue {} => "Publish Queue · nostr.blue".to_string(),
        Route::Search { q } if !q.trim().is_empty() => {
            format!("Search: {} · nostr.blue", q.trim())
        }
        Route::Search { .. } => "Search · nostr.blue".to_string(),
        Route::Hashtag { tag } if !tag.trim().trim_start_matches('#').is_empty() => {
            format!("#{} · nostr.blue", tag.trim().trim_start_matches('#'))
        }
        Route::Profile { .. } => "Profile · nostr.blue".to_string(),
        Route::Note { .. } => "Note · nostr.blue".to_string(),
        Route::NoteNew { .. } => "New Note · nostr.blue".to_string(),
        Route::Welcome {} => "Welcome · nostr.blue".to_string(),
        Route::About {} => "About · nostr.blue".to_string(),
        Route::Terms {} => "Terms · nostr.blue".to_string(),
        Route::Privacy {} => "Privacy · nostr.blue".to_string(),
        Route::Cookies {} => "Cookies · nostr.blue".to_string(),
        Route::Csae {} => "Safety · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopCart {} => "Cart · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopCheckout {} => "Checkout · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopOrders {} => "My Orders · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopMerchant {} => "Seller Studio · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopMerchantOrders {} => "Seller Orders · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopMerchants {} => "Merchants · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopCollections {} => "Collections · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopCollectionNew {} => "New Collection · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopShippingNew {} => "New Shipping Option · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopShippingPolicy {} => "Shipping Policy Table · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopEvents {} => "Event Markets · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopEventNew {} => "Host Event Market · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopLegacy {} | Route::ShopLegacyStall { .. } => {
            "Legacy Archive · Marketplace · nostr.blue".to_string()
        }
        #[cfg(feature = "marketplace")]
        Route::ShopProductNew {} => "New Listing · Marketplace · nostr.blue".to_string(),
        #[cfg(feature = "marketplace")]
        Route::ShopProductEdit { .. } => "Edit Listing · Marketplace · nostr.blue".to_string(),
        _ => {
            let label = mobile_header_title(route);
            if label == "nostr.blue" {
                "nostr.blue".to_string()
            } else {
                format!("{label} · nostr.blue")
            }
        }
    }
}

#[component]
pub fn Layout() -> Element {
    use crate::stores::{auth_store, back_navigation};
    let auth = auth_store::AUTH_STATE.read();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let mut all_apps_open = back_navigation::ALL_APPS_OPEN.signal();
    let mut sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let mut create_menu_customizer_open = back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let mut add_account_modal_open = back_navigation::ADD_ACCOUNT_MODAL_OPEN.signal();
    let mut drawer_switcher_open = use_signal(|| false);
    let mut command_palette_open = use_signal(|| false);
    #[allow(unused_mut, unused_variables)]
    let mut android_back_nonce = use_signal(|| 0u64);
    #[allow(unused_mut, unused_variables)]
    let mut last_handled_android_back_nonce = use_signal(|| 0u64);
    let current_route = use_route::<Route>();
    #[cfg_attr(not(feature = "mobile_platform"), allow(unused_variables))]
    let navigator = navigator();
    let mut previous_route_key: Signal<Option<String>> = use_signal(|| None);
    let mut route_announcement: Signal<String> = use_signal(String::new);

    let current_route_key = format!("{:?}", current_route);
    // Keep the browser tab / desktop window title synced with every route transition.
    // Dioxus `document::Title` does not reset `document.title` on unmount, so without a
    // Layout-level sync any child route that mounts `document::Title` (such as `/marketplace`)
    // would leave the tab title stuck when navigating away to routes without their own `Title`.
    // Running during Layout render queues our base title effect before child `document::Title`
    // mounts, so dynamic detail views can still override it cleanly.
    let last_title_route = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(String::new())));
    {
        let mut last = last_title_route.borrow_mut();
        if *last != current_route_key {
            *last = current_route_key.clone();
            dioxus::document::document().set_title(browser_title(&current_route));
        }
    }
    let route_for_intent_check = current_route.clone();
    use_effect(use_reactive(
        (&current_route_key, &route_for_intent_check),
        move |(route_key, active_route): (String, Route)| {
            // Renew Privacy Lock inactivity window on route transitions (sweeps
            // expired scopes first so overdue locks are never revived).
            crate::stores::privacy_lock::record_user_activity();
            // Dismiss transient navigation / create overlays on route transitions.
            back_navigation::close_create_launcher();
            if *back_navigation::ALL_APPS_OPEN.peek() {
                *back_navigation::ALL_APPS_OPEN.write() = false;
            }
            if *back_navigation::ACCOUNT_SWITCHER_OPEN.peek() {
                *back_navigation::ACCOUNT_SWITCHER_OPEN.write() = false;
            }
            let palette_was_open = *command_palette_open.peek();
            if palette_was_open {
                command_palette_open.set(false);
            }
            let pending_intent = *back_navigation::PENDING_CREATE_MODAL.peek();
            if let Some(intent) = pending_intent
                && !back_navigation::intent_matches_route(intent, &active_route)
            {
                *back_navigation::PENDING_CREATE_MODAL.write() = None;
            }
            let prev_key = (*previous_route_key.peek()).clone();
            if let Some(ref pk) = prev_key
                && pk != &route_key
            {
                // Skip initial mount; announce subsequent SPA route transitions to
                // assistive tech via the persistent polite `aria-live` region.
                let section_label = mobile_header_title(&active_route);
                route_announcement.set(crate::stores::ui::i18n::tr_with_args(
                    "a11y.navigated_to",
                    &[("section", section_label)],
                ));
            }
            previous_route_key.set(Some(route_key.clone()));
            spawn(async move {
                if let Some(pk) = prev_key {
                    let y = crate::stores::ui::scroll_restore::get_tracked_scroll_y().await;
                    if y > 0.0 {
                        crate::stores::ui::scroll_restore::save_scroll(&pk, y);
                    }
                }
                if crate::stores::ui::scroll_restore::was_popstate_nav().await {
                    let target =
                        crate::stores::ui::scroll_restore::get_scroll(&route_key).unwrap_or(0.0);
                    *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET.write() = Some(target);
                    crate::stores::ui::scroll_restore::set_scroll_y(target).await;
                } else {
                    *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET.write() = Some(0.0);
                    crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                }
                crate::platform::timer::sleep_ms(100).await;
                crate::stores::ui::scroll_restore::clear_popstate_flag().await;
            });
        },
    ));
    #[cfg(feature = "mobile_platform")]
    let _android_back_listener = use_future(move || async move {
        let mut last_seen = back_navigation::platform_android_back_request_count();
        loop {
            let latest = back_navigation::wait_for_platform_android_back_request(last_seen).await;
            last_seen = latest;
            android_back_nonce.set(latest);
        }
    });
    #[cfg(feature = "mobile_platform")]
    let route_for_android_back = current_route.clone();
    #[cfg(feature = "mobile_platform")]
    use_effect(move || {
        let nonce = *android_back_nonce.read();
        if nonce == 0 {
            return;
        }

        if *last_handled_android_back_nonce.peek() == nonce {
            return;
        }

        last_handled_android_back_nonce.set(nonce);
        handle_android_back(navigator, &route_for_android_back);
    });
    let section = current_route.section();
    let is_address_full_viewport_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_FULL_VIEWPORT_MODE.read();
    let is_address_custom_header_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_CUSTOM_HEADER_ACTIVE.read();
    let has_custom_mobile_header = current_route.has_custom_mobile_header()
        || is_address_full_viewport_page
        || is_address_custom_header_page
        || *crate::stores::ui::back_navigation::VIDEO_CUSTOM_HEADER_ACTIVE.read();
    let is_settings_page = matches!(section, Section::Settings | Section::Relays);
    let is_topics_page = section == Section::Topics;
    let is_address_wide_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE.read();
    let is_photos_wide_page = matches!(current_route, Route::Photos {})
        && *crate::stores::ui::back_navigation::PHOTOS_WIDE_MODE.read();
    let is_wide_page =
        current_route.is_wide_layout() || is_address_wide_page || is_photos_wide_page;
    #[cfg(feature = "ai_chat")]
    let is_ai_chat_full_viewport = matches!(current_route, Route::AIChat {});
    #[cfg(not(feature = "ai_chat"))]
    let is_ai_chat_full_viewport = false;
    let is_full_viewport_page = is_ai_chat_full_viewport
        || is_address_full_viewport_page
        || matches!(current_route, Route::SiteBrowser { .. });
    let audio_chrome = *nostrblue_core::lifecycle::AUDIO_PLAYER_CHROME.read();
    let music_bar_active = audio_chrome.bar_active;
    let player_offset = if music_bar_active {
        "calc(76px + var(--safe-area-bottom))"
    } else {
        "0px"
    };
    let mobile_bottom_chrome = if music_bar_active {
        "calc(3.5rem + 76px + var(--safe-area-bottom))"
    } else {
        "calc(3.5rem + var(--safe-area-bottom))"
    };
    let active_locale = *crate::stores::ui::i18n::ACTIVE_LOCALE.read();
    use_effect(use_reactive(&active_locale, move |loc| {
        crate::stores::ui::i18n::ensure_locale_loaded(loc);
        crate::stores::ui::i18n::apply_document_direction(loc);
    }));

    let header_title = mobile_header_title(&current_route);

    // Measure `#shell-warning-dock` height via ResizeObserver and publish
    // `--shell-warning-dock-height` onto `:root` so mobile/tablet routes with
    // custom headers flow below the fixed dock with 0px overlap and zero Rust
    // re-render churn.
    use_effect(move || {
        let _ = document::eval(
            r#"
            (function() {
                if (window.__nbWarningDockObserver) {
                    window.__nbWarningDockObserver.disconnect();
                }
                const root = document.documentElement;
                const update = () => {
                    const el = document.getElementById('shell-warning-dock');
                    const h = el ? Math.ceil(el.getBoundingClientRect().height) : 0;
                    root.style.setProperty('--shell-warning-dock-height', h + 'px');
                };
                update();
                const el = document.getElementById('shell-warning-dock');
                if (el && typeof ResizeObserver !== 'undefined') {
                    const obs = new ResizeObserver(update);
                    obs.observe(el);
                    window.__nbWarningDockObserver = obs;
                }
            })();
            "#,
        );
    });

    rsx! {
        div {
            dir: "{active_locale.text_dir()}",
            class: "min-h-dynamic-screen bg-background transition-colors",
            style: format!(
                "--persistent-player-offset: {player_offset}; --mobile-nav-bottom-offset: {player_offset}; --mobile-bottom-chrome-height: {mobile_bottom_chrome}; --mobile-shell-header-height: calc(var(--safe-area-top) + 52px);"
            ),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    let _ = back_navigation::close_topmost_mobile_overlay();
                }
            },
            LayoutBackgroundWatchers { command_palette_open }
            a {
                href: "#main-content",
                class: "sr-only focus:not-sr-only focus:fixed focus:top-2 focus:start-2 focus:z-50 focus:px-4 focus:py-2 focus:rounded-lg focus:bg-primary focus:text-primary-foreground focus:shadow-lg focus:outline-none focus:ring-2 focus:ring-ring",
                onclick: move |evt: MouseEvent| {
                    evt.prevent_default();
                    let _ = dioxus::document::eval(
                        "const el = document.getElementById('main-content'); if (el) { el.focus(); el.scrollIntoView({ block: 'start' }); }",
                    );
                },
                "{crate::stores::ui::i18n::tr(\"a11y.skip_to_main\")}"
            }
            div {
                role: "status",
                aria_live: "polite",
                aria_atomic: "true",
                class: "sr-only",
                "{route_announcement.read()}"
            }
            div {
                class: if is_full_viewport_page {
                    "flex w-full min-w-0"
                } else {
                    "flex justify-center max-w-[1600px] mx-auto"
                },
                // Tier 1: Desktop permanent navigation sidebar (>= 1024px)
                aside {
                    aria_label: "{crate::stores::ui::i18n::tr(\"a11y.primary_nav\")}",
                    class: "w-[260px] shrink-0 border-e border-border sticky top-0 h-screen hidden lg:flex flex-col bg-background",
                    SidebarNav {}
                    div { class: "px-3 pb-2 shrink-0",
                        button {
                            r#type: "button",
                            "data-testid": "command-palette-trigger",
                            title: "Command Palette (⌘K / Ctrl+K)",
                            aria_label: "{crate::stores::ui::i18n::tr(\"command.quick_jump\")}",
                            class: "w-full flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl border border-border bg-muted/50 hover:bg-accent text-muted-foreground hover:text-foreground text-xs transition cursor-pointer",
                            onclick: move |_| {
                                if super::command_palette::can_open_command_palette() {
                                    back_navigation::close_create_launcher();
                                    let all_apps_was_open = *back_navigation::ALL_APPS_OPEN.peek();
                                    if all_apps_was_open {
                                        *back_navigation::ALL_APPS_OPEN.write() = false;
                                    }
                                    let switcher_was_open =
                                        *back_navigation::ACCOUNT_SWITCHER_OPEN.peek();
                                    if switcher_was_open {
                                        *back_navigation::ACCOUNT_SWITCHER_OPEN.write() = false;
                                    }
                                    command_palette_open.set(true);
                                }
                            },
                            span { class: "flex items-center gap-2 min-w-0",
                                crate::components::icons::SearchIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                span { class: "truncate", "{crate::stores::ui::i18n::tr(\"command.quick_jump\")}" }
                            }
                            kbd { class: "px-1.5 py-0.5 rounded border border-border bg-background text-[10px] font-mono text-muted-foreground shrink-0",
                                "⌘K"
                            }
                        }
                    }
                    SidebarFooter {}
                }
                // Tier 2: Tablet compact icon navigation rail (640px..1024px)
                aside {
                    aria_label: "Compact navigation rail",
                    class: "w-[72px] shrink-0 border-e border-border sticky top-0 h-screen hidden sm:flex lg:hidden flex-col items-center py-4 gap-2.5 bg-background",
                    CompactNavRail {}
                }
                // Phone slide-out App & Fast Pass drawer
                if *sidebar_open.read() {
                    crate::components::Sheet {
                        open: true,
                        class: "lg:hidden",
                        on_open_change: move |next: bool| {
                            if !next {
                                *sidebar_open.write() = false;
                                *sidebar_page.write() = 0;
                            }
                        },
                        crate::components::SheetContent {
                            side: crate::components::SheetSide::Left,
                            class: "bg-card h-full pt-safe-top p-0 lg:hidden border-e border-border flex flex-col overflow-hidden".to_string(),
                            style: "width: 18.5rem; gap: 0;",
                            aria_label: "Mobile navigation and apps",
                            // Identity header
                            div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 shrink-0",
                                if let Some(ref pubkey) = auth.pubkey {
                                    {
                                        let (display, handle) = current_account_labels(pubkey);
                                        let profile_route = Route::AddressViewer {
                                            address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                                        };
                                        rsx! {
                                            Link {
                                                to: profile_route,
                                                onclick: move |_| *sidebar_open.write() = false,
                                                class: "flex items-center gap-2.5 min-w-0 flex-1",
                                                CurrentUserAvatar { class: "w-9 h-9 rounded-full shrink-0".to_string() }
                                                div { class: "min-w-0",
                                                    div { class: "text-xs font-bold text-foreground truncate", "{display}" }
                                                    if let Some(sub) = handle {
                                                        div { class: "text-xs text-muted-foreground truncate", "{sub}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "flex items-center gap-2.5",
                                        span { class: "w-8 h-8 rounded-full bg-blue-600 text-white font-bold text-sm flex items-center justify-center",
                                            "N"
                                        }
                                        span { class: "text-sm font-bold text-foreground", "nostr.blue" }
                                    }
                                }
                                div { class: "flex items-center gap-1 shrink-0",
                                    {
                                        let has_accounts = auth.pubkey.is_some()
                                            || !crate::stores::account_roster::load_roster().is_empty();
                                        let expanded = *drawer_switcher_open.read();
                                        if has_accounts {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Switch account",
                                                    title: "Switch account",
                                                    aria_expanded: expanded,
                                                    class: if expanded {
                                                        "p-1.5 rounded-lg bg-accent text-foreground transition cursor-pointer"
                                                    } else {
                                                        "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let cur = *drawer_switcher_open.peek();
                                                        drawer_switcher_open.set(!cur);
                                                    },
                                                    crate::components::icons::ChevronDownIcon {
                                                        class: if expanded {
                                                            "w-4 h-4 transition-transform rotate-180".to_string()
                                                        } else {
                                                            "w-4 h-4 transition-transform".to_string()
                                                        },
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    Link {
                                        to: Route::Settings {},
                                        aria_label: "{crate::stores::ui::i18n::tr(\"settings.title\")}",
                                        title: "{crate::stores::ui::i18n::tr(\"settings.title\")}",
                                        onclick: move |_| {
                                            drawer_switcher_open.set(false);
                                            *sidebar_open.write() = false;
                                        },
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                        crate::components::icons::SettingsIcon { class: "w-4 h-4".to_string() }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "{crate::stores::ui::i18n::tr(\"common.close\")}",
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            drawer_switcher_open.set(false);
                                            *sidebar_open.write() = false;
                                        },
                                        crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                            if *drawer_switcher_open.read() {
                                crate::components::AccountSwitcherPanel {
                                    compact: true,
                                    on_close: move |_| {
                                        drawer_switcher_open.set(false);
                                        *sidebar_open.write() = false;
                                    },
                                }
                            }
                            AppDirectoryPanel {
                                is_drawer: true,
                                on_select: move |_| {
                                    drawer_switcher_open.set(false);
                                    *sidebar_open.write() = false;
                                },
                            }
                        }
                    }
                }
                // Mobile search slideout
                if *mobile_search_open.read() {
                    crate::components::PanelErrorBoundary { label: "search",
                        crate::components::MobileSearchSlideout {
                            show: *mobile_search_open.read(),
                            on_close: move |_| *mobile_search_open.write() = false,
                        }
                    }
                }
                main {
                    id: "main-content",
                    tabindex: -1,
                    class: if is_full_viewport_page {
                        "w-full flex-1 min-w-0 h-dynamic-screen flex flex-col overflow-hidden pb-mobile-shell sm:pb-safe-player focus:outline-none"
                    } else if is_wide_page {
                        "w-full flex-1 min-w-0 overflow-x-clip border-e border-border pb-mobile-shell sm:pb-safe-player focus:outline-none"
                    } else {
                        "w-full max-w-[600px] min-w-0 shrink grow overflow-x-clip border-e border-border pb-mobile-shell sm:pb-safe-player focus:outline-none"
                    },
                    // On Home and Photos, each page renders its own single unified 52px mobile bar
                    // (avoiding stacked sticky headers and duplicate controls).
                    if !has_custom_mobile_header {
                        div { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border lg:hidden pt-safe-top",
                            div { class: "h-[52px] flex items-center justify-between px-3 gap-2",
                                MobileMenuAvatarTrigger {}
                                div { class: "text-sm font-bold tracking-tight truncate", "{header_title}" }
                                div { class: "flex items-center gap-0.5 shrink-0",
                                    crate::components::PublishQueueIndicator {}
                                    button {
                                        r#type: "button",
                                        aria_label: "{crate::stores::ui::i18n::tr(\"a11y.search\")}",
                                        class: "p-2 hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| *mobile_search_open.write() = true,
                                        crate::components::icons::SearchIcon { class: "w-5 h-5".to_string() }
                                    }
                                }
                            }
                        }
                    }
                    crate::components::OfflineBanner {}
                    // Dock mobile/tablet warnings right below the 52px safe-area header
                    // so they never collide with the Android status bar / camera cutout
                    // or create a double safe-top gap above custom mobile headers.
                    div {
                        id: "shell-warning-dock",
                        class: "fixed inset-x-0 sm:start-[72px] top-[var(--mobile-shell-header-height)] z-[42] lg:static lg:inset-auto lg:start-auto lg:top-auto lg:z-auto shrink-0 flex flex-col",
                        crate::components::RelayAuthBanner {}
                        {
                            #[cfg(feature = "mostro")]
                            {
                                if *nostrblue_core::lifecycle::MOSTRO_ACTIVATED.read() {
                                    rsx! {
                                        crate::routes::mostro_split::MostroUrgentTradeBannerLazy {}
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                            #[cfg(not(feature = "mostro"))]
                            {
                                rsx! {}
                            }
                        }
                    }
                    ErrorBoundary {
                        handle_error: |ctx: ErrorContext| rsx! {
                            div { class: "container mx-auto px-4 py-8 max-w-5xl text-center",
                                h2 { class: "text-xl font-semibold mb-2", "{crate::stores::ui::i18n::tr(\"shell.something_went_wrong\")}" }
                                if let Some(err) = ctx.error() {
                                    p { class: "text-muted-foreground", "{err}" }
                                }
                                button {
                                    class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                                    onclick: move |_| ctx.clear_errors(),
                                    "{crate::stores::ui::i18n::tr(\"shell.try_again\")}"
                                }
                            }
                        },
                        Outlet::<Route> {}
                    }
                }
                if is_topics_page && !is_settings_page {
                    aside { class: "w-[350px] shrink-0 hidden xl:block",
                        div { class: "flex flex-col gap-4 sticky top-0 pt-4 pb-4 h-screen overflow-hidden px-4 z-0",
                            div { class: "flex-1 overflow-y-auto scrollbar-hide",
                                crate::components::PanelErrorBoundary { label: "topics sidebar",
                                    crate::routes::social_spaces_split::TopicSidebarLazy {
                                        current_topic: match &current_route {
                                            Route::TopicFeed { topic } | Route::TopicPostDetail { topic, .. } => Some(topic.clone()),
                                            _ => None,
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if !is_wide_page && !is_settings_page {
                    aside { class: "w-[350px] shrink-0 hidden xl:block",
                        div { class: "sticky top-0 z-0 flex h-screen min-h-0 flex-col gap-4 overflow-hidden px-4 pt-4 pb-4",
                            div { class: "shrink-0", crate::components::SearchInput {} }
                            div { class: "min-h-0 flex-1 overflow-hidden",
                                crate::components::PanelErrorBoundary { label: "discovery sidebar",
                                    crate::components::RightDiscoverySidebar {}
                                }
                            }
                            div { class: "text-xs text-muted-foreground flex flex-wrap gap-2 mt-auto shrink-0",
                                Link {
                                    to: Route::Terms {},
                                    class: "hover:underline",
                                    "{crate::stores::ui::i18n::tr(\"shell.terms\")}"
                                }
                                span { "·" }
                                Link {
                                    to: Route::Privacy {},
                                    class: "hover:underline",
                                    "{crate::stores::ui::i18n::tr(\"shell.privacy\")}"
                                }
                                span { "·" }
                                Link {
                                    to: Route::About {},
                                    class: "hover:underline",
                                    "{crate::stores::ui::i18n::tr(\"shell.about\")}"
                                }
                                div { class: "w-full mt-1",
                                    "nostr.blue · v{env!(\"CARGO_PKG_VERSION\")}"
                                }
                            }
                        }
                    }
                }
            }

            // Desktop & Tablet frosted All-Apps + Fast Pass popover
            if *all_apps_open.read() {
                crate::components::PopoverBackdrop {
                    on_close: move |_| *all_apps_open.write() = false,
                    z_class: "z-40".to_string(),
                    stop_propagation: false,
                    class: Some("hidden sm:block bg-background/60 backdrop-blur-[3px]".to_string()),
                    div {
                        class: "fixed top-4 bottom-4 w-[336px] rounded-3xl bg-card/95 backdrop-blur-xl border border-border shadow-2xl flex flex-col overflow-hidden start-[calc(max(0px,(100vw-1600px)/2)+84px)] lg:start-[calc(max(0px,(100vw-1600px)/2)+272px)]",
                        style: "bottom: calc(1rem + var(--persistent-player-offset, 0px));",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "flex items-center justify-between px-4 py-3 border-b border-border shrink-0",
                            span { class: "text-sm font-bold text-foreground", "{crate::stores::ui::i18n::tr(\"shell.all_apps\")}" }
                            button {
                                r#type: "button",
                                aria_label: "{crate::stores::ui::i18n::tr(\"a11y.close_all_apps\")}",
                                class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| *all_apps_open.write() = false,
                                crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        AppDirectoryPanel {
                            is_drawer: false,
                            on_select: move |_| *all_apps_open.write() = false,
                        }
                    }
                }
            }

            // Desktop & Tablet Quick Account Switcher popover
            crate::components::AccountSwitcherPopover {}

            // Global viewport-level double-arc `+` create launcher
            if auth.is_authenticated {
                crate::components::CreateLauncherOverlay {}
            }

            // Tier 3: Phone fixed bottom navigation bar (< 640px), stacked above true-bottom music bar
            MobileBottomBar { music_bar_active }
            if audio_chrome.player_mounted {
                crate::components::PanelErrorBoundary { label: "music player",
                    crate::routes::audio_split::PersistentMusicPlayerLazy {}
                }
            }
            if *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.read() {
                crate::components::PanelErrorBoundary { label: "live mini player",
                    crate::routes::video_live_split::LiveMiniPlayerLazy {}
                }
            }
            {
                #[cfg(feature = "nests")]
                {
                    if *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.read() {
                        rsx! {
                            crate::components::PanelErrorBoundary { label: "nest mini bar",
                                crate::routes::extras_split::NestMiniBarLazy {}
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "nests"))]
                {
                    rsx! {}
                }
            }
            if *nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE.read() {
                crate::components::PanelErrorBoundary { label: "active call",
                    crate::routes::marmot_split::ActiveCallOverlayLazy {}
                }
            }
            if audio_chrome.zap_dialog_open {
                crate::components::PanelErrorBoundary { label: "music zap dialog",
                    crate::components::PrivacyLockGate {
                        scope: crate::stores::privacy_lock::LockScope::Wallet,
                        label: Some("Music Zap".to_string()),
                        on_cancel: move |_| {
                            crate::stores::music_player::hide_zap_dialog();
                        },
                        crate::routes::audio_split::MusicZapDialogLazy {}
                    }
                }
            }
            crate::components::PwaUpdateBanner {}
            crate::components::PanelErrorBoundary { label: "blossom payment",
                crate::components::BlossomPaymentModal {}
            }
            crate::components::PanelErrorBoundary { label: "site permissions",
                crate::components::NsiteConsentModal {}
            }
            if cfg!(feature = "mostro") {
                {
                    #[cfg(feature = "mostro")]
                    {
                        if *nostrblue_core::lifecycle::MOSTRO_ACTIVATED.read() {
                            rsx! {
                                crate::routes::mostro_split::MostroShellRuntimeLazy {}
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    #[cfg(not(feature = "mostro"))]
                    {
                        rsx! {}
                    }
                }
            }
            if *sidebar_customizer_open.read() {
                crate::components::PanelErrorBoundary { label: "sidebar customizer",
                    crate::components::SidebarCustomizerModal { on_close: move |_| *sidebar_customizer_open.write() = false }
                }
            }
            if *create_menu_customizer_open.read() {
                crate::components::PanelErrorBoundary { label: "create menu customizer",
                    crate::components::CreateMenuCustomizerModal { on_close: move |_| *create_menu_customizer_open.write() = false }
                }
            }
            if *add_account_modal_open.read() {
                crate::components::PanelErrorBoundary { label: "add account",
                    crate::components::LoginModal {
                        mode: crate::components::LoginModalMode::AddAccount,
                        on_close: move |_| *add_account_modal_open.write() = false,
                    }
                }
            }
            {
                #[cfg(feature = "marketplace")]
                {
                    if *nostrblue_core::lifecycle::CART_DRAWER_OPEN.read() {
                        rsx! {
                            crate::components::PanelErrorBoundary { label: "shopping cart",
                                crate::routes::shop_split::ShopCartSheetLazy {}
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "marketplace"))]
                {
                    rsx! {}
                }
            }
            {
                #[cfg(feature = "ai_chat")]
                {
                    if nostrblue_core::lifecycle::ACTIVE_QUICK_AI_CONTEXT
                        .read()
                        .is_some()
                    {
                        rsx! {
                            crate::components::PanelErrorBoundary { label: "quick ai",
                                crate::routes::ai_chat_split::QuickAiDrawerLazy {}
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "ai_chat"))]
                {
                    rsx! {}
                }
            }
            // Global `Cmd/Ctrl+K` Command Palette (App Lock gated, zero vertical crate imports)
            CommandPalette { open: command_palette_open }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_title_tracks_sections_and_resets_after_marketplace() {
        assert_eq!(
            browser_title(&Route::Home {
                list: String::new(),
            }),
            "nostr.blue"
        );
        assert_eq!(browser_title(&Route::Photos {}), "Photos · nostr.blue");
        assert_eq!(
            browser_title(&Route::Notifications {}),
            "Notifications · nostr.blue"
        );
        assert_eq!(
            browser_title(&Route::Search {
                q: "nostr".to_string(),
            }),
            "Search: nostr · nostr.blue"
        );
        assert_eq!(
            browser_title(&Route::Hashtag {
                tag: "#bitcoin".to_string(),
            }),
            "#bitcoin · nostr.blue"
        );
        #[cfg(feature = "places")]
        assert_eq!(browser_title(&Route::PlacesHome {}), "Places · nostr.blue");
        #[cfg(feature = "marketplace")]
        {
            assert_eq!(
                browser_title(&Route::ShopHome {
                    query: Default::default(),
                }),
                "Marketplace · nostr.blue"
            );
            assert_eq!(
                browser_title(&Route::ShopCart {}),
                "Cart · Marketplace · nostr.blue"
            );
            assert_eq!(
                browser_title(&Route::ShopMerchant {}),
                "Seller Studio · Marketplace · nostr.blue"
            );
        }
    }
}
