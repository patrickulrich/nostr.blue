use super::sidebar::{CompactNavRail, MobileBottomBar, SidebarNav};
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

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_handleAndroidBackPressed(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    crate::stores::back_navigation::request_android_back_from_platform();
}


#[component]
pub fn Layout() -> Element {
    use crate::stores::{
        auth_store, back_navigation, music_player::{MusicPlayerStateStoreExt, MUSIC_PLAYER, PlayerViewMode},
    };
    let auth = auth_store::AUTH_STATE.read();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let sidebar_items_guard = crate::stores::sidebar_store::SIDEBAR_ITEMS.read();
    let sidebar_slot_count = *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read();
    let _sidebar_state = crate::stores::sidebar_store::SIDEBAR_STATE.read();
    let sidebar_visible = crate::stores::sidebar_store::compute_visible_items(
        &sidebar_items_guard,
        auth.is_authenticated,
    );
    let sidebar_total_pages = crate::stores::sidebar_store::compute_total_pages(
        sidebar_visible.len(),
        sidebar_slot_count,
    );
    // `sidebar_total_pages` is a render-time value: the component re-renders
    // when the item list, slot count or auth state change (all read tracked
    // above), but an effect only re-runs when a signal it READS changes —
    // so a plain capture would leave the clamp keyed on `sidebar_page`
    // alone. `use_reactive` turns the page count into a tracked dependency,
    // and the clamp now also fires when the page count shrinks.
    use_effect(use_reactive(
        &sidebar_total_pages,
        move |total_pages: usize| {
            let max_page = total_pages.saturating_sub(1);
            if *sidebar_page.read() > max_page {
                *sidebar_page.write() = max_page;
            }
        },
    ));

    let mut radial_menu_open = back_navigation::RADIAL_MENU_OPEN.signal();
    let mut sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    #[allow(unused_mut, unused_variables)]
    let mut android_back_nonce = use_signal(|| 0u64);
    #[allow(unused_mut, unused_variables)]
    let mut last_handled_android_back_nonce = use_signal(|| 0u64);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut previous_route_key: Signal<Option<String>> = use_signal(|| None);
    // One route-keyed effect does both halves of scroll restoration, in
    // order, on every navigation:
    //   1. save the scroll position of the route being left (`prev_key`),
    //   2. apply the saved position of the route being entered (0 on a
    //      forward navigation),
    //   3. record the entered route as the new "previous" key.
    // The key is derived from `use_route` at render time (that read is what
    // re-renders `Layout` on navigation) and fed through `use_reactive` so
    // the effect re-runs whenever the route changes. `previous_route_key` is
    // read UNTRACKED (`peek`): a tracked read would subscribe the effect to
    // the signal it writes in step 3 and spin. Previously this was two
    // effects — the writer had no tracked dependency at all, so after the
    // first mount neither half ran on navigation.
    let current_route_key = format!("{:?}", current_route);
    use_effect(use_reactive(
        &current_route_key,
        move |route_key: String| {
            let prev_key = (*previous_route_key.peek()).clone();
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
    let _android_back_poller = use_future(move || async move {
        let mut last_seen = 0;
        loop {
            let latest = back_navigation::platform_android_back_request_count();
            if latest > last_seen {
                last_seen = latest;
                android_back_nonce.set(latest);
            }
            crate::platform::timer::sleep_ms(50).await;
        }
    });
    #[cfg(feature = "mobile_platform")]
    let route_for_android_back = current_route.clone();
    #[cfg(feature = "mobile_platform")]
    use_effect(use_reactive(&*android_back_nonce.read(), move |nonce| {
        if nonce == 0 {
            return;
        }

        if *last_handled_android_back_nonce.read() == nonce {
            return;
        }

        last_handled_android_back_nonce.set(nonce);
        handle_android_back(navigator, &route_for_android_back);
    }));
    let section = current_route.section();
    let is_settings_page = matches!(section, Section::Settings | Section::Relays);
    let is_topics_page = section == Section::Topics;
    // A note opened from a wide page — a repository, a video — stays wide.
    let is_address_wide_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE.read();
    let is_wide_page = current_route.is_wide_layout() || is_address_wide_page;
    let player_offset = {
        let store = MUSIC_PLAYER.resolve();
        let is_visible = *store.is_visible().read();
        let has_track = store.current_track().read().is_some();
        let view_mode = store.view_mode().cloned();
        if !is_visible || !has_track {
            "0px"
        } else {
            match view_mode {
                PlayerViewMode::Floating => "0px",
                _ => "6rem",
            }
        }
    };
    let active_locale = *crate::stores::ui::i18n::ACTIVE_LOCALE.read();
    use_effect(use_reactive(&active_locale, move |loc| {
        crate::stores::ui::i18n::apply_document_direction(loc);
    }));
    rsx! {
        div {
            dir: "{active_locale.text_dir()}",
            class: "min-h-dynamic-screen bg-background transition-colors",
            style: format!(
                "--persistent-player-offset: {}; --mobile-shell-header-height: calc(var(--safe-area-top) + 57px);",
                player_offset
            ),
            onclick: move |_| {
                if *sidebar_page.read() != 0 {
                    *sidebar_page.write() = 0;
                }
            },
            LayoutBackgroundWatchers {}
            div { class: "flex justify-center max-w-[1600px] mx-auto",
                // Tier 1: Desktop permanent navigation drawer (>= 1024px)
                aside {
                    aria_label: "Primary navigation",
                    class: "w-[275px] shrink-0 border-e border-border sticky top-0 h-screen hidden lg:block bg-background",
                    div { class: "h-full flex flex-col p-4 overflow-y-auto scrollbar-hide",
                        SidebarNav { mobile: false }
                        if auth.is_authenticated {
                            div { class: "relative w-full mt-4",
                                button {
                                    class: "w-full py-6 bg-blue-500 hover:bg-blue-600 text-white font-bold rounded-full transition text-lg flex items-center justify-center gap-2 relative z-50",
                                    onclick: move |_| {
                                        let is_open = *radial_menu_open.read();
                                        *radial_menu_open.write() = !is_open;
                                    },
                                    crate::components::icons::PenSquareIcon { class: "w-6 h-6" }
                                    span { "Post" }
                                }
                                crate::components::RadialMenu {
                                    is_open: *radial_menu_open.read(),
                                    on_close: move |_| *radial_menu_open.write() = false,
                                    on_note_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::NoteNew { quote: None });
                                    },
                                    on_article_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::ArticleNew {});
                                    },
                                    on_photo_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::PhotoNew {});
                                    },
                                    on_video_landscape_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VideoNewLandscape {});
                                    },
                                    on_video_portrait_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VideoNewPortrait {});
                                    },
                                    on_voice_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VoiceMessageNew {});
                                    },
                                    on_poll_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::PollNew {});
                                    },
                                }
                            }
                        }
                    }
                }
                // Tier 2: Tablet compact icon navigation rail (640px..1024px)
                aside {
                    aria_label: "Compact navigation rail",
                    class: "w-[72px] shrink-0 border-e border-border sticky top-0 h-screen hidden sm:flex lg:hidden flex-col items-center py-4 gap-3 bg-background",
                    CompactNavRail {}
                }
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
                            class: "bg-background h-full overflow-y-auto pt-safe-top p-0 lg:hidden border-r border-border".to_string(),
                            style: "width: 16rem; gap: 0;",
                            aria_label: "Mobile navigation",
                            aside { class: "w-full h-full",
                                div { class: "p-4 space-y-6",
                                    SidebarNav { mobile: true }
                                }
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
                    class: match is_wide_page {
                        true => "w-full flex-1 min-w-0 overflow-x-hidden border-e border-border pb-20 sm:pb-safe-player",
                        false => "w-full max-w-[600px] min-w-0 shrink grow border-e border-border pb-20 sm:pb-safe-player",
                    },
                    div { class: "sticky top-0 z-30 bg-background/80 backdrop-blur-sm border-b border-border lg:hidden pt-safe-top",
                        div { class: "flex items-center justify-between p-4",
                            button {
                                class: "p-2 hover:bg-accent rounded-lg",
                                onclick: move |_| *sidebar_open.write() = true,
                                "☰ Menu"
                            }
                            div { class: "text-lg font-bold", "nostr.blue" }
                            div { class: "flex items-center",
                                crate::components::PublishQueueIndicator {}
                                button {
                                    class: "p-2 hover:bg-accent rounded-lg",
                                    onclick: move |_| *mobile_search_open.write() = true,
                                    crate::components::icons::SearchIcon { class: "w-5 h-5".to_string() }
                                }
                            }
                        }
                    }
                    crate::components::OfflineBanner {}
                    crate::components::RelayAuthBanner {}
                    ErrorBoundary {
                        handle_error: |ctx: ErrorContext| rsx! {
                            div { class: "container mx-auto px-4 py-8 max-w-5xl text-center",
                                h2 { class: "text-xl font-semibold mb-2", "Something went wrong" }
                                if let Some(err) = ctx.error() {
                                    p { class: "text-muted-foreground", "{err}" }
                                }
                                button {
                                    class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                                    onclick: move |_| ctx.clear_errors(),
                                    "Try again"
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
                                    crate::components::TopicSidebar {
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
                                    "Terms of Service"
                                }
                                span { "·" }
                                Link {
                                    to: Route::Privacy {},
                                    class: "hover:underline",
                                    "Privacy Policy"
                                }
                                span { "·" }
                                Link {
                                    to: Route::About {},
                                    class: "hover:underline",
                                    "About"
                                }
                                div { class: "w-full mt-1",
                                    "2025 nostr.blue - {env!(\"CARGO_PKG_VERSION\")}"
                                }
                            }
                        }
                    }
                }
            }
            // Tier 3: Phone fixed bottom navigation bar (< 640px)
            MobileBottomBar {}
            crate::components::PanelErrorBoundary { label: "music player",
                crate::components::PersistentMusicPlayer {}
            }
            crate::components::PanelErrorBoundary { label: "music zap dialog",
                crate::components::MusicZapDialog {}
            }
            crate::components::PwaUpdateBanner {}
            crate::components::PanelErrorBoundary { label: "blossom payment",
                crate::components::BlossomPaymentModal {}
            }
            if cfg!(feature = "mostro") {
                {
                    #[cfg(feature = "mostro")]
                    {
                        rsx! {
                            crate::components::mostro_deeplink_handler::MostroDeepLinkHandler {}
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
        }
    }
}

