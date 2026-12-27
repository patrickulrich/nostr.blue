//! Events Discovery Hub (`/events`)
//!
//! Luma / Meetup style discovery for NIP-52 Calendar Events, Kind-31924
//! Calendars, and NIP-53 Meetings.
//!
//! Features:
//! - Instant offline-first DB paint + paginated network loading via `use_paginated_feed_with_local_cache`
//! - 6 discovery lenses: `Discover` (+ WoT Trusted filter), `Friends Going`,
//!   `Following`, `Near Me` (GPS / city search + `#g` geohash query), `Calendars`, `Saved & Mine`
//! - Visible Relay Source selector (`Community Event Relay` ON by default with 1-click toggle off,
//!   `relay.nostrcal.com` preset, and custom relay URL browsing)
//! - "Happening Now & Starting Soon" strip
//! - 4 view modes (`Grid` / `List` / `Split` / `Map`) with bidirectional map hover sync & "Search this area"
//! - Batch RSVP hydration, frequency-sorted hashtags + NIP-51 `10015` "My Interests",
//!   local time filters (`Today`/`Tomorrow`/`This Weekend`/custom dates), and sort modes.

use nostrblue_protocol::CompactSortExt;
use crate::components::calendar::{
    CalendarCollectionCard, CalendarEventEmbedCard, EventCard, EventCardCompact, EventCardSkeleton,
    EventMap,
};
use crate::components::icons::{
    CalendarDaysIcon, MapPinIcon, SearchCircleIcon, StarFilledIcon, XMarkAlt2Icon,
};
use crate::components::load_more_notice::LoadMoreNotice;
use crate::components::{ClientInitializing, NewItemsNotice, PublishQueueIndicator, WotTogglePill};
use crate::hooks::use_new_feed_items::{use_new_feed_items_typed, LiveSubscriptionFilter};
use crate::hooks::use_paginated_feed::{
    use_paginated_feed_with_local_cache, FeedPage, PagingMode, Paint,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::MobileMenuAvatarTrigger;
use crate::services::geocoding::geocode;
use crate::stores::auth_store;
use crate::stores::calendar_store::{
    self, Calendar, EventFilterState, EventRelaySource, EventSortOrder, EventTypeFilter,
    LocationFilter, TimeFilter, UnifiedEvent,
};
use crate::stores::nostr_client::is_following_cached;
use crate::stores::relay::specialty::urls::{EVENTS_CALENDAR, EVENTS_COMMUNITY};
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::social::wot_store::wot_score;
use crate::utils::pagination::is_likely_future_secs;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostrblue_protocol::places::Point;
use std::collections::HashMap;

const SEARCH_DEBOUNCE_MS: u32 = 300;
const PAGE_SIZE: usize = 200;

/// View mode for `/events` discovery display.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ViewMode {
    #[default]
    Grid,
    List,
    Split,
    Map,
}

impl ViewMode {
    fn label(self) -> &'static str {
        match self {
            Self::Grid => "Grid",
            Self::List => "List",
            Self::Split => "Split",
            Self::Map => "Map",
        }
    }
}

/// Top-level discovery lens on `/events`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum DiscoveryLens {
    #[default]
    Discover,
    FriendsGoing,
    Following,
    NearMe,
    Calendars,
    SavedAndMine,
}

impl DiscoveryLens {
    fn label(self) -> &'static str {
        match self {
            Self::Discover => "Discover",
            Self::FriendsGoing => "Friends Going",
            Self::Following => "Following",
            Self::NearMe => "Near Me",
            Self::Calendars => "Calendars",
            Self::SavedAndMine => "Saved & Mine",
        }
    }
}

/// Radius presets for the "Near Me" lens (mapped to geohash precision).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum RadiusPreset {
    Km10,
    #[default]
    Km25,
    Km50,
    Km100,
}

impl RadiusPreset {
    fn label(self) -> &'static str {
        match self {
            Self::Km10 => "10 km",
            Self::Km25 => "25 km",
            Self::Km50 => "50 km",
            Self::Km100 => "100 km",
        }
    }

    fn geohash_precision(self) -> usize {
        match self {
            Self::Km10 => 5,
            Self::Km25 => 4,
            Self::Km50 => 4,
            Self::Km100 => 3,
        }
    }
}

fn geohash_cells_around(point: Point, precision: usize) -> Vec<String> {
    let Some(center) = point.hash(precision) else {
        return Vec::new();
    };
    let mut cells = vec![center.clone()];
    if let Ok(neighbors) = geohash::neighbors(&center) {
        for n in [
            neighbors.n,
            neighbors.ne,
            neighbors.e,
            neighbors.se,
            neighbors.s,
            neighbors.sw,
            neighbors.w,
            neighbors.nw,
        ] {
            if !cells.contains(&n) {
                cells.push(n);
            }
        }
    }
    cells
}

