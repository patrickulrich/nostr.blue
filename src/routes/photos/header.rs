//! Unified single-row sticky header for `/photos` (replaces both the duplicate
//! mobile layout bar and the legacy emoji dropdown header).
//!
//! Includes:
//! - Mobile avatar drawer trigger (`< lg`)
//! - Circle / Feed selector popover (`Following`, `Close Friends`, NIP-51 People
//!   Lists, `Around Me`, `Discover`, Favorite Relays, `Manage Close Friends`)
//! - `Journal | Grid` view-mode segmented switch
//! - Mobile publish-queue indicator (`< lg`)
//! - Crisp SVG `RefreshIcon` button (refreshes photos + stories in parallel)

use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::close_friends::CLOSE_FRIENDS_D_TAG;

use super::loader::PhotosFeedSource;
use crate::components::icons::{
    CameraIcon, CheckIcon, ChevronDownIcon, CompassIcon, GlobeIcon, GridIcon, HashIcon, ListIcon,
    MapPinIcon, RefreshIcon, SettingsIcon, SpinnerIcon, StarFilledIcon, UsersIcon,
};
use crate::components::{PopoverBackdrop, PublishQueueIndicator, WotTogglePill};
use crate::hooks::UserList;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::close_friends_store::CLOSE_FRIENDS_MEMBERS;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::relay;
use crate::stores::ui::settings_store::{update_photos_view_mode, PhotosViewMode};

