//! Public Chats Hub (`/chats`, NIP-28 Kind 40/41 + NIP-51 Kind 10005).
//!
//! Features:
//! - Unified `52px` frosted header (`has_custom_mobile_header`, zero redundant page `+` button)
//! - `My Chats | Discover` switcher (hydrated from NIP-51 `kind:10005`) + `WotTogglePill`
//! - Calm dismissible legacy notice explaining NIP-28 is unmoderated and pointing to `/groups`
//! - `#category` filter rail derived from `t` tags + debounced local/NIP-50 search
//! - Batched `kind:41` metadata overlay + `profile_prefetch` + `WotAuthorCue` + `NoteFollowReportBanner`

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    CheckIcon, GlobeIcon, HashIcon, InfoIcon, PlusIcon, RefreshIcon, SearchIcon, UsersIcon, XIcon,
};
use crate::components::{
    ClientInitializing, LoadMoreNotice, NoteFollowReportBanner, UserAvatar, WotAuthorCue,
    WotTogglePill,
};
use crate::hooks::{use_author_metadata, use_paginated_feed, use_stale_guard, FeedPage, Paint};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::social::channel_store::{
    self, batch_fetch_channel_metadata, fetch_channels_by_ids, fetch_channels_page,
    fetch_user_public_chats, get_channel_effective_info_tracked, is_public_chat_joined_tracked,
    join_public_chat, leave_public_chat, search_channels, Channel, USER_PUBLIC_CHATS,
    USER_PUBLIC_CHATS_LOADED,
};
use crate::stores::social::wot_store;
use crate::stores::profiles;
use crate::utils::{is_valid_http_url, profile_prefetch, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

const PAGE_SIZE: usize = 45;
const BANNER_DISMISSED_KEY: &str = "nostr_blue_chats_nip28_banner_dismissed";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChatsTab {
    MyChats,
    Discover,
}

#[derive(Clone, PartialEq, Eq)]
struct ChatsQueryKey {
    refresh: u64,
}

fn channels_page(items: Vec<Channel>) -> FeedPage<Channel> {
    FeedPage::sized(items, |c| c.created_at, PAGE_SIZE)
}

#[component]
pub fn Chats() -> Element {
    let has_signer = *HAS_SIGNER.read();
    let relays_applied = *USER_RELAYS_APPLIED.read();
    let client_ready = *CLIENT_INITIALIZED.read();

    let mut active_tab = use_signal(move || {
        if *HAS_SIGNER.peek() {
            ChatsTab::MyChats
        } else {
            ChatsTab::Discover
        }
    });
    let mut wot_only = use_signal(|| false);
    let mut selected_category = use_signal(|| None::<String>);
    let mut show_search = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<Channel>>);
    let mut search_loading = use_signal(|| false);
    let search_guard = use_stale_guard();
    let refresh_guard = use_stale_guard();

    let mut my_channels = use_signal(Vec::<Channel>::new);
    let mut my_loading = use_signal(|| false);
    let my_guard = use_stale_guard();

    let mut banner_dismissed = use_signal(|| {
        crate::platform::storage::get::<bool>(BANNER_DISMISSED_KEY).unwrap_or(false)
    });

    // Reset to Discover when logged out
    use_effect(move || {
        if !*HAS_SIGNER.read() && *active_tab.peek() == ChatsTab::MyChats {
            active_tab.set(ChatsTab::Discover);
        }
    });

    // Hydrate user's NIP-51 kind:10005 Public Chats + kind:43/44 moderation lists once ready
    let my_refresh = refresh_guard.track();
    use_effect(use_reactive(
        (&client_ready, &has_signer, &relays_applied, &my_refresh),
        move |(ready, signed_in, applied, _rev)| {
            if !ready || !signed_in || !applied {
                return;
            }
            let stamp = my_guard.bump();
            my_loading.set(true);
            spawn(async move {
                let (chats_res, ()) = futures::join!(
                    fetch_user_public_chats(),
                    channel_store::fetch_channel_moderation_lists(),
                );
                let ids = match chats_res {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("Failed to fetch kind:10005 public chats: {e}");
                        USER_PUBLIC_CHATS.peek().clone()
                    }
                };
                if my_guard.is_stale(stamp) {
                    return;
                }
                if ids.is_empty() {
                    my_channels.set(Vec::new());
                    my_loading.set(false);
                    return;
                }
                match fetch_channels_by_ids(&ids).await {
                    Ok(chs) => {
                        if my_guard.is_stale(stamp) {
                            return;
                        }
                        let pubkeys: Vec<PublicKey> = chs
                            .iter()
                            .filter_map(|c| PublicKey::from_hex(&c.pubkey).ok())
                            .collect();
                        my_channels.set(chs.clone());
                        my_loading.set(false);
                        batch_fetch_channel_metadata(&chs).await;
                        profile_prefetch::prefetch_pubkeys(pubkeys).await;
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch joined channels: {e}");
                        if !my_guard.is_stale(stamp) {
                            my_loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    // Keep My Chats cards in sync when USER_PUBLIC_CHATS changes via join/leave taps
    use_effect(move || {
        let joined_ids = USER_PUBLIC_CHATS.read().clone();
        let loaded = *USER_PUBLIC_CHATS_LOADED.read();
        if !loaded {
            return;
        }
        let stamp = my_guard.bump();
        spawn(async move {
            if joined_ids.is_empty() {
                if !my_guard.is_stale(stamp) {
                    my_channels.set(Vec::new());
                    my_loading.set(false);
                }
                return;
            }
            match fetch_channels_by_ids(&joined_ids).await {
                Ok(chs) if !my_guard.is_stale(stamp) => {
                    my_channels.set(chs.clone());
                    my_loading.set(false);
                    batch_fetch_channel_metadata(&chs).await;
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("Failed to sync joined channels: {e}");
                    if !my_guard.is_stale(stamp) {
                        my_loading.set(false);
                    }
                }
            }
        });
    });

    // Discover paginated feed
    let query_key = ChatsQueryKey {
        refresh: refresh_guard.track(),
    };
    let feed = use_paginated_feed(
        query_key,
        || true,
        move |_key: ChatsQueryKey, until: Option<u64>, _paint: Paint<Channel>| async move {
            let items = fetch_channels_page(PAGE_SIZE, until).await?;
            let chs_for_meta = items.clone();
            spawn(async move {
                let pubkeys: Vec<PublicKey> = chs_for_meta
                    .iter()
                    .filter_map(|c| PublicKey::from_hex(&c.pubkey).ok())
                    .collect();
                batch_fetch_channel_metadata(&chs_for_meta).await;
                profile_prefetch::prefetch_pubkeys(pubkeys).await;
            });
            Ok(channels_page(items))
        },
        |c: &Channel| c.id.clone(),
    );

    // Debounced search (local cache + NIP-50 only)
    use_effect(move || {
        let q = search_query.read().trim().to_string();
        if q.len() < 2 {
            search_guard.bump();
            search_results.set(None);
            search_loading.set(false);
            return;
        }
        let stamp = search_guard.bump();
        search_loading.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(260).await;
            if search_guard.is_stale(stamp) {
                return;
            }
            match search_channels(&q, 45).await {
                Ok(results) => {
                    if !search_guard.is_stale(stamp) {
                        let chs = results.clone();
                        search_results.set(Some(results));
                        search_loading.set(false);
                        batch_fetch_channel_metadata(&chs).await;
                    }
                }
                Err(e) => {
                    log::warn!("Channel search failed: {e}");
                    if !search_guard.is_stale(stamp) {
                        search_loading.set(false);
                    }
                }
            }
        });
    });

    if !*feed.ready.read() {
        return rsx! { ClientInitializing {} };
    }

    let cur_tab = *active_tab.read();
    let is_searching = search_query.read().trim().len() >= 2;
    let cur_wot = *wot_only.read();
    let cur_cat = selected_category.read().clone();

    let raw_list: Vec<Channel> = if let Some(ref res) = *search_results.read() {
        res.clone()
    } else if cur_tab == ChatsTab::MyChats {
        my_channels.read().clone()
    } else {
        feed.items.read().clone()
    };

    // Derive popular category pills from loaded channels
    let categories: Vec<(String, usize)> = {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for ch in &raw_list {
            for cat in &ch.categories {
                *counts.entry(cat.clone()).or_insert(0) += 1;
            }
        }
        let mut sorted: Vec<(String, usize)> = counts.into_iter().collect();
        sorted.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sorted.truncate(12);
        sorted
    };

    // Apply WoT & category filtering
    let visible_channels: Vec<Channel> = {
        let mut seen = HashSet::new();
        raw_list
            .into_iter()
            .filter(|ch| seen.insert(ch.id.clone()))
            .filter(|ch| {
                if cur_wot && cur_tab == ChatsTab::Discover && !wot_store::is_known_or_trusted(&ch.pubkey) {
                    return false;
                }
                if let Some(ref cat) = cur_cat
                    && !ch.categories.iter().any(|c| c.eq_ignore_ascii_case(cat))
                {
                    return false;
                }
                true
            })
            .collect()
    };

    let is_loading_list = if is_searching {
        *search_loading.read()
    } else if cur_tab == ChatsTab::MyChats {
        *my_loading.read() && visible_channels.is_empty()
    } else {
        *feed.loading.read() && visible_channels.is_empty()
    };

    rsx! {
        div { class: "flex flex-col min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // Unified 52px frosted sticky header (Design System §8A)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-5xl mx-auto px-3 sm:px-4 h-[52px] flex items-center justify-between gap-2",
                    // Left: mobile avatar + title
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "flex items-center gap-2 min-w-0",
                            HashIcon { class: "w-5 h-5 text-blue-500 shrink-0 hidden sm:block".to_string() }
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "Chats" }
                        }
                    }

                    // Right: My Chats | Discover, WoT pill, Search, Refresh (NO redundant page `+` button)
                    div { class: "flex items-center gap-1.5 shrink-0",
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: if cur_tab == ChatsTab::MyChats {
                                        "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| active_tab.set(ChatsTab::MyChats),
                                    {tr("spaces.my_chats")}
                                }
                            }
                            button {
                                r#type: "button",
                                class: if cur_tab == ChatsTab::Discover {
                                    "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(ChatsTab::Discover),
                                {tr("spaces.discover")}
                            }
                        }

                        if cur_tab == ChatsTab::Discover {
                            WotTogglePill {
                                active: cur_wot,
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Search channels",
                            aria_expanded: *show_search.read(),
                            class: if *show_search.read() {
                                "p-2 rounded-lg bg-blue-500/12 text-blue-600 dark:text-blue-400 transition cursor-pointer"
                            } else {
                                "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let next = !*show_search.peek();
                                show_search.set(next);
                                if !next {
                                    search_query.set(String::new());
                                }
                            },
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Refresh channels",
                            class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                refresh_guard.bump();
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                // Expandable inline search bar
                if *show_search.read() {
                    div { class: "max-w-5xl mx-auto px-3 sm:px-4 pb-2.5",
                        div { class: "relative",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-9 py-1.5 text-sm rounded-xl bg-muted/60 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Search public channels by name, topic, or #tag…",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                            if *search_loading.read() {
                                span { class: "inline-block w-4 h-4 border-2 border-blue-500 border-t-transparent rounded-full animate-spin absolute right-3 top-1/2 -translate-y-1/2" }
                            } else if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "p-1 rounded-md text-muted-foreground hover:text-foreground absolute right-2 top-1/2 -translate-y-1/2 cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Category `#t` filter pill rail
                if !categories.is_empty() {
                    div { class: "max-w-5xl mx-auto px-3 sm:px-4 pb-2.5 flex items-center gap-1.5 overflow-x-auto scrollbar-none",
                        button {
                            r#type: "button",
                            class: if cur_cat.is_none() {
                                "px-2.5 py-1 rounded-full text-xs font-medium whitespace-nowrap bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-full text-xs font-medium whitespace-nowrap bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer"
                            },
                            onclick: move |_| selected_category.set(None),
                            "All topics"
                        }
                        for (cat, _count) in categories.iter() {
                            {
                                let cat_val = cat.clone();
                                let is_active = cur_cat.as_deref() == Some(cat.as_str());
                                rsx! {
                                    button {
                                        key: "cat-{cat}",
                                        r#type: "button",
                                        class: if is_active {
                                            "px-2.5 py-1 rounded-full text-xs font-medium whitespace-nowrap bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium whitespace-nowrap bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            if is_active {
                                                selected_category.set(None);
                                            } else {
                                                selected_category.set(Some(cat_val.clone()));
                                            }
                                        },
                                        "#{cat}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Main content
            div { class: "flex-1 w-full max-w-5xl mx-auto px-3 sm:px-4 py-4 space-y-4",
                // Calm, dismissible NIP-28 legacy / unmoderated notice pointing to /groups
                if !*banner_dismissed.read() {
                    div { class: "flex items-start justify-between gap-3 px-3.5 py-2.5 rounded-2xl bg-muted/45 border border-border/60 text-xs text-muted-foreground",
                        div { class: "flex items-start gap-2.5 min-w-0",
                            InfoIcon { class: "w-4 h-4 text-blue-500 shrink-0 mt-0.5".to_string() }
                            p { class: "leading-relaxed",
                                "Public Chats use legacy NIP-28 rooms with client-side moderation only (use WoT or hide/mute to filter noise). For moderated or private relay-hosted rooms, visit "
                                Link {
                                    to: crate::route_paths::groups(),
                                    class: "font-semibold text-blue-600 dark:text-blue-400 hover:underline",
                                    "Groups"
                                }
                                "."
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Dismiss notice",
                            class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                banner_dismissed.set(true);
                                let _ = crate::platform::storage::set(BANNER_DISMISSED_KEY, &true);
                            },
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }

                if is_loading_list {
                    div { class: "grid gap-3 sm:grid-cols-2 lg:grid-cols-3",
                        for i in 0..6 {
                            div {
                                key: "ch-skel-{i}",
                                class: "bg-card border border-border/60 rounded-2xl p-4 animate-pulse space-y-3",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-11 h-11 rounded-2xl bg-muted shrink-0" }
                                    div { class: "flex-1 space-y-2",
                                        div { class: "h-4 bg-muted rounded w-2/3" }
                                        div { class: "h-3 bg-muted/70 rounded w-1/3" }
                                    }
                                }
                                div { class: "h-3 bg-muted/80 rounded w-full" }
                                div { class: "h-3 bg-muted/60 rounded w-4/5" }
                            }
                        }
                    }
                } else if visible_channels.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-20 text-center px-4",
                        div { class: "w-12 h-12 rounded-2xl bg-muted/70 text-muted-foreground flex items-center justify-center mb-3",
                            if cur_tab == ChatsTab::MyChats {
                                UsersIcon { class: "w-6 h-6".to_string() }
                            } else {
                                HashIcon { class: "w-6 h-6".to_string() }
                            }
                        }
                        p { class: "text-base font-semibold text-foreground",
                            if is_searching {
                                "No channels match your search"
                            } else if cur_tab == ChatsTab::MyChats {
                                "No joined chats yet"
                            } else if cur_wot {
                                "No channels from your Web of Trust"
                            } else {
                                "No public channels found"
                            }
                        }
                        p { class: "text-sm text-muted-foreground mt-1 max-w-sm",
                            if cur_tab == ChatsTab::MyChats {
                                "Join rooms from Discover to sync them across devices via your NIP-51 public chats list."
                            } else {
                                "Try switching tabs, clearing filters, or starting a new room from the + button."
                            }
                        }
                        if cur_tab == ChatsTab::MyChats {
                            button {
                                r#type: "button",
                                class: "mt-4 px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-sm font-medium transition cursor-pointer",
                                onclick: move |_| active_tab.set(ChatsTab::Discover),
                                "Browse Discover"
                            }
                        }
                    }
                } else {
                    div { class: "grid gap-3 sm:grid-cols-2 lg:grid-cols-3",
                        for channel in visible_channels.iter() {
                            ChannelCard {
                                key: "{channel.id}",
                                channel: channel.clone(),
                                show_wot_cue: cur_tab == ChatsTab::Discover,
                            }
                        }
                    }

                    if !is_searching && cur_tab == ChatsTab::Discover {
                        if *feed.has_more.read() {
                            div { id: "{feed.sentinel_id}", class: "h-4" }
                        }
                        if *feed.loading_more.read() {
                            div { class: "flex justify-center py-4",
                                span { class: "inline-block w-5 h-5 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                            }
                        } else if feed.load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| feed.retry_load_more.call(()),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ChannelCard(channel: Channel, #[props(default = true)] show_wot_cue: bool) -> Element {
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let mut toggling = use_signal(|| false);

    let info = get_channel_effective_info_tracked(&channel);
    let (name, about, picture, relays, categories) = (
        info.name,
        info.about,
        info.picture,
        info.relays,
        info.categories,
    );
    let display_name = name.unwrap_or_else(|| "Unnamed Channel".to_string());
    let joined = is_public_chat_joined_tracked(&channel.id);

    let creator_pk = channel.pubkey.clone();
    let creator_meta = use_author_metadata(creator_pk.clone());
    let creator_name = creator_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&creator_pk));
    let creator_pic = creator_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));

    let ch_id_for_toggle = channel.id.clone();
    let relay_hint_for_toggle = relays.first().cloned();
    let valid_pic = picture.as_ref().filter(|u| is_valid_http_url(u)).cloned();

    rsx! {
        div { class: "group bg-card border border-border/60 rounded-2xl p-4 hover:border-border hover:shadow-sm transition flex flex-col justify-between gap-3",
            div { class: "space-y-2.5",
                div { class: "empty:hidden",
                    NoteFollowReportBanner { event_id: channel.id.clone() }
                }

                // Header link to channel detail
                div { class: "flex items-start justify-between gap-2.5",
                    Link {
                        to: crate::route_paths::chat_detail(&(channel.id.clone())),
                        class: "flex items-center gap-3 min-w-0 flex-1",
                        if let Some(ref pic) = valid_pic {
                            img {
                                src: "{pic}",
                                class: "w-11 h-11 rounded-2xl object-cover shrink-0 bg-muted",
                                alt: "{display_name}",
                                loading: "lazy",
                            }
                        } else {
                            div { class: "w-11 h-11 rounded-2xl bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                HashIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        div { class: "min-w-0 flex-1",
                            h3 { class: "font-semibold text-sm text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition truncate",
                                "{display_name}"
                            }
                            div { class: "flex items-center gap-1.5 mt-0.5 text-xs text-muted-foreground min-w-0",
                                UserAvatar {
                                    picture: creator_pic,
                                    name: creator_name.clone(),
                                    class: "w-4 h-4 rounded-full overflow-hidden shrink-0".to_string(),
                                    disc_class: "bg-primary/15 text-primary text-[9px] font-semibold".to_string(),
                                    alt: creator_name.clone(),
                                }
                                span { class: "truncate", "{creator_name}" }
                                if show_wot_cue {
                                    WotAuthorCue { author_pubkey: creator_pk.clone() }
                                }
                            }
                        }
                    }

                    // Quick Join / Joined toggle (NIP-51 kind:10005)
                    if has_signer {
                        button {
                            r#type: "button",
                            disabled: *toggling.read(),
                            aria_label: if joined { "Leave channel" } else { "Join channel" },
                            class: if joined {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 border border-emerald-500/30 hover:bg-emerald-500/20 transition cursor-pointer shrink-0 disabled:opacity-50"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-blue-500/12 hover:text-blue-600 dark:hover:text-blue-400 border border-border/60 transition cursor-pointer shrink-0 disabled:opacity-50"
                            },
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if *toggling.peek() {
                                    return;
                                }
                                toggling.set(true);
                                let cid = ch_id_for_toggle.clone();
                                let hint = relay_hint_for_toggle.clone();
                                let was_joined = joined;
                                let toast_c = toast;
                                spawn(async move {
                                    let res = if was_joined {
                                        leave_public_chat(&cid).await
                                    } else {
                                        join_public_chat(&cid, hint.as_deref()).await
                                    };
                                    toggling.set(false);
                                    match res {
                                        Ok(()) => {
                                            toast_c.success(
                                                if was_joined {
                                                    "Removed from My Chats".to_string()
                                                } else {
                                                    "Added to My Chats".to_string()
                                                },
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            );
                                        }
                                        Err(err) => {
                                            toast_c.error(
                                                err,
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            );
                                        }
                                    }
                                });
                            },
                            if joined {
                                CheckIcon { class: "w-3 h-3".to_string() }
                                span { "Joined" }
                            } else {
                                PlusIcon { class: "w-3 h-3".to_string() }
                                span { "Join" }
                            }
                        }
                    }
                }

                // Description
                if let Some(ref desc) = about {
                    Link {
                        to: crate::route_paths::chat_detail(&(channel.id.clone())),
                        class: "block text-xs text-muted-foreground line-clamp-2 leading-relaxed",
                        "{desc}"
                    }
                }
            }

            // Footer: category pills + relay hint badge
            if !categories.is_empty() || !relays.is_empty() {
                div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/50",
                    div { class: "flex items-center gap-1 flex-wrap min-w-0",
                        for cat in categories.iter().take(3) {
                            span {
                                key: "pill-{cat}",
                                class: "px-2 py-0.5 rounded-full bg-muted/60 text-muted-foreground text-[11px] font-medium truncate max-w-[110px]",
                                "#{cat}"
                            }
                        }
                    }
                    if !relays.is_empty() {
                        span { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground shrink-0",
                            GlobeIcon { class: "w-3 h-3".to_string() }
                            if relays.len() == 1 {
                                "1 relay"
                            } else {
                                "{relays.len()} relays"
                            }
                        }
                    }
                }
            }
        }
    }
}
