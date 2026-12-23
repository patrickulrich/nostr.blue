//! User Pins & Pin Inbox Page (`/pinboards/pins`)
//! View, search, and triage all pinned content, unboarded Pin Inbox items, and personal boards.
use crate::components::board::item_selector::PinToBoardModal;
use crate::components::icons::{ArrowLeftIcon, PinIcon, PlusIcon, SearchIcon, XIcon};
use crate::components::{
    PinBoardMosaicGrid, PinDetailModal, PinMosaicGrid, PinToBoardRequest, PublishQueueIndicator,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::pin_boards_store::{self, Pin, PinMetadata, Pinboard};
use dioxus::prelude::*;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum UserPinsTab {
    #[default]
    Pins,
    Inbox,
    Boards,
}

#[component]
pub fn UserPins() -> Element {
    let mut active_tab = use_signal(|| UserPinsTab::Pins);
    let mut search_query = use_signal(String::new);
    let mut pins = use_signal(Vec::<Pin>::new);
    let mut boards = use_signal(Vec::<Pinboard>::new);
    let mut metadata_map = use_signal(HashMap::<String, PinMetadata>::new);
    let mut pins_loading = use_signal(|| true);
    let mut boards_loading = use_signal(|| true);
    let mut pin_to_board_request: Signal<Option<PinToBoardRequest>> = use_signal(|| None);
    let mut inspected_pin: Signal<Option<(Pin, Option<PinMetadata>)>> = use_signal(|| None);

    let handle_pin_to_board = use_callback(move |req: PinToBoardRequest| {
        pin_to_board_request.set(Some(req));
    });
    let handle_inspect_pin = use_callback(move |pair: (Pin, Option<PinMetadata>)| {
        inspected_pin.set(Some(pair));
    });
    let handle_pin_deleted = use_callback(move |event_id: String| {
        pins.write().retain(|p| p.event_id != event_id);
        metadata_map.write().remove(&event_id);
    });

    let is_authenticated = auth_store::get_pubkey().is_some();
    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        if !is_authenticated {
            pins_loading.set(false);
            boards_loading.set(false);
            return;
        }
        spawn(async move {
            match pin_boards_store::fetch_my_pins().await {
                Ok(user_pins) => {
                    let enriched = pin_boards_store::enrich_pins_metadata(&user_pins).await;
                    metadata_map.set(enriched);
                    pins.set(user_pins);
                }
                Err(e) => log::error!("Failed to fetch user pins: {}", e),
            }
            pins_loading.set(false);
        });
        spawn(async move {
            match pin_boards_store::fetch_my_pinboards().await {
                Ok(user_boards) => boards.set(user_boards),
                Err(e) => log::error!("Failed to fetch user boards: {}", e),
            }
            boards_loading.set(false);
        });
    });

    let filter_pins = |only_inbox: bool| -> Vec<Pin> {
        let query = search_query.read().trim().to_lowercase();
        let meta = metadata_map.read();
        pins.read()
            .iter()
            .filter(|p| !only_inbox || p.is_profile_pin())
            .filter(|p| {
                if query.len() < 2 {
                    return true;
                }
                p.title
                    .as_ref()
                    .is_some_and(|t| t.to_lowercase().contains(&query))
                    || p.content.to_lowercase().contains(&query)
                    || p.tags.iter().any(|t| t.to_lowercase().contains(&query))
                    || meta.get(&p.event_id).is_some_and(|m| {
                        m.title
                            .as_ref()
                            .is_some_and(|t| t.to_lowercase().contains(&query))
                            || m.summary
                                .as_ref()
                                .is_some_and(|s| s.to_lowercase().contains(&query))
                    })
            })
            .cloned()
            .collect()
    };

    let filtered_pins = filter_pins(false);
    let filtered_inbox = filter_pins(true);
    let filtered_boards: Vec<Pinboard> = {
        let query = search_query.read().trim().to_lowercase();
        if query.len() < 2 {
            boards.read().clone()
        } else {
            boards
                .read()
                .iter()
                .filter(|b| {
                    b.title.to_lowercase().contains(&query)
                        || b.description
                            .as_ref()
                            .is_some_and(|d| d.to_lowercase().contains(&query))
                        || b.tags.iter().any(|t| t.to_lowercase().contains(&query))
                })
                .cloned()
                .collect()
        }
    };

    let pins_count = pins.read().len();
    let inbox_count = pins.read().iter().filter(|p| p.is_profile_pin()).count();
    let boards_count = boards.read().len();

    if !is_authenticated {
        return rsx! {
            div { class: "min-h-screen flex items-center justify-center p-6",
                div { class: "text-center space-y-3 max-w-sm",
                    PinIcon { class: "w-12 h-12 mx-auto text-muted-foreground/40".to_string(), filled: false }
                    h1 { class: "text-xl font-bold", "My Pins" }
                    p { class: "text-sm text-muted-foreground",
                        "Sign in to view and organize your pinned items and boards."
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto",
                    div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            Link {
                                to: Route::PinBoardsHome {},
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                title: "Back to Pinboards",
                                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            }
                            h1 { class: "inline-flex items-center gap-2 text-base sm:text-lg font-bold tracking-tight truncate",
                                PinIcon { class: "w-5 h-5 text-primary shrink-0".to_string(), filled: true }
                                span { "My Pins" }
                            }
                        }

                        div { class: "hidden sm:flex items-center relative flex-1 max-w-sm mx-2",
                            SearchIcon { class: "absolute left-3 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-8 py-1.5 text-sm rounded-full border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                r#type: "text",
                                placeholder: "Filter your pins...",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 p-0.5 text-muted-foreground",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }

                        div { class: "flex items-center gap-2 shrink-0",
                            PublishQueueIndicator {}
                            if *HAS_SIGNER.read() {
                                Link {
                                    to: Route::PinNew {},
                                    class: "inline-flex items-center gap-1 px-3 py-1.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-full text-xs font-semibold transition",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "New Pin"
                                }
                            }
                        }
                    }

                    div { class: "px-3 sm:px-5 flex items-center gap-1 border-t border-border/40",
                        for (tab, label, count) in [
                            (UserPinsTab::Pins, "All Pins", pins_count),
                            (UserPinsTab::Inbox, "Pin Inbox", inbox_count),
                            (UserPinsTab::Boards, "My Boards", boards_count),
                        ] {
                            {
                                let is_active = *active_tab.read() == tab;
                                rsx! {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if is_active {
                                            "px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary inline-flex items-center gap-1.5 cursor-pointer"
                                        } else {
                                            "px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent inline-flex items-center gap-1.5 cursor-pointer"
                                        },
                                        onclick: move |_| active_tab.set(tab),
                                        "{label}"
                                        span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-muted text-muted-foreground",
                                            "{count}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 py-5",
                match *active_tab.read() {
                    UserPinsTab::Pins => rsx! {
                        if *pins_loading.read() {
                            PinMosaicGrid { pins: vec![], loading: true, skeleton_count: 12, has_more: false }
                        } else if filtered_pins.is_empty() {
                            div { class: "text-center py-12 text-muted-foreground space-y-2",
                                p { class: "text-sm font-medium text-foreground",
                                    if search_query.read().len() >= 2 {
                                        "No pins matched your filter."
                                    } else {
                                        "You haven't pinned anything yet."
                                    }
                                }
                                if search_query.read().len() < 2 {
                                    Link {
                                        to: Route::PinNew {},
                                        class: "inline-flex items-center gap-1.5 mt-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold",
                                        PlusIcon { class: "w-4 h-4".to_string() }
                                        "Create Your First Pin"
                                    }
                                }
                            }
                        } else {
                            PinMosaicGrid {
                                pins: filtered_pins,
                                is_owner: true,
                                metadata_map: metadata_map.read().clone(),
                                loading: false,
                                has_more: false,
                                on_delete: handle_pin_deleted,
                                on_pin_to_board: handle_pin_to_board,
                                on_inspect_pin: handle_inspect_pin,
                            }
                        }
                    },
                    UserPinsTab::Inbox => rsx! {
                        if *pins_loading.read() {
                            PinMosaicGrid { pins: vec![], loading: true, skeleton_count: 8, has_more: false }
                        } else if filtered_inbox.is_empty() {
                            div { class: "text-center py-12 text-muted-foreground space-y-2",
                                PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                                p { class: "text-sm font-medium text-foreground", "Your Pin Inbox is empty" }
                                p { class: "text-xs", "Unboarded quick-saves show up here until you assign them to a board." }
                            }
                        } else {
                            PinMosaicGrid {
                                pins: filtered_inbox,
                                is_owner: true,
                                metadata_map: metadata_map.read().clone(),
                                loading: false,
                                has_more: false,
                                on_delete: handle_pin_deleted,
                                on_pin_to_board: handle_pin_to_board,
                                on_inspect_pin: handle_inspect_pin,
                            }
                        }
                    },
                    UserPinsTab::Boards => rsx! {
                        if *boards_loading.read() {
                            PinBoardMosaicGrid {
                                boards: vec![],
                                loading: true,
                                skeleton_count: 8,
                                has_more: false,
                            }
                        } else if filtered_boards.is_empty() {
                            div { class: "text-center py-12 text-muted-foreground space-y-2",
                                p { class: "text-sm font-medium text-foreground",
                                    if search_query.read().len() >= 2 {
                                        "No boards matched your filter."
                                    } else {
                                        "You haven't created any boards yet."
                                    }
                                }
                                if search_query.read().len() < 2 {
                                    Link {
                                        to: Route::PinBoardNew {},
                                        class: "inline-flex items-center gap-1.5 mt-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold",
                                        PlusIcon { class: "w-4 h-4".to_string() }
                                        "Create Your First Board"
                                    }
                                }
                            }
                        } else {
                            PinBoardMosaicGrid { boards: filtered_boards, loading: false, has_more: false }
                        }
                    },
                }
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
        if let Some((ref pin, ref meta)) = *inspected_pin.read() {
            PinDetailModal {
                pin: pin.clone(),
                metadata: meta.clone(),
                on_close: move |_| inspected_pin.set(None),
            }
        }
    }
}
