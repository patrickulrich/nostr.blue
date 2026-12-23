//! Pinboards Hub (`/pinboards`) — NBIP-01 v1.1 & Design Guide §15
//!
//! Features:
//! - Unified `52px` frosted sticky header (`MobileMenuAvatarTrigger`, `PinIcon`,
//!   NIP-50 + local search, 1-tap `WotTogglePill`, `PublishQueueIndicator`, crisp SVG refresh)
//! - 4 primary tabs: `Discover` · `Following` · `My Boards` · `Pin Inbox` (triage unboarded pins)
//! - Horizontal domain pill rail (`All`, `Trip Boards`, `Cookbooks`, `Moodboards`,
//!   `Mixtapes`, `Wishlists`, `Reading`, `Collaborative`)
//! - Zero raw emojis; full `PinDetailModal` + `PinToBoardModal` + `ZapModal` integration
use crate::components::board::item_selector::PinToBoardModal;
use crate::components::icons::{
    PinIcon, PlusIcon, RefreshIcon, SearchIcon, UsersIcon, XIcon,
};
use crate::components::{
    BoardSlideover, NewItemsNotice, PinBoardMosaicGrid, PinDetailModal, PinMosaicGrid,
    PinToBoardRequest, PublishQueueIndicator, WotTogglePill, ZapModal,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_new_feed_items_for_list, LiveSubscriptionFilter};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::pin_boards_store::{
    self, BoardDomainId, Pin, PinMetadata, Pinboard, BOARD_DOMAIN_PRESETS,
};
use crate::stores::profiles;
use crate::stores::social::wot_store;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use std::collections::HashMap;