#[component]
pub fn Events() -> Element {
    let is_logged_in = auth_store::get_pubkey().is_some();
    let cal_settings = SETTINGS.resolve().calendar().read().clone();

    let mut lens = use_signal(|| DiscoveryLens::Discover);
    let mut view_mode = use_signal(|| ViewMode::Grid);
    let mut filters = use_signal(|| EventFilterState {
        time_filter: TimeFilter::Upcoming,
        ..EventFilterState::default()
    });
    let mut sort_order = use_signal(|| EventSortOrder::Soonest);
    let mut wot_trusted_only = use_signal(|| false);
    let mut only_my_interests = use_signal(|| false);
    let mut show_more_filters = use_signal(|| false);

    // Relay source state (synced with CalendarSettings.use_community_event_relays by default).
    let mut custom_relay_active = use_signal(|| None::<String>);
    let mut custom_relay_input = use_signal(String::new);
    let mut show_relay_picker = use_signal(|| false);

    let effective_relay_source = use_memo(move || {
        if let Some(ref url) = *custom_relay_active.read() {
            EventRelaySource::CustomRelay(url.clone())
        } else if SETTINGS.resolve().calendar().read().use_community_event_relays {
            EventRelaySource::AutoWithCommunity
        } else {
            EventRelaySource::MyRelaysOnly
        }
    });

    // Primary paginated Discover feed with instant local DB paint.
    let feed_source = effective_relay_source.read().clone();
    let feed = use_paginated_feed_with_local_cache(
        feed_source,
        || true,
        |_source: EventRelaySource| async move {
            calendar_store::query_cached_events_from_db(PAGE_SIZE)
                .await
                .into_iter()
                .filter(|e| !is_likely_future_secs(e.created_at()))
                .collect()
        },
        |source: EventRelaySource, cursor: Option<u64>, paint: Paint<UnifiedEvent>| async move {
            let (raw_events, oldest_ts) =
                calendar_store::fetch_events_paginated_with_source(PAGE_SIZE, cursor, &source)
                    .await?;
            let clean: Vec<UnifiedEvent> = raw_events
                .into_iter()
                .filter(|e| !is_likely_future_secs(e.created_at()))
                .collect();
            let coords: Vec<String> = clean
                .iter()
                .filter(|e| e.is_calendar_event())
                .map(|e| e.coordinate().to_string())
                .collect();
            let more = clean.len() >= PAGE_SIZE / 2 && oldest_ts.is_some();
            if !coords.is_empty() && !paint.is_stale() {
                spawn(async move {
                    let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                });
            }
            Ok(FeedPage::ending_at(clean, |e| e.created_at(), Some(more))
                .with_next(oldest_ts.map(|ts| ts.saturating_sub(1))))
        },
        |e: &UnifiedEvent| e.coordinate().to_string(),
        PagingMode::Sentinel,
    );
    let new_items = use_new_feed_items_typed(
        &feed,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new().kinds([
                nostr::event::Kind::from(31922),
                nostr::event::Kind::from(31923),
                nostr::event::Kind::from(30313),
            ]),
        )),
        effective_relay_source.read().clone(),
        |e: &UnifiedEvent| e.coordinate().to_string(),
        |ev: &nostr::event::Event| {
            let d = crate::utils::event::tag_value(ev, "d").unwrap_or_else(|| ev.id.to_hex());
            format!("{}:{}:{}", ev.kind.as_u16(), ev.pubkey.to_hex(), d)
        },
        |ev: &nostr::event::Event| {
            matches!(ev.kind.as_u16(), 31922 | 31923 | 30313)
                && !is_likely_future_secs(ev.created_at.as_secs())
        },
    );

    // Secondary lens state (Friends Going, Following, Near Me, Calendars, Saved & Mine, Area Search, Hashtag).
    let mut lens_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut lens_loading = use_signal(|| false);
    let mut lens_error = use_signal(|| None::<String>);
    let mut follows_going_counts = use_signal(HashMap::<String, usize>::new);
    let mut public_calendars = use_signal(Vec::<Calendar>::new);
    let mut user_interests = use_signal(Vec::<String>::new);
    let mut extra_hashtag_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut area_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut searching_area = use_signal(|| false);

    // Near Me controls
    let mut near_me_point = use_signal(|| None::<Point>);
    let mut near_me_label = use_signal(String::new);
    let mut near_me_query = use_signal(String::new);
    let mut near_me_radius = use_signal(|| RadiusPreset::Km25);
    let mut locating_near_me = use_signal(|| false);

    // Split / Map hover sync
    let mut hovered_event_id = use_signal(|| None::<String>);

    // NIP-50 search state (uses StaleGuard instead of raw integer counter).
    let mut search_results = use_signal(|| None::<Vec<UnifiedEvent>>);
    let mut searching = use_signal(|| false);
    let mut last_search_term = use_signal(String::new);
    let search_guard = use_stale_guard();
    let lens_guard = use_stale_guard();
    let area_guard = use_stale_guard();

    // Load user's NIP-51 `10015` interests once when signed in.
    use_effect(move || {
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() || !is_logged_in {
            return;
        }
        spawn(async move {
            let tags = calendar_store::fetch_user_interests().await;
            user_interests.set(tags);
        });
    });

    // Re-attach scroll sentinel when view mode or filters toggle.
    use_effect(move || {
        let _ = *view_mode.read();
        let _ = *lens.read();
        let _ = filters.read();
        feed.list_generation.bump();
    });

    // Debounced NIP-50 search.
    use_effect(move || {
        let search_term = filters.read().search_term.clone();
        if search_term == *last_search_term.peek() {
            return;
        }
        last_search_term.set(search_term.clone());
        let trimmed = search_term.trim().to_string();
        if trimmed.chars().count() < 2 {
            search_guard.bump();
            search_results.set(None);
            searching.set(false);
            return;
        }
        let stamp = search_guard.bump();
        searching.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(SEARCH_DEBOUNCE_MS).await;
            if search_guard.is_stale(stamp) {
                return;
            }
            match calendar_store::search_all_events(&trimmed, 100).await {
                Ok(results) if !search_guard.is_stale(stamp) => {
                    let coords: Vec<String> = results
                        .iter()
                        .filter(|e| e.is_calendar_event())
                        .map(|e| e.coordinate().to_string())
                        .collect();
                    search_results.set(Some(results));
                    if !coords.is_empty() {
                        let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                    }
                }
                Ok(_) => {}
                Err(e) if !search_guard.is_stale(stamp) => {
                    log::warn!("[Events] NIP-50 search error: {e}");
                    search_results.set(None);
                }
                Err(_) => {}
            }
            if !search_guard.is_stale(stamp) {
                searching.set(false);
            }
        });
    });

    // Server `#t` fetch when user selects a hashtag chip so events beyond the initial page appear.
    let active_hashtag = filters.read().hashtag.clone();
    use_effect(use_reactive(&active_hashtag, move |tag_opt: Option<String>| {
        let Some(tag) = tag_opt else {
            extra_hashtag_events.set(Vec::new());
            return;
        };
        let src = effective_relay_source.peek().clone();
        spawn(async move {
            if let Ok(found) = calendar_store::fetch_events_by_hashtag(&tag, 100, &src).await {
                let coords: Vec<String> = found
                    .iter()
                    .filter(|e| e.is_calendar_event())
                    .map(|e| e.coordinate().to_string())
                    .collect();
                extra_hashtag_events.set(found);
                if !coords.is_empty() {
                    let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                }
            }
        });
    }));

    // Load secondary lenses (`FriendsGoing`, `Following`, `NearMe`, `Calendars`, `SavedAndMine`).
    let active_lens = *lens.read();
    let active_near_pt = *near_me_point.read();
    let active_near_rad = *near_me_radius.read();
    use_effect(use_reactive(
        (&active_lens, &active_near_pt, &active_near_rad),
        move |(cur_lens, pt_opt, rad)| {
            if cur_lens == DiscoveryLens::Discover {
                lens_loading.set(false);
                lens_error.set(None);
                return;
            }
            let stamp = lens_guard.bump();
            let src = effective_relay_source.peek().clone();
            lens_loading.set(true);
            lens_error.set(None);
            spawn(async move {
                match cur_lens {
                    DiscoveryLens::Discover => {}
                    DiscoveryLens::FriendsGoing => {
                        let follows: Vec<nostr::key::PublicKey> = match auth_store::get_pubkey() {
                            Some(my_pk) => crate::stores::nostr_client::fetch_contacts(my_pk)
                                .await
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
                                .collect(),
                            None => Vec::new(),
                        };
                        match calendar_store::fetch_follows_going(&follows, 100).await {
                            Ok((evs, entries)) if !lens_guard.is_stale(stamp) => {
                                let counts: HashMap<String, usize> = entries
                                    .into_iter()
                                    .map(|entry| {
                                        (
                                            entry.event_coordinate,
                                            entry.going_pubkeys.len() + entry.maybe_pubkeys.len(),
                                        )
                                    })
                                    .collect();
                                follows_going_counts.set(counts);
                                lens_events.set(evs);
                            }
                            Ok(_) => {}
                            Err(e) if !lens_guard.is_stale(stamp) => lens_error.set(Some(e)),
                            Err(_) => {}
                        }
                    }
                    DiscoveryLens::Following => {
                        let follows: Vec<nostr::key::PublicKey> = match auth_store::get_pubkey() {
                            Some(my_pk) => crate::stores::nostr_client::fetch_contacts(my_pk)
                                .await
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
                                .collect(),
                            None => Vec::new(),
                        };
                        match calendar_store::fetch_events_from_follows(&follows, 150).await {
                            Ok(evs) if !lens_guard.is_stale(stamp) => {
                                let coords: Vec<String> = evs
                                    .iter()
                                    .filter(|e| e.is_calendar_event())
                                    .map(|e| e.coordinate().to_string())
                                    .collect();
                                lens_events.set(evs);
                                if !coords.is_empty() {
                                    let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                                }
                            }
                            Ok(_) => {}
                            Err(e) if !lens_guard.is_stale(stamp) => lens_error.set(Some(e)),
                            Err(_) => {}
                        }
                    }
                    DiscoveryLens::NearMe => {
                        if let Some(pt) = pt_opt {
                            let cells = geohash_cells_around(pt, rad.geohash_precision());
                            match calendar_store::fetch_events_by_geohash_cells(&cells, 150, &src)
                                .await
                            {
                                Ok(evs) if !lens_guard.is_stale(stamp) => {
                                    let coords: Vec<String> = evs
                                        .iter()
                                        .filter(|e| e.is_calendar_event())
                                        .map(|e| e.coordinate().to_string())
                                        .collect();
                                    lens_events.set(evs);
                                    if !coords.is_empty() {
                                        let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                                    }
                                }
                                Ok(_) => {}
                                Err(e) if !lens_guard.is_stale(stamp) => lens_error.set(Some(e)),
                                Err(_) => {}
                            }
                        } else if !lens_guard.is_stale(stamp) {
                            lens_events.set(Vec::new());
                        }
                    }
                    DiscoveryLens::Calendars => {
                        match calendar_store::fetch_public_calendars(60, &src).await {
                            Ok(cals) if !lens_guard.is_stale(stamp) => public_calendars.set(cals),
                            Ok(_) => {}
                            Err(e) if !lens_guard.is_stale(stamp) => lens_error.set(Some(e)),
                            Err(_) => {}
                        }
                    }
                    DiscoveryLens::SavedAndMine => {
                        match calendar_store::fetch_personal_calendar_events().await {
                            Ok(evs) if !lens_guard.is_stale(stamp) => lens_events.set(evs),
                            Ok(_) => {}
                            Err(e) if !lens_guard.is_stale(stamp) => lens_error.set(Some(e)),
                            Err(_) => {}
                        }
                    }
                }
                if !lens_guard.is_stale(stamp) {
                    lens_loading.set(false);
                }
            });
        },
    ));

    // Handle "Search this area" callback from EventMap.
    let on_search_area = EventHandler::new(move |cells: Vec<String>| {
        if cells.is_empty() {
            return;
        }
        let stamp = area_guard.bump();
        let src = effective_relay_source.peek().clone();
        searching_area.set(true);
        spawn(async move {
            if let Ok(found) = calendar_store::fetch_events_by_geohash_cells(&cells, 120, &src).await
                && !area_guard.is_stale(stamp)
            {
                let coords: Vec<String> = found
                    .iter()
                    .filter(|e| e.is_calendar_event())
                    .map(|e| e.coordinate().to_string())
                    .collect();
                area_events.set(found);
                if !coords.is_empty() {
                    let _ = calendar_store::fetch_rsvps_batch(&coords).await;
                }
            }
            if !area_guard.is_stale(stamp) {
                searching_area.set(false);
            }
        });
    });

    // Compute "Happening Now & Starting Soon" strip (within next 24h) from loaded Discover feed.
    let happening_soon = use_memo(move || {
        let now = crate::platform::timestamp::now_secs();
        let soon_cutoff = now.saturating_add(24 * 3600);
        let mut items: Vec<UnifiedEvent> = feed
            .items
            .read()
            .iter()
            .filter(|e| {
                if e.is_cancelled() {
                    return false;
                }
                if e.is_live() {
                    return true;
                }
                let s = e.start_timestamp();
                let end = e.effective_end_timestamp();
                s > 0 && end >= now && s <= soon_cutoff
            })
            .cloned()
            .collect();
        items.sort_compact_by_key(|e| (if e.is_live() { 0 } else { 1 }, e.start_timestamp()));
        items.truncate(6);
        items
    });

    // Compute frequency-sorted top hashtags across loaded Discover events.
    let top_hashtags = use_memo(move || {
        let mut freq: HashMap<String, usize> = HashMap::new();
        for ev in feed.items.read().iter() {
            for tag in ev.hashtags() {
                let norm = tag.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    *freq.entry(norm).or_insert(0) += 1;
                }
            }
        }
        let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
        ranked.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(18);
        ranked
    });

    // Filtered + sorted event list for the active lens.
    let filtered_events = use_memo(move || {
        let cur_lens = *lens.read();
        let current_filters = filters.read().clone();
        let cur_sort = *sort_order.read();
        let trusted_only = *wot_trusted_only.read();
        let interests_only = *only_my_interests.read();
        let my_interests = user_interests.read().clone();
        let from_nip50 = search_results.read().is_some();

        let mut base_events: Vec<UnifiedEvent> = if let Some(ref results) = *search_results.read() {
            results.clone()
        } else if cur_lens == DiscoveryLens::Discover {
            let mut merged = feed.items.read().clone();
            for extra in extra_hashtag_events
                .read()
                .iter()
                .chain(area_events.read().iter())
            {
                if !merged.iter().any(|e| e.coordinate() == extra.coordinate()) {
                    merged.push(extra.clone());
                }
            }
            merged
        } else {
            lens_events.read().clone()
        };

        if cur_lens == DiscoveryLens::Discover && trusted_only {
            let _wot_v = *crate::stores::social::wot_store::WOT_VERSION.read();
            base_events.retain(|e| {
                is_following_cached(e.pubkey())
                    || crate::stores::social::wot_store::is_known_or_trusted(e.pubkey())
                    || wot_score(e.pubkey()) > 0
            });
        }
        if interests_only && !my_interests.is_empty() {
            base_events.retain(|e| {
                e.hashtags()
                    .iter()
                    .any(|t| my_interests.iter().any(|m| m.eq_ignore_ascii_case(t)))
            });
        }

        let mut result =
            calendar_store::filter_events_with_nip50(&base_events, &current_filters, from_nip50);
        let fg_counts = follows_going_counts.read();
        calendar_store::sort_events_by(
            &mut result,
            if cur_lens == DiscoveryLens::FriendsGoing {
                EventSortOrder::FriendsGoing
            } else {
                cur_sort
            },
            (!fg_counts.is_empty()).then_some(&*fg_counts),
        );
        result
    });

    let community_relays_on = cal_settings.use_community_event_relays;
    let is_discover_loading = *feed.loading.read() && feed.items.read().is_empty();
    let is_client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    rsx! {
        div { class: "min-h-screen",
            // Sticky Header & Discovery Controls
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 bg-background/95 backdrop-blur border-b border-border",
                div { class: "px-4 py-3 space-y-2.5",
                    // Top Row: Title + View Mode + Calendar link + PublishQueue
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2.5",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            h1 { class: "text-xl font-bold text-foreground", "Discover Events" }
                            Link {
                                to: crate::route_paths::calendar(),
                                class: "hidden md:inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                CalendarDaysIcon { class: "w-3.5 h-3.5".to_string() }
                                "My Calendar"
                            }
                        }
                        div { class: "flex items-center gap-2",
                            PublishQueueIndicator {}
                            // Relay Source quick button
                            button {
                                r#type: "button",
                                class: if custom_relay_active.read().is_some() {
                                    "px-2.5 py-1.5 text-xs font-medium rounded-lg bg-purple-500/15 text-purple-700 dark:text-purple-300 border border-purple-500/30 transition"
                                } else if community_relays_on {
                                    "px-2.5 py-1.5 text-xs font-medium rounded-lg bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 transition"
                                } else {
                                    "px-2.5 py-1.5 text-xs font-medium rounded-lg bg-muted text-muted-foreground hover:bg-accent transition"
                                },
                                onclick: move |_| {
                                    let cur = *show_relay_picker.peek();
                                    show_relay_picker.set(!cur);
                                },
                                if let Some(ref r) = *custom_relay_active.read() {
                                    {
                                        let short = r.trim_start_matches("wss://").trim_start_matches("ws://");
                                        rsx! { "Relay: {short}" }
                                    }
                                } else if community_relays_on {
                                    "Relays: Pool + Community"
                                } else {
                                    "Relays: My Pool Only"
                                }
                            }
                            if active_lens != DiscoveryLens::Calendars {
                                div { class: "flex items-center bg-muted rounded-lg p-0.5",
                                    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Split, ViewMode::Map] {
                                        button {
                                            key: "vm-{mode.label()}",
                                            r#type: "button",
                                            class: {
                                                let hidden_sm = if mode == ViewMode::Split { " hidden lg:inline-flex" } else { "" };
                                                if *view_mode.read() == mode {
                                                    format!("px-2.5 py-1 text-xs font-medium bg-background rounded-md shadow-xs text-foreground{hidden_sm}")
                                                } else {
                                                    format!("px-2.5 py-1 text-xs font-medium text-muted-foreground hover:text-foreground transition{hidden_sm}")
                                                }
                                            },
                                            onclick: move |_| view_mode.set(mode),
                                            "{mode.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Expandable Relay Source Selector Panel
                    if *show_relay_picker.read() {
                        div { class: "p-3 rounded-xl border border-border bg-muted/40 space-y-2.5 text-xs",
                            div { class: "flex items-center justify-between gap-3 flex-wrap",
                                label { class: "flex items-center gap-2 font-medium text-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: community_relays_on && custom_relay_active.read().is_none(),
                                        onchange: move |e| {
                                            let enabled = e.checked();
                                            custom_relay_active.set(None);
                                            spawn(async move {
                                                settings_store::update_calendar_settings(move |s| {
                                                    s.use_community_event_relays = enabled;
                                                })
                                                .await;
                                            });
                                        },
                                    }
                                    {
                                        let community_host = EVENTS_COMMUNITY.trim_start_matches("wss://");
                                        rsx! {
                                            "Include community event relay ({community_host}) — GOSSIP-only, never leaks your write pool"
                                        }
                                    }
                                }
                                if custom_relay_active.read().is_some() {
                                    button {
                                        r#type: "button",
                                        class: "text-primary hover:underline font-medium",
                                        onclick: move |_| custom_relay_active.set(None),
                                        "Reset to default pool"
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                span { class: "text-muted-foreground", "Browse relay:" }
                                button {
                                    r#type: "button",
                                    class: if custom_relay_active.read().as_deref() == Some(EVENTS_CALENDAR) {
                                        "px-2.5 py-1 rounded-full bg-primary text-primary-foreground font-medium"
                                    } else {
                                        "px-2.5 py-1 rounded-full bg-background border border-border hover:bg-accent"
                                    },
                                    onclick: move |_| {
                                        if custom_relay_active.read().as_deref() == Some(EVENTS_CALENDAR) {
                                            custom_relay_active.set(None);
                                        } else {
                                            custom_relay_active.set(Some(EVENTS_CALENDAR.to_string()));
                                        }
                                    },
                                    "relay.nostrcal.com"
                                }
                                form {
                                    class: "flex items-center gap-1.5 flex-1 min-w-[200px]",
                                    onsubmit: move |e| {
                                        e.prevent_default();
                                        let raw = custom_relay_input.read().trim().to_string();
                                        if raw.starts_with("wss://") || raw.starts_with("ws://") {
                                            custom_relay_active.set(Some(raw));
                                        } else if !raw.is_empty() {
                                            custom_relay_active.set(Some(format!("wss://{raw}")));
                                        }
                                    },
                                    input {
                                        r#type: "text",
                                        class: "flex-1 px-2.5 py-1 rounded-lg border border-border bg-background text-xs",
                                        placeholder: "wss://conference.relay.example",
                                        value: "{custom_relay_input}",
                                        oninput: move |e| custom_relay_input.set(e.value()),
                                    }
                                    button {
                                        r#type: "submit",
                                        class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground font-medium",
                                        "Browse"
                                    }
                                }
                            }
                        }
                    }

                    // 6 Discovery Lenses Bar
                    div { class: "flex items-center gap-1.5 overflow-x-auto pb-0.5 scrollbar-hide",
                        for l in [
                            DiscoveryLens::Discover,
                            DiscoveryLens::FriendsGoing,
                            DiscoveryLens::Following,
                            DiscoveryLens::NearMe,
                            DiscoveryLens::Calendars,
                            DiscoveryLens::SavedAndMine,
                        ] {
                            if l == DiscoveryLens::SavedAndMine && !is_logged_in {
                                // Skip signed-in-only lens when logged out.
                            } else {
                                button {
                                    key: "lens-{l.label()}",
                                    r#type: "button",
                                    class: if active_lens == l {
                                        "px-3.5 py-1.5 rounded-full text-xs sm:text-sm font-semibold bg-primary text-primary-foreground whitespace-nowrap transition"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-muted text-muted-foreground hover:bg-accent hover:text-foreground whitespace-nowrap transition"
                                    },
                                    onclick: move |_| lens.set(l),
                                    "{l.label()}"
                                }
                            }
                        }
                    }

                    // Near Me city/GPS bar when NearMe lens is active
                    if active_lens == DiscoveryLens::NearMe {
                        div { class: "flex items-center gap-2 flex-wrap p-2.5 rounded-xl bg-muted/50 border border-border",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                                disabled: *locating_near_me.read(),
                                onclick: move |_| {
                                    locating_near_me.set(true);
                                    spawn(async move {
                                        if let Ok((lat, lon)) = crate::platform::geolocation::get_current_position().await
                                            && let Some(pt) = Point::new(lat, lon)
                                        {
                                            near_me_label.set(format!("{:.3}, {:.3}", pt.lat, pt.lon));
                                            near_me_point.set(Some(pt));
                                        }
                                        locating_near_me.set(false);
                                    });
                                },
                                if *locating_near_me.read() {
                                    "Locating…"
                                } else {
                                    span { class: "inline-flex items-center gap-1",
                                        MapPinIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Use my location"
                                    }
                                }
                            }
                            form {
                                class: "flex items-center gap-1.5 flex-1 min-w-[180px]",
                                onsubmit: move |e| {
                                    e.prevent_default();
                                    let q = near_me_query.read().trim().to_string();
                                    if q.is_empty() || crate::platform::http::is_full_proxy_active() {
                                        return;
                                    }
                                    locating_near_me.set(true);
                                    spawn(async move {
                                        if let Ok(Some(loc)) = geocode(&q).await
                                            && let Some(pt) = Point::new(loc.lat, loc.lon)
                                        {
                                            near_me_label.set(q);
                                            near_me_point.set(Some(pt));
                                        }
                                        locating_near_me.set(false);
                                    });
                                },
                                input {
                                    r#type: "text",
                                    class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background",
                                    placeholder: "Search city or neighborhood…",
                                    value: "{near_me_query}",
                                    oninput: move |e| near_me_query.set(e.value()),
                                }
                                button {
                                    r#type: "submit",
                                    class: "px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background hover:bg-accent font-medium",
                                    "Go"
                                }
                            }
                            div { class: "flex items-center gap-1",
                                for r in [RadiusPreset::Km10, RadiusPreset::Km25, RadiusPreset::Km50, RadiusPreset::Km100] {
                                    button {
                                        key: "rad-{r.label()}",
                                        r#type: "button",
                                        class: if *near_me_radius.read() == r {
                                            "px-2 py-1 rounded text-xs font-semibold bg-primary text-primary-foreground"
                                        } else {
                                            "px-2 py-1 rounded text-xs bg-background border border-border hover:bg-accent"
                                        },
                                        onclick: move |_| near_me_radius.set(r),
                                        "{r.label()}"
                                    }
                                }
                            }
                            if !near_me_label.read().is_empty() {
                                span { class: "text-xs text-muted-foreground",
                                    "Center: {near_me_label}"
                                }
                            }
                        }
                    }

                    // Search + Filters Row (hidden on Calendars lens)
                    if active_lens != DiscoveryLens::Calendars {
                        div { class: "flex items-center gap-2 flex-wrap",
                            div { class: "relative flex-1 min-w-[200px]",
                                if *searching.read() {
                                    span { class: "absolute left-3 top-1/2 -translate-y-1/2 inline-block w-4 h-4 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                                } else {
                                    SearchCircleIcon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground".to_string() }
                                }
                                input {
                                    r#type: "text",
                                    placeholder: "Search events, cities, hosts, or #tags…",
                                    class: "w-full pl-9 pr-3 py-1.5 bg-muted rounded-lg text-sm placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    value: "{filters.read().search_term}",
                                    oninput: move |evt| {
                                        filters.write().search_term = evt.value();
                                    },
                                }
                            }
                            // Time filter
                            select {
                                class: "text-xs sm:text-sm bg-muted rounded-lg px-2.5 py-1.5 focus:outline-hidden focus:ring-2 focus:ring-primary",
                                aria_label: "Time range",
                                value: "{filters.read().time_filter.as_query()}",
                                onchange: move |evt| {
                                    if let Some(tf) = TimeFilter::from_query(&evt.value()) {
                                        filters.write().time_filter = tf;
                                        if tf == TimeFilter::Past {
                                            filters.write().hide_ended = false;
                                        }
                                    }
                                },
                                option { value: "upcoming", "Upcoming" }
                                option { value: "today", "Today" }
                                option { value: "tomorrow", "Tomorrow" }
                                option { value: "weekend", "This Weekend" }
                                option { value: "week", "This Week" }
                                option { value: "month", "This Month" }
                                option { value: "all", "All Times" }
                                option { value: "past", "Past" }
                            }
                            // Format filter
                            select {
                                class: "text-xs sm:text-sm bg-muted rounded-lg px-2.5 py-1.5 focus:outline-hidden focus:ring-2 focus:ring-primary",
                                aria_label: "Event format",
                                value: "{filters.read().location_filter.as_query()}",
                                onchange: move |evt| {
                                    if let Some(lf) = LocationFilter::from_query(&evt.value()) {
                                        filters.write().location_filter = lf;
                                    }
                                },
                                option { value: "all", "In-Person & Online" }
                                option { value: "inperson", "In-Person" }
                                option { value: "online", "Online" }
                            }
                            // Sort order
                            select {
                                class: "text-xs sm:text-sm bg-muted rounded-lg px-2.5 py-1.5 focus:outline-hidden focus:ring-2 focus:ring-primary",
                                aria_label: "Sort events",
                                value: "{sort_order.read().as_query()}",
                                onchange: move |evt| {
                                    if let Some(so) = EventSortOrder::from_query(&evt.value()) {
                                        sort_order.set(so);
                                    }
                                },
                                option { value: "soonest", "Sort: Soonest" }
                                option { value: "popular", "Sort: Most RSVPs" }
                                option { value: "friends", "Sort: Friends Going" }
                                option { value: "newest", "Sort: Recently Added" }
                            }
                            if active_lens == DiscoveryLens::Discover
                                && (is_logged_in || crate::stores::social::wot_store::is_wot_active())
                            {
                                WotTogglePill {
                                    active: *wot_trusted_only.read(),
                                    compact: true,
                                    on_toggle: move |_| {
                                        let cur = *wot_trusted_only.peek();
                                        wot_trusted_only.set(!cur);
                                    },
                                }
                            }
                            button {
                                r#type: "button",
                                class: if *show_more_filters.read() {
                                    "px-2.5 py-1.5 rounded-lg text-xs font-medium bg-primary/15 text-primary border border-primary/30"
                                } else {
                                    "px-2.5 py-1.5 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:bg-accent"
                                },
                                onclick: move |_| {
                                    let cur = *show_more_filters.peek();
                                    show_more_filters.set(!cur);
                                },
                                "More"
                            }
                            if filters.read().hashtag.is_some()
                                || !filters.read().search_term.is_empty()
                                || filters.read().custom_start_date.is_some()
                                || filters.read().custom_end_date.is_some()
                                || *wot_trusted_only.read()
                                || *only_my_interests.read()
                            {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground inline-flex items-center gap-1 px-2 py-1",
                                    onclick: move |_| {
                                        filters.set(EventFilterState {
                                            time_filter: TimeFilter::Upcoming,
                                            ..EventFilterState::default()
                                        });
                                        wot_trusted_only.set(false);
                                        only_my_interests.set(false);
                                    },
                                    XMarkAlt2Icon { class: "w-3.5 h-3.5".to_string() }
                                    "Reset"
                                }
                            }
                        }

                        // Frequency-sorted Hashtag Chips + My Interests pill
                        if !top_hashtags.read().is_empty() || !user_interests.read().is_empty() {
                            div { class: "flex items-center gap-1.5 overflow-x-auto pb-0.5 scrollbar-hide",
                                if !user_interests.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        class: if *only_my_interests.read() {
                                            "px-3 py-1 text-xs font-semibold bg-amber-500 text-white rounded-full whitespace-nowrap"
                                        } else {
                                            "px-3 py-1 text-xs font-medium bg-amber-500/15 text-amber-700 dark:text-amber-300 rounded-full whitespace-nowrap hover:bg-amber-500/25 transition"
                                        },
                                        onclick: move |_| {
                                            let cur = *only_my_interests.peek();
                                            only_my_interests.set(!cur);
                                        },
                                        span { class: "inline-flex items-center gap-1",
                                            StarFilledIcon { class: "w-3 h-3".to_string() }
                                            "My Interests"
                                        }
                                    }
                                }
                                for (tag, count) in top_hashtags.read().iter() {
                                    {
                                        let tag_clone = tag.clone();
                                        let is_sel = filters.read().hashtag.as_deref() == Some(tag.as_str());
                                        rsx! {
                                            button {
                                                key: "ht-{tag}",
                                                r#type: "button",
                                                class: if is_sel {
                                                    "px-3 py-1 text-xs font-semibold bg-primary text-primary-foreground rounded-full whitespace-nowrap"
                                                } else {
                                                    "px-3 py-1 text-xs font-medium bg-muted text-muted-foreground hover:bg-accent rounded-full whitespace-nowrap transition"
                                                },
                                                onclick: move |_| {
                                                    let cur = filters.read().hashtag.clone();
                                                    if cur.as_deref() == Some(tag_clone.as_str()) {
                                                        filters.write().hashtag = None;
                                                    } else {
                                                        filters.write().hashtag = Some(tag_clone.clone());
                                                    }
                                                },
                                                "#{tag} ({count})"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Expandable "More" drawer: event type, custom date range, show ended/cancelled
                        if *show_more_filters.read() {
                            div { class: "pt-2 border-t border-border flex flex-wrap items-center gap-3 text-xs",
                                div { class: "flex items-center gap-1 bg-muted rounded-lg p-0.5",
                                    for (et, label) in [
                                        (EventTypeFilter::All, "All Types"),
                                        (EventTypeFilter::Calendar, "Calendar"),
                                        (EventTypeFilter::Meetings, "Meetings"),
                                    ] {
                                        button {
                                            key: "et-{label}",
                                            r#type: "button",
                                            class: if filters.read().event_type_filter == et {
                                                "px-2.5 py-1 rounded-md bg-background font-medium shadow-xs"
                                            } else {
                                                "px-2.5 py-1 rounded-md text-muted-foreground hover:text-foreground"
                                            },
                                            onclick: move |_| filters.write().event_type_filter = et,
                                            "{label}"
                                        }
                                    }
                                }
                                div { class: "flex items-center gap-1.5",
                                    span { class: "text-muted-foreground", "From:" }
                                    input {
                                        r#type: "date",
                                        class: "px-2 py-1 rounded border border-border bg-background",
                                        value: "{filters.read().custom_start_date.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            let v = e.value();
                                            filters.write().custom_start_date = (!v.is_empty()).then_some(v);
                                        },
                                    }
                                    span { class: "text-muted-foreground", "To:" }
                                    input {
                                        r#type: "date",
                                        class: "px-2 py-1 rounded border border-border bg-background",
                                        value: "{filters.read().custom_end_date.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            let v = e.value();
                                            filters.write().custom_end_date = (!v.is_empty()).then_some(v);
                                        },
                                    }
                                }
                                label { class: "flex items-center gap-1.5 cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: !filters.read().hide_ended,
                                        onchange: move |e| filters.write().hide_ended = !e.checked(),
                                    }
                                    "Show ended"
                                }
                                label { class: "flex items-center gap-1.5 cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: !filters.read().hide_cancelled,
                                        onchange: move |e| filters.write().hide_cancelled = !e.checked(),
                                    }
                                    "Show cancelled"
                                }
                            }
                        }
                    }
                }
                // Status bar
                div { class: "px-4 py-1.5 bg-muted/40 text-xs text-muted-foreground flex items-center justify-between",
                    if active_lens == DiscoveryLens::Calendars {
                        span { "{public_calendars.read().len()} curated calendars" }
                    } else {
                        span { "{filtered_events.read().len()} events" }
                    }
                    if *feed.loading.read() || *lens_loading.read() {
                        span { class: "inline-flex items-center gap-1.5",
                            span { class: "inline-block w-3.5 h-3.5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            "Updating…"
                        }
                    }
                }
            }

            // Happening Now & Starting Soon Strip (Discover lens only)
            NewItemsNotice {
                count: *new_items.count.read(),
                singular: "event",
                plural: "events",
                sticky_top_class: None,
                on_show: move |_| new_items.show.call(()),
            }
            if active_lens == DiscoveryLens::Discover
                && *view_mode.read() != ViewMode::Map
                && !happening_soon.read().is_empty()
                && filters.read().search_term.trim().is_empty()
            {
                div { class: "px-4 pt-4 pb-1",
                    h2 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground mb-2",
                        "Happening Now & Next 24 Hours"
                    }
                    div { class: "flex gap-2.5 overflow-x-auto pb-2 scrollbar-hide",
                        for soon_ev in happening_soon.read().iter() {
                            div {
                                key: "soon-{soon_ev.coordinate()}",
                                class: "w-72 shrink-0 rounded-xl border border-border bg-card shadow-xs",
                                EventCardCompact { event: soon_ev.clone() }
                            }
                        }
                    }
                }
            }

            // Main Content Area
            if !is_client_ready {
                ClientInitializing {}
            } else if active_lens == DiscoveryLens::Calendars {
                if *lens_loading.read() && public_calendars.read().is_empty() {
                    div { class: "p-4 grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for _ in 0..6 {
                            EventCardSkeleton {}
                        }
                    }
                } else if public_calendars.read().is_empty() {
                    div { class: "p-12 text-center text-muted-foreground",
                        p { class: "text-sm", "No public Kind-31924 calendars found yet." }
                    }
                } else {
                    div { class: "p-4 grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for cal in public_calendars.read().iter() {
                            CalendarCollectionCard {
                                key: "pub-cal-{cal.coordinate}",
                                calendar: cal.clone(),
                            }
                        }
                    }
                }
            } else if let Some(err) = feed.error.read().as_ref().or(lens_error.read().as_ref()) {
                div { class: "p-8 text-center space-y-3",
                    p { class: "text-sm text-destructive", "{err}" }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-medium",
                        onclick: move |_| feed.refresh.call(()),
                        "Retry"
                    }
                }
            } else if (active_lens == DiscoveryLens::Discover && is_discover_loading)
                || (active_lens != DiscoveryLens::Discover && *lens_loading.read() && lens_events.read().is_empty())
            {
                div { class: "p-4 grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-3 gap-4",
                    for _ in 0..6 {
                        EventCardSkeleton {}
                    }
                }
            } else if active_lens == DiscoveryLens::NearMe && near_me_point.read().is_none() {
                div { class: "p-12 text-center space-y-3 max-w-md mx-auto",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center",
                        MapPinIcon { class: "w-6 h-6 text-primary".to_string() }
                    }
                    h3 { class: "text-lg font-semibold", "Find events near you" }
                    p { class: "text-sm text-muted-foreground",
                        "Tap \"Use my location\" or type any city above to discover geohash-tagged meetups and conferences nearby."
                    }
                }
            } else if filtered_events.read().is_empty() {
                div { class: "p-12 text-center space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center",
                        CalendarDaysIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                    }
                    h3 { class: "text-lg font-semibold", "No matching events" }
                    p { class: "text-sm text-muted-foreground",
                        if *wot_trusted_only.read() {
                            "No events from your Web of Trust match these filters yet."
                        } else {
                            "Try broadening your time window, toggling the community event relay, or clearing active filters."
                        }
                    }
                    if *wot_trusted_only.read() {
                        button {
                            r#type: "button",
                            class: "mt-1 px-4 py-2 rounded-full bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 transition",
                            onclick: move |_| wot_trusted_only.set(false),
                            "Show all events"
                        }
                    }
                }
            } else {
                match *view_mode.read() {
                    ViewMode::Grid => rsx! {
                        div { class: "p-4 grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-3 gap-4",
                            for event in filtered_events.read().iter() {
                                EventCard {
                                    key: "{event.coordinate()}",
                                    event: event.clone(),
                                }
                            }
                        }
                    },
                    ViewMode::List => rsx! {
                        div { class: "p-4 max-w-3xl mx-auto space-y-2",
                            for event in filtered_events.read().iter() {
                                match event {
                                    UnifiedEvent::Calendar(cal) => rsx! {
                                        CalendarEventEmbedCard {
                                            key: "list-{cal.coordinate}",
                                            event: cal.clone(),
                                            compact: false,
                                            show_rsvp_row: true,
                                            show_save: true,
                                        }
                                    },
                                    UnifiedEvent::Live(_) => rsx! {
                                        EventCard {
                                            key: "list-{event.coordinate()}",
                                            event: event.clone(),
                                        }
                                    },
                                }
                            }
                        }
                    },
                    ViewMode::Split => rsx! {
                        div { class: "p-4 grid grid-cols-1 lg:grid-cols-12 gap-4 items-start",
                            div { class: "lg:col-span-6 xl:col-span-5 space-y-3",
                                for event in filtered_events.read().iter() {
                                    {
                                        let ev_naddr = event.naddr().to_string();
                                        let is_hovered = hovered_event_id.read().as_deref() == Some(ev_naddr.as_str());
                                        rsx! {
                                            div {
                                                key: "split-{event.coordinate()}",
                                                class: if is_hovered {
                                                    "rounded-xl ring-2 ring-primary transition"
                                                } else {
                                                    "rounded-xl transition"
                                                },
                                                onmouseenter: move |_| hovered_event_id.set(Some(ev_naddr.clone())),
                                                onmouseleave: move |_| hovered_event_id.set(None),
                                                EventCard { event: event.clone() }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "lg:col-span-6 xl:col-span-7 lg:sticky lg:top-40",
                                EventMap {
                                    events: filtered_events.read().clone(),
                                    height: "calc(100vh - 190px)".to_string(),
                                    hovered_event_id: hovered_event_id.read().clone(),
                                    on_hover_event: Some(EventHandler::new(move |id| hovered_event_id.set(id))),
                                    on_search_area: Some(on_search_area),
                                    user_location: *near_me_point.read(),
                                    searching_area: *searching_area.read(),
                                }
                            }
                        }
                    },
                    ViewMode::Map => rsx! {
                        div { class: "p-4",
                            EventMap {
                                events: filtered_events.read().clone(),
                                height: "calc(100vh - 220px)".to_string(),
                                hovered_event_id: hovered_event_id.read().clone(),
                                on_hover_event: Some(EventHandler::new(move |id| hovered_event_id.set(id))),
                                on_search_area: Some(on_search_area),
                                user_location: *near_me_point.read(),
                                searching_area: *searching_area.read(),
                            }
                        }
                    },
                }
            }

            // Pagination sentinel + retry notice (Discover lens outside Map/search)
            if active_lens == DiscoveryLens::Discover
                && matches!(*view_mode.read(), ViewMode::Grid | ViewMode::List | ViewMode::Split)
                && search_results.read().is_none()
            {
                if feed.load_more_error.read().is_some() {
                    div { class: "p-4",
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                } else if *feed.has_more.read() && !filtered_events.read().is_empty() {
                    div { id: "{feed.sentinel_id}", class: "p-6 flex justify-center",
                        if *feed.loading_more.read() {
                            span { class: "flex items-center gap-2 text-xs text-muted-foreground",
                                span { class: "inline-block w-4 h-4 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                                "Loading more events…"
                            }
                        }
                    }
                } else if !*feed.has_more.read() && !filtered_events.read().is_empty() {
                    div { class: "p-4 text-center text-muted-foreground text-xs",
                        "You've reached the end"
                    }
                }
            }
        }
    }
}
