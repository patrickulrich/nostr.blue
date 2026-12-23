use super::app_directory::AppDirectoryPanel;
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
        Section::Photos => "Photos",
        Section::VoiceMessages => "Voice",
        Section::Polls => "Polls",
        Section::Workouts => "Workouts",
        Section::Wallet => "Wallet",
        Section::ScrupleWallet => "Scruple Wallet",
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

#[component]
pub fn Layout() -> Element {
    use crate::stores::{
        auth_store, back_navigation,
        music_player::{MusicPlayerStateStoreExt, PlayerViewMode, MUSIC_PLAYER},
    };
    let auth = auth_store::AUTH_STATE.read();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let mut all_apps_open = back_navigation::ALL_APPS_OPEN.signal();
    let mut sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let mut create_menu_customizer_open = back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    #[allow(unused_mut, unused_variables)]
    let mut android_back_nonce = use_signal(|| 0u64);
    #[allow(unused_mut, unused_variables)]
    let mut last_handled_android_back_nonce = use_signal(|| 0u64);
    let current_route = use_route::<Route>();
    #[cfg_attr(not(feature = "mobile_platform"), allow(unused_variables))]
    let navigator = navigator();
    let mut previous_route_key: Signal<Option<String>> = use_signal(|| None);

    let current_route_key = format!("{:?}", current_route);
    let route_for_intent_check = current_route.clone();
    use_effect(use_reactive(
        (&current_route_key, &route_for_intent_check),
        move |(route_key, active_route): (String, Route)| {
            // Dismiss transient navigation / create overlays on route transitions.
            back_navigation::close_create_launcher();
            if *back_navigation::ALL_APPS_OPEN.peek() {
                *back_navigation::ALL_APPS_OPEN.write() = false;
            }
            if let Some(intent) = *back_navigation::PENDING_CREATE_MODAL.peek()
                && !intent.matches_route(&active_route)
            {
                *back_navigation::PENDING_CREATE_MODAL.write() = None;
            }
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
    let is_profile_address_route = matches!(
        &current_route,
        Route::AddressViewer { address }
            if address.to_ascii_lowercase().starts_with("npub1")
                || address.to_ascii_lowercase().starts_with("nprofile1")
    );
    #[cfg(feature = "weather")]
    let is_weather_custom_header = matches!(current_route, Route::WeatherHome {} | Route::WeatherDetail { .. });
    #[cfg(not(feature = "weather"))]
    let is_weather_custom_header = false;
    #[cfg(feature = "ai_chat")]
    let is_ai_chat_custom_header = matches!(current_route, Route::AIChat {});
    #[cfg(not(feature = "ai_chat"))]
    let is_ai_chat_custom_header = false;
    #[cfg(feature = "nests")]
    let is_nests_custom_header = matches!(
        current_route,
        Route::NestsHome {} | Route::NestServers {} | Route::NestDetail { .. }
    );
    #[cfg(not(feature = "nests"))]
    let is_nests_custom_header = false;
    #[cfg(feature = "marketplace")]
    let is_shop_custom_header = matches!(
        current_route,
        Route::ShopHome {}
            | Route::ShopMerchants {}
            | Route::ShopStorefront { .. }
            | Route::ShopCollections {}
            | Route::ShopEvents {}
            | Route::ShopEventDetail { .. }
            | Route::ShopLegacy {}
            | Route::ShopLegacyStall { .. }
            | Route::ShopSearch { .. }
            | Route::ShopMerchant {}
            | Route::ShopOrders {}
            | Route::ShopMerchantOrders {}
            | Route::ShopProductDetail { .. }
            | Route::ShopCollection { .. }
            | Route::ShopCart {}
    );
    #[cfg(not(feature = "marketplace"))]
    let is_shop_custom_header = false;
    #[cfg(feature = "code_hosting")]
    let is_code_custom_header = matches!(
        current_route,
        Route::CodeHome {}
            | Route::CodeExplore {}
            | Route::CodeRepositories {}
            | Route::CodeSnippets {}
            | Route::CodeGlobalIssues {}
            | Route::CodeGlobalPulls {}
            | Route::CodeStars {}
            | Route::CodeBounties {}
            | Route::CodePages {}
            | Route::CodeNotifications {}
            | Route::CodeSettings {}
            | Route::CodeSearch { .. }
            | Route::CodeNew {}
            | Route::CodeImport {}
            | Route::CodeSnippetNew {}
            | Route::CodeIssueNew { .. }
            | Route::CodePullNew { .. }
            | Route::CodeDiscussionNew { .. }
            | Route::CodeRepo { .. }
            | Route::CodeRepoTree { .. }
            | Route::CodeRepoBlob { .. }
            | Route::CodeRepoCommits { .. }
            | Route::CodeRepoCommit { .. }
            | Route::CodeRepoCompare { .. }
            | Route::CodeRepoBlame { .. }
            | Route::CodeRepoIssues { .. }
            | Route::CodeRepoPulls { .. }
            | Route::CodeRepoProjects { .. }
            | Route::CodeRepoDiscussions { .. }
            | Route::CodeRepoReleases { .. }
            | Route::CodeRepoInsights { .. }
            | Route::CodeRepoArchitecture { .. }
            | Route::CodeRepoPages { .. }
            | Route::CodeRepoSettings { .. }
            | Route::CodeRepoUpload { .. }
            | Route::CodeRepoNewFile { .. }
            | Route::CodeRepoEditFile { .. }
            | Route::CodeIssueDetail { .. }
            | Route::CodePullDetail { .. }
            | Route::CodeDiscussionDetail { .. }
            | Route::CodeSnippetDetail { .. }
            | Route::CodeUserProfile { .. }
    );
    #[cfg(not(feature = "code_hosting"))]
    let is_code_custom_header = false;
    #[cfg(feature = "places")]
    let is_places_custom_header = matches!(
        current_route,
        Route::PlacesHome {} | Route::OsmPlace { .. } | Route::PlaceGuide { .. }
    );
    #[cfg(not(feature = "places"))]
    let is_places_custom_header = false;
    #[cfg(feature = "chess")]
    let is_chess_custom_header = matches!(
        current_route,
        Route::ChessHome {} | Route::ChessGameDetail { .. }
    );
    #[cfg(not(feature = "chess"))]
    let is_chess_custom_header = false;
    #[cfg(feature = "mostro")]
    let is_mostro_custom_header = matches!(
        current_route,
        Route::MostroHome {}
            | Route::MostroMyTrades {}
            | Route::MostroNodeInfo {}
            | Route::MostroNotifications {}
            | Route::MostroOrderDetail { .. }
            | Route::MostroTradeDetail { .. }
            | Route::MostroCreateOrder {}
            | Route::MostroAdminDisputes {}
            | Route::MostroAdminDisputeDetail { .. }
            | Route::MostroAdminSolvers {}
            | Route::SettingsMostro {}
    );
    #[cfg(not(feature = "mostro"))]
    let is_mostro_custom_header = false;
    #[cfg(feature = "cashu")]
    let is_cashu_custom_header = matches!(current_route, Route::CashuWallet {});
    #[cfg(not(feature = "cashu"))]
    let is_cashu_custom_header = false;
    #[cfg(feature = "scruple")]
    let is_scruple_custom_header = matches!(current_route, Route::ScrupleWallet { .. });
    #[cfg(not(feature = "scruple"))]
    let is_scruple_custom_header = false;
    #[cfg(feature = "scripture")]
    let is_faith_custom_header = matches!(
        current_route,
        Route::FaithHome { .. }
            | Route::FaithBibleChapter { .. }
            | Route::FaithBibleSearch {}
            | Route::FaithQuranSurah { .. }
            | Route::FaithQuranSearch {}
    );
    #[cfg(not(feature = "scripture"))]
    let is_faith_custom_header = false;
    #[cfg(feature = "podcasts")]
    let is_podcast_custom_header = matches!(
        current_route,
        Route::PodcastHome {} | Route::PodcastTrending {}
    );
    #[cfg(not(feature = "podcasts"))]
    let is_podcast_custom_header = false;
    let is_address_full_viewport_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_FULL_VIEWPORT_MODE.read();
    let is_address_custom_header_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_CUSTOM_HEADER_ACTIVE.read();
    let has_custom_mobile_header = matches!(
        current_route,
        Route::Home { .. }
            | Route::Notifications {}
            | Route::PublishQueue {}
            | Route::Photos {}
            | Route::Videos {}
            | Route::VideosVerts {}
            | Route::VideosLive {}
            | Route::Bookmarks {}
            | Route::DMs {}
            | Route::Search { .. }
            | Route::Hashtag { .. }
            | Route::Trending { .. }
            | Route::Highlights { .. }
            | Route::Chats {}
            | Route::ChatDetail { .. }
            | Route::Groups {}
            | Route::GroupDetail { .. }
            | Route::Workouts {}
            | Route::WebBookmarks {}
            | Route::Polls {}
            | Route::VoiceMessages {}
            | Route::BadgesHome {}
            | Route::Explore { .. }
            | Route::DVM {}
            | Route::NipsHome {}
            | Route::NipDetail { .. }
            | Route::WikiHome {}
            | Route::WikiDetail { .. }
            | Route::WikiSlug { .. }
            | Route::WikiAuthor { .. }
            | Route::PublicationsHome {}
            | Route::PublicationDetail { .. }
            | Route::PublicationSearch { .. }
            | Route::CitationsHome {}
            | Route::CitationDetail { .. }
            | Route::Communities {}
            | Route::CommunityPage { .. }
            | Route::CommunityPostDetail { .. }
            | Route::PinBoardsHome {}
            | Route::UserPins {}
            | Route::PinBoardDetail { .. }
            | Route::RecipesHome {}
            | Route::RecipeKitchen {}
            | Route::RecipeCookMode { .. }
            | Route::RecipeChef { .. }
            | Route::RecipeDetail { .. }
            | Route::RecipesByTag { .. }
            | Route::RecipesAll {}
            | Route::Articles {}
            | Route::Events {}
            | Route::Calendar {}
            | Route::MusicHome {}
            | Route::MusicAlbums {}
            | Route::MusicArtists {}
            | Route::MusicLeaderboard {}
            | Route::RadioHome {}
            | Route::TopicsHome {}
            | Route::TopicFeed { .. }
            | Route::TopicPostDetail { .. }
            | Route::TopicsPopular {}
            | Route::TopicsBrowse {}
            | Route::TopicDiscover {}
            | Route::TopicSearch {}
            | Route::Lists {}
            | Route::ListsQuietFollows {}
            | Route::ListDetail { .. }
            | Route::Attestations { .. }
            | Route::BlossomPage {}
            | Route::SitesHome {}
            | Route::SiteBrowser { .. }
            | Route::SiteNew {}
            | Route::GamesHub {}
            | Route::GameDetail { .. }
            | Route::GameSubmit {}
            | Route::PacksHome {}
            | Route::ZapGoalsHome {}
            | Route::Maps { .. }
            | Route::About {}
            | Route::AboutDonate {}
            | Route::Terms {}
            | Route::Privacy {}
            | Route::Cookies {}
            | Route::Csae {}
    ) || current_route.is_composer()
        || matches!(section, Section::Settings | Section::Relays)
        || is_cashu_custom_header
        || is_scruple_custom_header
        || is_faith_custom_header
        || is_podcast_custom_header
        || is_weather_custom_header
        || is_ai_chat_custom_header
        || is_nests_custom_header
        || is_shop_custom_header
        || is_code_custom_header
        || is_places_custom_header
        || is_chess_custom_header
        || is_mostro_custom_header
        || is_profile_address_route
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
    let music_bar_active = {
        let store = MUSIC_PLAYER.resolve();
        let is_visible = *store.is_visible().read();
        let has_track = store.current_track().read().is_some();
        let view_mode = store.view_mode().cloned();
        is_visible && has_track && !matches!(view_mode, PlayerViewMode::Floating)
    };
    let player_offset = if music_bar_active {
        "calc(76px + var(--safe-area-bottom))"
    } else {
        "0px"
    };
    let active_locale = *crate::stores::ui::i18n::ACTIVE_LOCALE.read();
    use_effect(use_reactive(&active_locale, move |loc| {
        crate::stores::ui::i18n::apply_document_direction(loc);
    }));

    let header_title = mobile_header_title(&current_route);

    rsx! {
        div {
            dir: "{active_locale.text_dir()}",
            class: "min-h-dynamic-screen bg-background transition-colors",
            style: format!(
                "--persistent-player-offset: {player_offset}; --mobile-nav-bottom-offset: {player_offset}; --mobile-shell-header-height: calc(var(--safe-area-top) + 52px);"
            ),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    let _ = back_navigation::close_topmost_mobile_overlay();
                }
            },
            LayoutBackgroundWatchers {}
            div {
                class: if is_full_viewport_page {
                    "flex w-full min-w-0"
                } else {
                    "flex justify-center max-w-[1600px] mx-auto"
                },
                // Tier 1: Desktop permanent navigation sidebar (>= 1024px)
                aside {
                    aria_label: "Primary navigation",
                    class: "w-[260px] shrink-0 border-e border-border sticky top-0 h-screen hidden lg:flex flex-col bg-background",
                    SidebarNav {}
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
                            class: "bg-card h-full pt-safe-top p-0 lg:hidden border-r border-border flex flex-col overflow-hidden".to_string(),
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
                                        span { class: "w-8 h-8 rounded-full bg-blue-500 text-white font-bold text-sm flex items-center justify-center",
                                            "N"
                                        }
                                        span { class: "text-sm font-bold text-foreground", "nostr.blue" }
                                    }
                                }
                                div { class: "flex items-center gap-1 shrink-0",
                                    Link {
                                        to: Route::Settings {},
                                        aria_label: "Settings",
                                        title: "Settings",
                                        onclick: move |_| *sidebar_open.write() = false,
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                        crate::components::icons::SettingsIcon { class: "w-4 h-4".to_string() }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Close navigation",
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| *sidebar_open.write() = false,
                                        crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                            AppDirectoryPanel {
                                is_drawer: true,
                                on_select: move |_| *sidebar_open.write() = false,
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
                    class: if is_full_viewport_page {
                        "w-full flex-1 min-w-0 h-dynamic-screen flex flex-col overflow-hidden pb-mobile-shell sm:pb-safe-player"
                    } else if is_wide_page {
                        "w-full flex-1 min-w-0 overflow-x-hidden border-e border-border pb-mobile-shell sm:pb-safe-player"
                    } else {
                        "w-full max-w-[600px] min-w-0 shrink grow border-e border-border pb-mobile-shell sm:pb-safe-player"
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
                                        aria_label: "Search",
                                        class: "p-2 hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| *mobile_search_open.write() = true,
                                        crate::components::icons::SearchIcon { class: "w-5 h-5".to_string() }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "shrink-0",
                        crate::components::OfflineBanner {}
                        crate::components::RelayAuthBanner {}
                        {
                            #[cfg(feature = "mostro")]
                            {
                                rsx! {
                                    crate::components::mostro::MostroUrgentTradeBanner {}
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

            // Desktop & Tablet frosted All-Apps + Fast Pass popover
            if *all_apps_open.read() {
                crate::components::PopoverBackdrop {
                    on_close: move |_| *all_apps_open.write() = false,
                    z_class: "z-40".to_string(),
                    stop_propagation: false,
                    class: Some("hidden sm:block bg-background/60 backdrop-blur-[3px]".to_string()),
                    div {
                        class: "fixed top-4 bottom-4 w-[336px] rounded-3xl bg-card/95 backdrop-blur-xl border border-border shadow-2xl flex flex-col overflow-hidden left-[calc(max(0px,(100vw-1600px)/2)+84px)] lg:left-[calc(max(0px,(100vw-1600px)/2)+272px)]",
                        style: "bottom: calc(1rem + var(--persistent-player-offset, 0px));",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "flex items-center justify-between px-4 py-3 border-b border-border shrink-0",
                            span { class: "text-sm font-bold text-foreground", "All Apps" }
                            button {
                                r#type: "button",
                                aria_label: "Close All Apps",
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

            // Global viewport-level double-arc `+` create launcher
            if auth.is_authenticated {
                crate::components::CreateLauncherOverlay {}
            }

            // Tier 3: Phone fixed bottom navigation bar (< 640px), stacked above true-bottom music bar
            MobileBottomBar { music_bar_active }
            crate::components::PanelErrorBoundary { label: "music player",
                crate::components::PersistentMusicPlayer {}
            }
            crate::components::PanelErrorBoundary { label: "live mini player",
                crate::components::LiveMiniPlayer {}
            }
            {
                #[cfg(feature = "nests")]
                {
                    rsx! {
                        crate::components::PanelErrorBoundary { label: "nest mini bar",
                            crate::components::nests::NestMiniBar {}
                        }
                    }
                }
                #[cfg(not(feature = "nests"))]
                {
                    rsx! {}
                }
            }
            crate::components::PanelErrorBoundary { label: "music zap dialog",
                crate::components::MusicZapDialog {}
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
            if *create_menu_customizer_open.read() {
                crate::components::PanelErrorBoundary { label: "create menu customizer",
                    crate::components::CreateMenuCustomizerModal { on_close: move |_| *create_menu_customizer_open.write() = false }
                }
            }
            {
                #[cfg(feature = "ai_chat")]
                {
                    if crate::stores::ui::ai_chat_seed_store::ACTIVE_QUICK_AI_CONTEXT
                        .read()
                        .is_some()
                    {
                        rsx! {
                            crate::components::PanelErrorBoundary { label: "quick ai",
                                crate::components::QuickAiDrawer {}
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
        }
    }
}