const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum PinboardsTab {
    #[default]
    Discover,
    Following,
    MyBoards,
    PinInbox,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum DomainFilter {
    #[default]
    All,
    Domain(BoardDomainId),
    Collaborative,
}

#[component]
pub fn PinBoardsHome() -> Element {
    let mut active_tab = use_signal(|| PinboardsTab::Discover);
    let mut domain_filter = use_signal(|| DomainFilter::All);
    let mut wot_only = use_signal(|| false);

    let mut my_boards = use_signal(Vec::<Pinboard>::new);
    let mut my_boards_loading = use_signal(|| true);
    let mut following_boards = use_signal(Vec::<Pinboard>::new);
    let mut following_loading = use_signal(|| false);
    let mut following_loaded = use_signal(|| false);
    let mut inbox_pins = use_signal(Vec::<Pin>::new);
    let mut inbox_metadata = use_signal(HashMap::<String, PinMetadata>::new);
    let mut inbox_loading = use_signal(|| false);
    let mut inbox_loaded = use_signal(|| false);

    let mut discover_boards = use_signal(Vec::<Pinboard>::new);
    let mut discover_loading = use_signal(|| true);
    let mut settled = use_signal(|| false);
    let list_generation = use_stale_guard();
    let mut refresh_trigger = use_signal(|| 0u32);
    let mut loading_more = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);

    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<Pinboard>>);
    let mut search_loading = use_signal(|| false);
    let search_version = use_stale_guard();

    let mut selected_board = use_signal(|| None::<Pinboard>);
    let mut show_slideover = use_signal(|| false);
    let mut zap_board = use_signal(|| None::<Pinboard>);
    let mut zap_author_metadata = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let mut show_zap_modal = use_signal(|| false);
    let mut inspected_pin: Signal<Option<(Pin, Option<PinMetadata>)>> = use_signal(|| None);
    let mut pin_to_board_request: Signal<Option<PinToBoardRequest>> = use_signal(|| None);

    let current_user_pubkey = auth_store::get_pubkey();
    let is_logged_in = current_user_pubkey.is_some();

    // Load Discover + My Boards on init / refresh
    use_effect(move || {
        let _refresh = *refresh_trigger.read();
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        discover_loading.set(true);
        if auth_store::get_pubkey().is_some() {
            my_boards_loading.set(true);
            spawn(async move {
                match pin_boards_store::fetch_my_pinboards().await {
                    Ok(boards) => my_boards.set(boards),
                    Err(e) => log::error!("Failed to fetch user boards: {}", e),
                }
                my_boards_loading.set(false);
            });
        } else {
            my_boards_loading.set(false);
        }
        spawn(async move {
            match pin_boards_store::fetch_pinboards(PAGE_SIZE).await {
                Ok(boards) => {
                    if let Some(oldest) = boards.last() {
                        oldest_timestamp.set(Some(oldest.created_at.saturating_sub(1)));
                    }
                    has_more.set(boards.len() >= PAGE_SIZE);
                    discover_boards.set(boards);
                    list_generation.bump();
                }
                Err(e) => log::error!("Failed to fetch pinboards: {}", e),
            }
            settled.set(true);
            discover_loading.set(false);
        });
    });

    // Lazy-load Following boards & Pin Inbox when those tabs are opened
    use_effect(move || {
        let tab = *active_tab.read();
        let _refresh = *refresh_trigger.read();
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let Some(pubkey) = auth_store::get_pubkey() else {
            return;
        };
        if tab == PinboardsTab::Following && !*following_loaded.peek() {
            following_loading.set(true);
            spawn(async move {
                if let Ok(contacts) = nostr_client::fetch_contacts(pubkey).await
                    && let Ok(boards) = pin_boards_store::fetch_pinboards_by_authors(&contacts, 60).await
                {
                    following_boards.set(boards);
                }
                following_loaded.set(true);
                following_loading.set(false);
            });
        } else if tab == PinboardsTab::PinInbox && !*inbox_loaded.peek() {
            inbox_loading.set(true);
            spawn(async move {
                if let Ok(all_pins) = pin_boards_store::fetch_my_pins().await {
                    let unboarded: Vec<Pin> =
                        all_pins.into_iter().filter(|p| p.is_profile_pin()).collect();
                    let enriched = pin_boards_store::enrich_pins_metadata(&unboarded).await;
                    inbox_metadata.set(enriched);
                    inbox_pins.set(unboarded);
                }
                inbox_loaded.set(true);
                inbox_loading.set(false);
            });
        }
    });

    let refresh_cb = use_callback(move |_: ()| {
        following_loaded.set(false);
        inbox_loaded.set(false);
        refresh_trigger.with_mut(|n| *n = n.wrapping_add(1));
    });

    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(discover_boards),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(pin_boards_store::KIND_PINBOARD)),
        )),
        (),
        |b: &Pinboard| b.a_tag.clone(),
        |ev: &nostr::event::Event| {
            let d = crate::utils::event::tag_value(ev, "d").unwrap_or_else(|| ev.id.to_hex());
            format!(
                "{}:{}:{}",
                pin_boards_store::KIND_PINBOARD,
                ev.pubkey.to_hex(),
                d
            )
        },
        |ev: &nostr::event::Event| {
            ev.kind == nostr::event::Kind::Custom(pin_boards_store::KIND_PINBOARD)
        },
    );

    let handle_load_more = use_callback(move |_: ()| {
        if *loading_more.read() || !*has_more.read() {
            return;
        }
        let until = *oldest_timestamp.read();
        if until == Some(0) {
            has_more.set(false);
            return;
        }
        loading_more.set(true);
        spawn(async move {
            match pin_boards_store::fetch_pinboards_page(PAGE_SIZE, until).await {
                Ok(new_boards) => {
                    let raw_len = new_boards.len();
                    if let Some(oldest) = new_boards.last() {
                        oldest_timestamp.set(Some(oldest.created_at.saturating_sub(1)));
                    }
                    let mut current = discover_boards.peek().clone();
                    let existing: std::collections::HashSet<String> =
                        current.iter().map(|b| b.a_tag.clone()).collect();
                    let before = current.len();
                    for board in new_boards {
                        if !existing.contains(&board.a_tag) {
                            current.push(board);
                        }
                    }
                    let added = current.len() > before;
                    has_more.set(raw_len >= PAGE_SIZE && added);
                    if added {
                        discover_boards.set(current);
                    }
                }
                Err(e) => log::error!("Failed to load more pinboards: {}", e),
            }
            loading_more.set(false);
        });
    });

    // Debounced NIP-50 + local search
    use_effect(move || {
        let query = search_query.read().clone();
        if query.trim().len() < 2 {
            search_results.set(None);
            search_loading.set(false);
            return;
        }
        let version = search_version.bump();
        search_loading.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if search_version.current() != version {
                return;
            }
            let local_loaded = discover_boards.peek().clone();
            let q_lower = query.trim().to_lowercase();
            let mut merged: Vec<Pinboard> = local_loaded
                .into_iter()
                .filter(|b| {
                    b.title.to_lowercase().contains(&q_lower)
                        || b.description
                            .as_ref()
                            .is_some_and(|d| d.to_lowercase().contains(&q_lower))
                        || b.tags.iter().any(|t| t.to_lowercase().contains(&q_lower))
                })
                .collect();
            let mut seen: std::collections::HashSet<String> =
                merged.iter().map(|b| b.a_tag.clone()).collect();
            if let Ok(remote) = pin_boards_store::search_pinboards_remote(&query, 40).await {
                for b in remote {
                    if seen.insert(b.a_tag.clone()) {
                        merged.push(b);
                    }
                }
            }
            if search_version.current() == version {
                search_results.set(Some(merged));
                search_loading.set(false);
            }
        });
    });

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let apply_wot = *wot_only.read() && wot_active;
    let is_searching = search_query.read().trim().len() >= 2;
    let cur_domain = *domain_filter.read();
    let cur_tab = *active_tab.read();

    let filter_board_list = |list: Vec<Pinboard>, check_wot: bool| -> Vec<Pinboard> {
        list.into_iter()
            .filter(|b| match cur_domain {
                DomainFilter::All => true,
                DomainFilter::Domain(dom) => b.domain_id() == dom,
                DomainFilter::Collaborative => b.collaborative,
            })
            .filter(|b| !check_wot || wot_store::is_known_or_trusted(&b.pubkey))
            .collect()
    };

    let visible_discover = {
        let base = if let Some(ref res) = *search_results.read() {
            res.clone()
        } else {
            discover_boards.read().clone()
        };
        filter_board_list(base, apply_wot)
    };
    let visible_following = filter_board_list(following_boards.read().clone(), false);
    let visible_my_boards = filter_board_list(my_boards.read().clone(), false);

    let handle_board_click = use_callback(move |board: Pinboard| {
        selected_board.set(Some(board));
        show_slideover.set(true);
    });
    let handle_zap_request = use_callback(move |board: Pinboard| {
        let pubkey_str = board.pubkey.clone();
        zap_board.set(Some(board));
        zap_author_metadata.set(None);
        show_zap_modal.set(true);
        spawn(async move {
            if let Ok(profile) = profiles::fetch_profile(pubkey_str.clone()).await {
                let m = profiles::profile_to_metadata(&profile);
                if zap_board.read().as_ref().map(|b| b.pubkey.as_str())
                    == Some(pubkey_str.as_str())
                {
                    zap_author_metadata.set(Some(m));
                }
            }
        });
    });
    let handle_slideover_close = use_callback(move |_: ()| show_slideover.set(false));
    let handle_zap_close = use_callback(move |_: ()| {
        show_zap_modal.set(false);
        zap_board.set(None);
        zap_author_metadata.set(None);
    });
    let handle_inspect_pin = use_callback(move |pair: (Pin, Option<PinMetadata>)| {
        inspected_pin.set(Some(pair));
    });
    let handle_pin_to_board = use_callback(move |req: PinToBoardRequest| {
        pin_to_board_request.set(Some(req));
    });
    let handle_inbox_deleted = use_callback(move |event_id: String| {
        inbox_pins.write().retain(|p| p.event_id != event_id);
        inbox_metadata.write().remove(&event_id);
    });

    #[allow(clippy::type_complexity)]
    let zap_modal_data: Option<(String, String, Option<String>, Option<String>, String)> = {
        if *show_zap_modal.read()
            && let Some(ref board) = *zap_board.read()
        {
            let metadata_opt = zap_author_metadata.read().clone();
            let author_name = metadata_opt
                .as_ref()
                .and_then(crate::stores::profiles::display_name_or_name)
                .unwrap_or_else(|| format_npub_short(&board.pubkey));
            let lud16 = metadata_opt.as_ref().and_then(|m| m.lud16.clone());
            let lud06 = metadata_opt.as_ref().and_then(|m| m.lud06.clone());
            Some((
                board.pubkey.clone(),
                author_name,
                lud16,
                lud06,
                board.event_id.clone(),
            ))
        } else {
            None
        }
    };

    let inbox_count = inbox_pins.read().len();

    rsx! {
        div { class: "min-h-screen",
            // Unified 2-row frosted sticky header (Design Guide §15)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto",
                    // Row 1: 52px primary bar
                    div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            h1 { class: "inline-flex items-center gap-2 text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                PinIcon { class: "w-5 h-5 text-primary shrink-0".to_string(), filled: true }
                                span { class: "truncate", "Pinboards" }
                            }
                        }

                        // Inline search (desktop/tablet)
                        div { class: "hidden sm:flex items-center relative flex-1 max-w-md mx-2",
                            SearchIcon { class: "absolute left-3 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-8 py-1.5 text-sm rounded-full border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40 transition",
                                r#type: "text",
                                placeholder: "Search boards (NIP-50 + local)...",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                            if *search_loading.read() {
                                div { class: "absolute right-3 w-3.5 h-3.5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            } else if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 p-0.5 rounded-full hover:bg-accent text-muted-foreground",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }

                        // Right utilities
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if cur_tab == PinboardsTab::Discover {
                                WotTogglePill {
                                    active: *wot_only.read(),
                                    on_toggle: move |_| wot_only.with_mut(|v| *v = !*v),
                                }
                            }
                            PublishQueueIndicator {}
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                title: "Refresh pinboards",
                                onclick: move |_| refresh_cb.call(()),
                                RefreshIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }

                    // Mobile search row
                    div { class: "sm:hidden px-3 pb-2",
                        div { class: "relative",
                            SearchIcon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-8 py-1.5 text-sm rounded-full border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                r#type: "text",
                                placeholder: "Search boards...",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 text-muted-foreground",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }

                    // Row 2: Tabs + Domain pill rail
                    div { class: "px-3 sm:px-5 flex items-center justify-between gap-3 border-t border-border/40 overflow-x-auto scrollbar-none",
                        nav { class: "flex items-center gap-1 shrink-0",
                            for (tab, label) in [
                                (PinboardsTab::Discover, "Discover"),
                                (PinboardsTab::Following, "Following"),
                                (PinboardsTab::MyBoards, "My Boards"),
                                (PinboardsTab::PinInbox, "Pin Inbox"),
                            ] {
                                {
                                    let is_active = cur_tab == tab;
                                    let hidden_for_guest = !is_logged_in && tab != PinboardsTab::Discover;
                                    if hidden_for_guest {
                                        rsx! {}
                                    } else {
                                        rsx! {
                                            button {
                                                key: "{label}",
                                                r#type: "button",
                                                class: if is_active {
                                                    "px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap cursor-pointer inline-flex items-center gap-1.5"
                                                } else {
                                                    "px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap cursor-pointer inline-flex items-center gap-1.5"
                                                },
                                                onclick: move |_| active_tab.set(tab),
                                                "{label}"
                                                if tab == PinboardsTab::PinInbox && inbox_count > 0 {
                                                    span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-primary/15 text-primary font-semibold",
                                                        "{inbox_count}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Domain filter pills (hidden on Pin Inbox tab)
                        if cur_tab != PinboardsTab::PinInbox {
                            div { class: "flex items-center gap-1.5 py-1.5 shrink-0",
                                button {
                                    r#type: "button",
                                    class: if cur_domain == DomainFilter::All {
                                        "px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 text-xs font-medium rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| domain_filter.set(DomainFilter::All),
                                    "All"
                                }
                                for preset in BOARD_DOMAIN_PRESETS.iter().filter(|p| p.id != BoardDomainId::General) {
                                    {
                                        let dom = preset.id;
                                        let is_sel = cur_domain == DomainFilter::Domain(dom);
                                        rsx! {
                                            button {
                                                key: "{preset.canonical_tag}",
                                                r#type: "button",
                                                class: if is_sel {
                                                    "px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                                } else {
                                                    "px-2.5 py-1 text-xs font-medium rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap cursor-pointer"
                                                },
                                                onclick: move |_| domain_filter.set(DomainFilter::Domain(dom)),
                                                "{preset.plural_name}"
                                            }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: if cur_domain == DomainFilter::Collaborative {
                                        "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| domain_filter.set(DomainFilter::Collaborative),
                                    UsersIcon { class: "w-3 h-3".to_string() }
                                    "Collaborative"
                                }
                            }
                        }
                    }
                }
            }

            // Body
            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 py-5 space-y-6",
                if cur_tab == PinboardsTab::Discover {
                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "pinboard",
                        plural: "pinboards",
                        sticky_top_class: None,
                        on_show: move |_| new_items.show.call(()),
                    }
                    if *discover_loading.read() {
                        PinBoardMosaicGrid {
                            boards: vec![],
                            loading: true,
                            skeleton_count: 12,
                            has_more: false,
                        }
                    } else if visible_discover.is_empty() {
                        div { class: "text-center py-16 text-muted-foreground space-y-2",
                            PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                            p { class: "text-sm font-medium text-foreground",
                                if is_searching {
                                    "No pinboards matched your search."
                                } else {
                                    "No pinboards found in this view."
                                }
                            }
                            if cur_domain != DomainFilter::All || apply_wot {
                                button {
                                    r#type: "button",
                                    class: "mt-2 px-4 py-1.5 text-xs font-semibold rounded-full bg-muted hover:bg-accent text-foreground cursor-pointer",
                                    onclick: move |_| {
                                        domain_filter.set(DomainFilter::All);
                                        wot_only.set(false);
                                    },
                                    "Reset filters"
                                }
                            }
                        }
                    } else {
                        PinBoardMosaicGrid {
                            boards: visible_discover,
                            on_board_click: Some(handle_board_click),
                            on_zap_request: Some(handle_zap_request),
                            loading: false,
                            on_load_more: Some(handle_load_more),
                            has_more: !is_searching && cur_domain == DomainFilter::All && *has_more.read(),
                            loading_more: *loading_more.read(),
                        }
                    }
                } else if cur_tab == PinboardsTab::Following {
                    if *following_loading.read() {
                        PinBoardMosaicGrid {
                            boards: vec![],
                            loading: true,
                            skeleton_count: 8,
                            has_more: false,
                        }
                    } else if visible_following.is_empty() {
                        div { class: "text-center py-16 text-muted-foreground space-y-2",
                            PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                            p { class: "text-sm font-medium text-foreground",
                                "No boards from people you follow yet."
                            }
                            p { class: "text-xs",
                                "Switch to Discover to explore public Trip Boards, Cookbooks, and Moodboards."
                            }
                        }
                    } else {
                        PinBoardMosaicGrid {
                            boards: visible_following,
                            on_board_click: Some(handle_board_click),
                            on_zap_request: Some(handle_zap_request),
                            loading: false,
                            has_more: false,
                        }
                    }
                } else if cur_tab == PinboardsTab::MyBoards {
                    div { class: "flex items-center justify-between",
                        p { class: "text-xs text-muted-foreground",
                            "Your Kind 30067 collections"
                        }
                        div { class: "flex items-center gap-2",
                            Link {
                                to: Route::UserPins {},
                                class: "px-3 py-1.5 text-xs font-medium rounded-full border border-border hover:bg-accent transition",
                                "All My Pins"
                            }
                            if *HAS_SIGNER.read() {
                                Link {
                                    to: Route::PinBoardNew {},
                                    class: "inline-flex items-center gap-1 px-3 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "New Board"
                                }
                            }
                        }
                    }
                    if *my_boards_loading.read() {
                        PinBoardMosaicGrid {
                            boards: vec![],
                            loading: true,
                            skeleton_count: 6,
                            has_more: false,
                        }
                    } else if visible_my_boards.is_empty() {
                        div { class: "text-center py-16 text-muted-foreground space-y-3",
                            PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                            p { class: "text-sm font-medium text-foreground",
                                "You haven't created any boards yet."
                            }
                            if *HAS_SIGNER.read() {
                                Link {
                                    to: Route::PinBoardNew {},
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 text-sm font-semibold bg-primary text-primary-foreground rounded-full",
                                    PlusIcon { class: "w-4 h-4".to_string() }
                                    "Create Your First Board"
                                }
                            }
                        }
                    } else {
                        PinBoardMosaicGrid {
                            boards: visible_my_boards,
                            on_board_click: Some(handle_board_click),
                            on_zap_request: Some(handle_zap_request),
                            loading: false,
                            has_more: false,
                        }
                    }
                } else {
                    // Pin Inbox: unboarded Kind 39067 pins awaiting filing
                    div { class: "flex items-center justify-between gap-3",
                        div {
                            h2 { class: "text-sm font-semibold text-foreground", "Pin Inbox" }
                            p { class: "text-xs text-muted-foreground",
                                "Quick-saved pins without a board yet. Open any item to file it onto a board."
                            }
                        }
                        if *HAS_SIGNER.read() {
                            Link {
                                to: Route::PinNew {},
                                class: "inline-flex items-center gap-1 px-3 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition shrink-0",
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                "New Pin"
                            }
                        }
                    }
                    if *inbox_loading.read() {
                        PinMosaicGrid { pins: vec![], loading: true, skeleton_count: 8, has_more: false }
                    } else if inbox_pins.read().is_empty() {
                        div { class: "text-center py-16 text-muted-foreground space-y-2",
                            PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                            p { class: "text-sm font-medium text-foreground", "Your Pin Inbox is clear" }
                            p { class: "text-xs",
                                "Save any item without selecting a board and it will land here for triage."
                            }
                        }
                    } else {
                        PinMosaicGrid {
                            pins: inbox_pins.read().clone(),
                            is_owner: true,
                            metadata_map: inbox_metadata.read().clone(),
                            loading: false,
                            has_more: false,
                            on_delete: handle_inbox_deleted,
                            on_pin_to_board: handle_pin_to_board,
                            on_inspect_pin: handle_inspect_pin,
                        }
                    }
                }
            }
        }

        if let Some(ref board) = *selected_board.read() {
            BoardSlideover {
                board: board.clone(),
                show: show_slideover,
                on_close: handle_slideover_close,
            }
        }
        if let Some((recipient_pubkey, recipient_name, lud16, lud06, event_id)) = zap_modal_data {
            ZapModal {
                recipient_pubkey,
                recipient_name,
                lud16,
                lud06,
                event_id: Some(event_id),
                on_close: handle_zap_close,
            }
        }
        if let Some((ref pin, ref meta)) = *inspected_pin.read() {
            PinDetailModal {
                pin: pin.clone(),
                metadata: meta.clone(),
                on_close: move |_| inspected_pin.set(None),
            }
        }
        if let Some(ref req) = *pin_to_board_request.read() {
            PinToBoardModal {
                reference: req.reference.clone(),
                content_type: req.content_type.clone(),
                title: req.title.clone(),
                image: req.image.clone(),
                geo: req.geo,
                domain_preset: req.domain_preset,
                on_close: move |_| pin_to_board_request.set(None),
            }
        }
    }
}
