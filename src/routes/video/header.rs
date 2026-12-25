//! Unified 2-row sticky header for `/videos` matching `docs/ui-design-system.md`:
//! - Row 1 (`52px`): MobileMenuAvatarTrigger (`< lg`), Source Switcher popover
//!   (`Following`, `Discover`, People Lists, NIP-51 Kind 30005 Video Lists,
//!   Favorite Relays), inline search/filter input, 1-tap `WotTogglePill`,
//!   `PublishQueueIndicator`, and crisp SVG `RefreshIcon` (zero redundant `+`).
//! - Row 2 (`40px`): Horizontal pill rail (`All` · `Videos` · `Shorts` · `Live [count]`)
//!   + dynamic `#hashtag` topic chips.

use crate::components::icons::{
    CheckIcon, ChevronDownIcon, CompassIcon, FilmIcon, GlobeIcon, HashIcon, ListIcon, RefreshIcon,
    SearchIcon, SpinnerIcon, UsersIcon, VideoIcon, XIcon,
};
use crate::components::{PopoverBackdrop, PublishQueueIndicator, WotTogglePill};
use crate::hooks::UserList;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::video::video_feed::VideoHubSource;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::relay;
use crate::stores::video_store::VideoCurationSet;
use crate::utils::list_encryption::get_all_list_members;
use dioxus::prelude::*;
use nostrblue_protocol::close_friends::CLOSE_FRIENDS_D_TAG;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoHubTab {
    All,
    Videos,
    Shorts,
    Live,
}

impl VideoHubTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Videos => "Videos",
            Self::Shorts => "Shorts",
            Self::Live => "Live",
        }
    }
}