#[component]
pub fn PhotosHeader(
    active_source: PhotosFeedSource,
    view_mode: PhotosViewMode,
    loading: bool,
    wot_only: bool,
    people_lists: Vec<UserList>,
    on_select_source: EventHandler<PhotosFeedSource>,
    on_change_view_mode: EventHandler<PhotosViewMode>,
    on_toggle_wot: EventHandler<()>,
    on_refresh: EventHandler<()>,
    on_open_close_friends: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let cf_count = CLOSE_FRIENDS_MEMBERS.read().len();
    let favorite_relays = relay::nip65::FAVORITE_RELAYS.read().clone();

    let mut menu_open = use_signal(|| false);
    let mut locating = use_signal(|| false);

    // Filter to NIP-51 named people lists (kind 30000), excluding the private
    // close-friends follow set which has its own first-class emerald row.
    let circles: Vec<UserList> = people_lists
        .into_iter()
        .filter(|l| {
            l.kind == nostrblue_protocol::close_friends::KIND_FOLLOW_SET
                && l.identifier != CLOSE_FRIENDS_D_TAG
        })
        .collect();

    let is_cf_active = matches!(active_source, PhotosFeedSource::CloseFriends);
    let active_label = active_source.label();

    let trigger_around_me = move |_| {
        if *locating.peek() {
            return;
        }
        locating.set(true);
        menu_open.set(false);
        spawn(async move {
            match crate::platform::geolocation::get_current_position().await {
                Ok((lat, lon)) => {
                    match geohash::encode(geohash::Coord { x: lon, y: lat }, 4) {
                        Ok(gh) => {
                            let label = nostrblue_services_api::geocoding::reverse_geocode_city(
                                lat, lon,
                            )
                            .await
                            .ok()
                            .flatten()
                            .map(|g| g.city.filter(|c| !c.trim().is_empty()).unwrap_or(g.display_name))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| gh.clone());
                            on_select_source.call(PhotosFeedSource::AroundMe {
                                geohash: gh,
                                label,
                            });
                        }
                        Err(e) => {
                            toast.error(format!("Location encoding failed: {e}"), ToastOptions::new());
                        }
                    }
                }
                Err(e) => {
                    toast.error(format!("Location unavailable: {e}"), ToastOptions::new());
                }
            }
            locating.set(false);
        });
    };

    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                // Left: mobile drawer avatar + Circle selector trigger
                div { class: "flex items-center gap-2 min-w-0",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    div { class: "relative min-w-0",
                        button {
                            r#type: "button",
                            class: if is_cf_active {
                                "inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 hover:bg-emerald-500/20 transition text-sm font-semibold max-w-[220px] sm:max-w-[280px] cursor-pointer"
                            } else {
                                "inline-flex items-center gap-2 px-2.5 py-1.5 rounded-full hover:bg-accent transition text-sm sm:text-base font-semibold text-foreground max-w-[220px] sm:max-w-[280px] cursor-pointer"
                            },
                            aria_haspopup: "menu",
                            aria_expanded: "{menu_open}",
                            onclick: move |_| menu_open.with_mut(|o| *o = !*o),
                            match &active_source {
                                PhotosFeedSource::CloseFriends => rsx! {
                                    StarFilledIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                },
                                PhotosFeedSource::AroundMe { .. } => rsx! {
                                    MapPinIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                },
                                PhotosFeedSource::Hashtag(_) => rsx! {
                                    HashIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                },
                                PhotosFeedSource::Discover => rsx! {
                                    CompassIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                },
                                _ => rsx! {
                                    CameraIcon { class: "w-4 h-4 text-foreground shrink-0".to_string() }
                                },
                            }
                            span { class: "truncate", "{active_label}" }
                            ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        }

                        if *menu_open.read() {
                            PopoverBackdrop {
                                on_close: move |_| menu_open.set(false),
                            }
                            div {
                                class: "absolute left-0 mt-2 w-72 max-h-[72vh] overflow-y-auto scrollbar-styled bg-background border border-border rounded-2xl shadow-xl z-50 py-1.5",
                                role: "menu",
                                aria_label: "Choose photo circle",

                                // Core feeds
                                div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                    "Circles & Feeds"
                                }
                                CircleMenuRow {
                                    label: "Following".to_string(),
                                    subtitle: "Moments from people you follow".to_string(),
                                    selected: matches!(active_source, PhotosFeedSource::Following),
                                    accent_emerald: false,
                                    badge: None,
                                    icon: rsx! { UsersIcon { class: "w-4 h-4".to_string() } },
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        on_select_source.call(PhotosFeedSource::Following);
                                    },
                                }
                                if has_signer {
                                    CircleMenuRow {
                                        label: "Close Friends".to_string(),
                                        subtitle: "End-to-end encrypted private moments".to_string(),
                                        selected: matches!(active_source, PhotosFeedSource::CloseFriends),
                                        accent_emerald: true,
                                        badge: (cf_count > 0).then(|| cf_count.to_string()),
                                        icon: rsx! { StarFilledIcon { class: "w-4 h-4 text-emerald-500".to_string() } },
                                        onclick: move |_| {
                                            menu_open.set(false);
                                            on_select_source.call(PhotosFeedSource::CloseFriends);
                                        },
                                    }
                                }
                                CircleMenuRow {
                                    label: "Discover".to_string(),
                                    subtitle: "Photography across Nostr".to_string(),
                                    selected: matches!(active_source, PhotosFeedSource::Discover),
                                    accent_emerald: false,
                                    badge: None,
                                    icon: rsx! { CompassIcon { class: "w-4 h-4".to_string() } },
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        on_select_source.call(PhotosFeedSource::Discover);
                                    },
                                }
                                CircleMenuRow {
                                    label: if *locating.read() {
                                        "Locating...".to_string()
                                    } else {
                                        "Around Me".to_string()
                                    },
                                    subtitle: "Geotagged moments near your area".to_string(),
                                    selected: matches!(active_source, PhotosFeedSource::AroundMe { .. }),
                                    accent_emerald: false,
                                    badge: None,
                                    icon: rsx! { MapPinIcon { class: "w-4 h-4".to_string() } },
                                    onclick: trigger_around_me,
                                }

                                // NIP-51 People Lists ("Your Circles")
                                if !circles.is_empty() {
                                    div { class: "my-1.5 border-t border-border/70" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Your Circles"
                                    }
                                    for list in circles.iter() {
                                        {
                                            let l_clone = list.clone();
                                            let is_sel = matches!(
                                                &active_source,
                                                PhotosFeedSource::PeopleList(cur) if cur.id == list.id
                                            );
                                            let count = list.total_member_count.unwrap_or_else(|| {
                                                list.tags
                                                    .iter()
                                                    .filter(|t| t.kind() == "p")
                                                    .count()
                                            });
                                            rsx! {
                                                CircleMenuRow {
                                                    key: "{list.id}",
                                                    label: list.name.clone(),
                                                    subtitle: format!("{count} people"),
                                                    selected: is_sel,
                                                    accent_emerald: false,
                                                    badge: None,
                                                    icon: rsx! { UsersIcon { class: "w-4 h-4".to_string() } },
                                                    onclick: move |_| {
                                                        menu_open.set(false);
                                                        on_select_source.call(PhotosFeedSource::PeopleList(Box::new(l_clone.clone())));
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }

                                // Favorite relays
                                if !favorite_relays.is_empty() {
                                    div { class: "my-1.5 border-t border-border/70" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Favorite Relays"
                                    }
                                    for url in favorite_relays.iter().take(6) {
                                        {
                                            let u_clone = url.clone();
                                            let is_sel = matches!(
                                                &active_source,
                                                PhotosFeedSource::Relay(cur) if cur == url
                                            );
                                            let short = url
                                                .trim_start_matches("wss://")
                                                .trim_start_matches("ws://")
                                                .trim_end_matches('/')
                                                .to_string();
                                            rsx! {
                                                CircleMenuRow {
                                                    key: "{url}",
                                                    label: short,
                                                    subtitle: "Relay photo stream".to_string(),
                                                    selected: is_sel,
                                                    accent_emerald: false,
                                                    badge: None,
                                                    icon: rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                                                    onclick: move |_| {
                                                        menu_open.set(false);
                                                        on_select_source.call(PhotosFeedSource::Relay(u_clone.clone()));
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }

                                // Manage Close Friends action
                                if has_signer {
                                    div { class: "my-1.5 border-t border-border/70" }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "w-full px-3.5 py-2.5 flex items-center gap-2.5 text-sm font-medium text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 transition cursor-pointer",
                                        onclick: move |_| {
                                            menu_open.set(false);
                                            on_open_close_friends.call(());
                                        },
                                        SettingsIcon { class: "w-4 h-4".to_string() }
                                        span { "Manage Close Friends..." }
                                    }
                                }
                            }
                        }
                    }
                }

                // Right: WoT pill (open feeds), Journal | Grid switch, mobile PublishQueueIndicator, SVG Refresh
                div { class: "flex items-center gap-1.5 shrink-0",
                    if active_source.is_open_feed() {
                        WotTogglePill {
                            active: wot_only,
                            compact: true,
                            on_toggle: move |_| on_toggle_wot.call(()),
                        }
                    }
                    div {
                        class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                        role: "group",
                        aria_label: "Photos layout",
                        button {
                            r#type: "button",
                            class: if view_mode == PhotosViewMode::Journal {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            aria_pressed: "{view_mode == PhotosViewMode::Journal}",
                            title: "Journal view",
                            onclick: move |_| {
                                if view_mode != PhotosViewMode::Journal {
                                    on_change_view_mode.call(PhotosViewMode::Journal);
                                    spawn(update_photos_view_mode(PhotosViewMode::Journal));
                                }
                            },
                            ListIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Journal" }
                        }
                        button {
                            r#type: "button",
                            class: if view_mode == PhotosViewMode::Grid {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            aria_pressed: "{view_mode == PhotosViewMode::Grid}",
                            title: "Grid view",
                            onclick: move |_| {
                                if view_mode != PhotosViewMode::Grid {
                                    on_change_view_mode.call(PhotosViewMode::Grid);
                                    spawn(update_photos_view_mode(PhotosViewMode::Grid));
                                }
                            },
                            GridIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Grid" }
                        }
                    }

                    div { class: "lg:hidden",
                        PublishQueueIndicator {}
                    }

                    button {
                        r#type: "button",
                        class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 cursor-pointer",
                        disabled: loading,
                        aria_label: "Refresh photos and stories",
                        title: "Refresh",
                        onclick: move |_| on_refresh.call(()),
                        if loading {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CircleMenuRow(
    label: String,
    subtitle: String,
    selected: bool,
    accent_emerald: bool,
    badge: Option<String>,
    icon: Element,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    let row_bg = if selected {
        if accent_emerald {
            "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
        } else {
            "bg-accent text-foreground"
        }
    } else {
        "hover:bg-accent/70 text-foreground"
    };

    rsx! {
        button {
            r#type: "button",
            role: "menuitemradio",
            aria_checked: "{selected}",
            class: "w-full px-3.5 py-2 flex items-center gap-3 text-left transition cursor-pointer {row_bg}",
            onclick: move |e| onclick.call(e),
            div { class: "shrink-0 text-muted-foreground", {icon} }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5",
                    span { class: "text-sm font-medium truncate", "{label}" }
                    if let Some(b) = badge {
                        span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 tabular-nums",
                            "{b}"
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
            }
            if selected {
                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
            }
        }
    }
}