#[component]
pub fn VideoHubHeader(
    active_source: VideoHubSource,
    active_tab: VideoHubTab,
    live_count: usize,
    loading: bool,
    wot_only: bool,
    search_query: Signal<String>,
    people_lists: Vec<UserList>,
    video_lists: Vec<VideoCurationSet>,
    topic_tags: Vec<String>,
    on_select_source: EventHandler<VideoHubSource>,
    on_select_tab: EventHandler<VideoHubTab>,
    on_toggle_wot: EventHandler<()>,
    on_refresh: EventHandler<()>,
) -> Element {
    let mut menu_open = use_signal(|| false);
    let mut mobile_search_expanded = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let favorite_relays = relay::nip65::FAVORITE_RELAYS.read().clone();

    let circles: Vec<UserList> = people_lists
        .into_iter()
        .filter(|l| {
            l.kind == nostrblue_protocol::close_friends::KIND_FOLLOW_SET
                && l.identifier != CLOSE_FRIENDS_D_TAG
        })
        .collect();

    let active_label = active_source.label();
    let show_wot_pill = active_source.is_open_feed();
    let query_val = search_query.read().clone();

    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
            div { class: "max-w-[1600px] mx-auto",
                // Row 1: 52px primary bar
                div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    // Left: Mobile drawer avatar + Source Switcher
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "relative min-w-0",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-2.5 py-1.5 rounded-full hover:bg-accent transition text-sm sm:text-base font-semibold text-foreground max-w-[200px] sm:max-w-[260px] cursor-pointer",
                                aria_haspopup: "menu",
                                aria_expanded: "{menu_open}",
                                onclick: move |_| menu_open.with_mut(|o| *o = !*o),
                                match &active_source {
                                    VideoHubSource::Discover => rsx! {
                                        CompassIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    },
                                    VideoHubSource::PeopleList { .. } => rsx! {
                                        UsersIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    },
                                    VideoHubSource::VideoList { .. } => rsx! {
                                        FilmIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    },
                                    VideoHubSource::Relay { .. } => rsx! {
                                        GlobeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    },
                                    VideoHubSource::Hashtag(_) => rsx! {
                                        HashIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    },
                                    VideoHubSource::Following => rsx! {
                                        VideoIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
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
                                    aria_label: "Choose video feed source",
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Video Feeds"
                                    }
                                    if has_signer {
                                        SourceMenuRow {
                                            label: "Following".to_string(),
                                            subtitle: "Videos, shorts & live from follows".to_string(),
                                            selected: matches!(active_source, VideoHubSource::Following),
                                            icon: rsx! { UsersIcon { class: "w-4 h-4".to_string() } },
                                            onclick: move |_| {
                                                menu_open.set(false);
                                                on_select_source.call(VideoHubSource::Following);
                                            },
                                        }
                                    }
                                    SourceMenuRow {
                                        label: "Discover".to_string(),
                                        subtitle: "Videos & shorts across Nostr".to_string(),
                                        selected: matches!(active_source, VideoHubSource::Discover),
                                        icon: rsx! { CompassIcon { class: "w-4 h-4".to_string() } },
                                        onclick: move |_| {
                                            menu_open.set(false);
                                            on_select_source.call(VideoHubSource::Discover);
                                        },
                                    }

                                    if !video_lists.is_empty() {
                                        div { class: "my-1.5 border-t border-border/70" }
                                        div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Your Video Lists"
                                        }
                                        for set in video_lists.iter() {
                                            {
                                                let set_clone = set.clone();
                                                let is_sel = matches!(
                                                    &active_source,
                                                    VideoHubSource::VideoList { naddr, .. } if naddr == &set.naddr
                                                );
                                                rsx! {
                                                    SourceMenuRow {
                                                        key: "vl-{set.naddr}",
                                                        label: set.title.clone(),
                                                        subtitle: format!("{} videos", set.total_items()),
                                                        selected: is_sel,
                                                        icon: rsx! { FilmIcon { class: "w-4 h-4".to_string() } },
                                                        onclick: move |_| {
                                                            menu_open.set(false);
                                                            on_select_source.call(VideoHubSource::VideoList {
                                                                naddr: set_clone.naddr.clone(),
                                                                title: set_clone.title.clone(),
                                                                coords: set_clone.video_coords.clone(),
                                                                event_ids: set_clone.video_event_ids.clone(),
                                                            });
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if !circles.is_empty() {
                                        div { class: "my-1.5 border-t border-border/70" }
                                        div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "People Lists"
                                        }
                                        for list in circles.iter() {
                                            {
                                                let list_clone = list.clone();
                                                let is_sel = matches!(
                                                    &active_source,
                                                    VideoHubSource::PeopleList { id, .. } if id == &list.id
                                                );
                                                let count = list.total_member_count.unwrap_or_else(|| {
                                                    list.tags.iter().filter(|t| t.kind() == "p").count()
                                                });
                                                rsx! {
                                                    SourceMenuRow {
                                                        key: "pl-{list.id}",
                                                        label: list.name.clone(),
                                                        subtitle: format!("{count} people"),
                                                        selected: is_sel,
                                                        icon: rsx! { ListIcon { class: "w-4 h-4".to_string() } },
                                                        onclick: move |_| {
                                                            menu_open.set(false);
                                                            let l = list_clone.clone();
                                                            spawn(async move {
                                                                let members = get_all_list_members(&l.event)
                                                                    .await
                                                                    .unwrap_or_default()
                                                                    .into_iter()
                                                                    .map(|pk| pk.to_hex())
                                                                    .collect();
                                                                on_select_source.call(VideoHubSource::PeopleList {
                                                                    id: l.id,
                                                                    name: l.name,
                                                                    authors: members,
                                                                });
                                                            });
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if !favorite_relays.is_empty() {
                                        div { class: "my-1.5 border-t border-border/70" }
                                        div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Favorite Relays"
                                        }
                                        for url in favorite_relays.iter().take(6) {
                                            {
                                                let u = url.clone();
                                                let short = url
                                                    .trim_start_matches("wss://")
                                                    .trim_start_matches("ws://")
                                                    .trim_end_matches('/')
                                                    .to_string();
                                                let is_sel = matches!(
                                                    &active_source,
                                                    VideoHubSource::Relay { url: cur, .. } if cur == url
                                                );
                                                rsx! {
                                                    SourceMenuRow {
                                                        key: "rel-{url}",
                                                        label: short.clone(),
                                                        subtitle: "Relay video feed".to_string(),
                                                        selected: is_sel,
                                                        icon: rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                                                        onclick: move |_| {
                                                            menu_open.set(false);
                                                            on_select_source.call(VideoHubSource::Relay {
                                                                url: u.clone(),
                                                                label: short.clone(),
                                                            });
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Center: Inline search/filter pill on md+
                    div { class: "hidden md:flex flex-1 max-w-sm mx-2",
                        div { class: "relative w-full",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/60 border border-border/60 text-sm placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary/35 focus:bg-background transition",
                                placeholder: "Filter videos, creators, #tags...",
                                value: "{query_val}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !query_val.is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear filter",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }

                    // Right: mobile search icon, 1-tap WoT pill, PublishQueueIndicator, Refresh
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            aria_label: "Filter videos",
                            class: "md:hidden p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| mobile_search_expanded.with_mut(|v| *v = !*v),
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        if show_wot_pill {
                            WotTogglePill {
                                active: wot_only,
                                compact: true,
                                on_toggle: move |_| on_toggle_wot.call(()),
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh videos",
                            title: "Refresh all shelves",
                            disabled: loading,
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                            onclick: move |_| on_refresh.call(()),
                            if loading {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            } else {
                                RefreshIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }

                // Expandable mobile filter bar
                if *mobile_search_expanded.read() {
                    div { class: "md:hidden px-3 pb-2",
                        div { class: "relative w-full",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/60 border border-border/60 text-sm placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary/35",
                                placeholder: "Filter videos, creators, #tags...",
                                value: "{query_val}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !query_val.is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear filter",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Row 2: 40px horizontal pill rail + dynamic #hashtag chips
                div { class: "h-[40px] px-3 sm:px-5 flex items-center gap-1.5 overflow-x-auto scrollbar-hide border-t border-border/40",
                    for pill in [
                        VideoHubTab::All,
                        VideoHubTab::Videos,
                        VideoHubTab::Shorts,
                        VideoHubTab::Live,
                    ] {
                        button {
                            key: "tab-{pill.label()}",
                            r#type: "button",
                            class: if active_tab == pill {
                                "px-3 py-1 rounded-full text-xs sm:text-sm font-semibold bg-foreground text-background whitespace-nowrap transition cursor-pointer shrink-0"
                            } else {
                                "px-3 py-1 rounded-full text-xs sm:text-sm font-medium bg-muted/70 text-muted-foreground hover:bg-accent hover:text-foreground whitespace-nowrap transition cursor-pointer shrink-0"
                            },
                            onclick: move |_| on_select_tab.call(pill),
                            if pill == VideoHubTab::Live {
                                span { class: "inline-flex items-center gap-1.5",
                                    span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                                    span { "{pill.label()}" }
                                    if live_count > 0 {
                                        span { class: "text-[11px] opacity-80 tabular-nums", "{live_count}" }
                                    }
                                }
                            } else {
                                "{pill.label()}"
                            }
                        }
                    }

                    if !topic_tags.is_empty() {
                        span { class: "h-4 w-px bg-border/70 mx-1 shrink-0" }
                        for tag in topic_tags.iter() {
                            {
                                let is_tag_active = matches!(
                                    &active_source,
                                    VideoHubSource::Hashtag(cur) if cur.eq_ignore_ascii_case(tag)
                                );
                                let tag_clone = tag.clone();
                                rsx! {
                                    button {
                                        key: "topic-{tag}",
                                        r#type: "button",
                                        class: if is_tag_active {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap transition cursor-pointer shrink-0"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/50 text-muted-foreground hover:bg-accent hover:text-foreground whitespace-nowrap transition cursor-pointer shrink-0"
                                        },
                                        onclick: move |_| {
                                            if is_tag_active {
                                                on_select_source.call(VideoHubSource::Discover);
                                            } else {
                                                on_select_source.call(VideoHubSource::Hashtag(tag_clone.clone()));
                                            }
                                        },
                                        "#{tag}"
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

#[component]
fn SourceMenuRow(
    label: String,
    subtitle: String,
    selected: bool,
    icon: Element,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            role: "menuitem",
            class: "w-full px-3 py-2 flex items-center gap-2.5 text-left hover:bg-accent transition cursor-pointer",
            onclick: move |e| onclick.call(e),
            div { class: "w-7 h-7 rounded-lg bg-muted/80 flex items-center justify-center shrink-0 text-foreground",
                {icon}
            }
            div { class: "min-w-0 flex-1",
                p { class: "text-sm font-medium truncate text-foreground", "{label}" }
                p { class: "text-[11px] text-muted-foreground truncate", "{subtitle}" }
            }
            if selected {
                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
            }
        }
    }
}
