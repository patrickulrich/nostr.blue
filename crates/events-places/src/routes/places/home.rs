use nostrblue_protocol::CompactSortExt;
use super::{ACTION, FIELD};
use crate::components::icons::{
    AwardIcon, BitcoinIcon, CalendarDaysIcon, ClockIcon, CompassIcon, ExternalLinkIcon, ListIcon,
    LockIcon, MapPinIcon, PinIcon, PlusIcon, SearchIcon, ShuffleIcon, SparklesIcon, UsersIcon,
    XIcon,
};
use crate::components::places::amenity_filter::AmenityFilter;
use crate::components::places::editor::PlaceEditorModal;
use crate::components::places::location_prompt::{LocationResult, PlacesLocationSearch};
use crate::components::places::place_card::PlaceCard;
use crate::components::{DomainBoardsRail, PublishQueueIndicator};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::{
    components::map::MapCanvas,
    platform::map::{GeoJsonLayerSpec, MapHandle, MapJsEvent, MapPoint},
    routes::MapQuery,
    services::{
        places::{self, Place},
        places_directory as directory,
    },
    stores::{
        calendar_store::{self, UnifiedEvent},
        map_cache,
        map_store::{self, MapLayer},
        nostr_client, places_store, settings_store,
        social::wot_store,
        trip_companion_store,
    },
};
use dioxus::prelude::*;
use nostrblue_protocol::pinboards::BoardDomainId;
use nostrblue_protocol::places::{visible_geohash_cells, Bounds, Point};
use nostrblue_services_api::btcmap::{Calendar as BtcMapCalendar, Meetup as BtcMapMeetup};

const PLACES_LOCATION_KEY: &str = "nostr_blue_places_location";
const PLACES_CITY_KEY: &str = "nostr_blue_places_city";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedLocation {
    lat: f64,
    lon: f64,
    display_name: String,
    city: Option<String>,
    state: Option<String>,
}

fn load_cached_location() -> Option<CachedLocation> {
    crate::platform::storage::get(PLACES_LOCATION_KEY).ok()
}

fn save_cached_location(loc: &CachedLocation) {
    let _ = crate::platform::storage::set(PLACES_LOCATION_KEY, loc);
    if let Some(city) = &loc.city {
        let _ = crate::platform::storage::set(PLACES_CITY_KEY, city);
    }
}

#[component]
pub fn PlacesHome() -> Element {
    let mut location = use_signal(|| {
        load_cached_location().or_else(|| {
            let view = map_store::last_view().filter(|v| v.zoom >= 10.)?;
            Some(CachedLocation {
                lat: view.center.lat,
                lon: view.center.lon,
                display_name: "Last map area".into(),
                city: None,
                state: None,
            })
        })
    });
    let mut picker = use_signal(|| location.peek().is_none());
    let mut tab = use_signal(|| "Nearby");
    let mut show_place_editor = use_signal(|| false);
    let nav = use_navigator();

    // Consume one-shot `+ → Place` launcher modal intent.
    use_effect(move || {
        use crate::stores::back_navigation::{CreateModalIntent, PENDING_CREATE_MODAL};
        if *PENDING_CREATE_MODAL.read() == Some(CreateModalIntent::Place) {
            let _ = PENDING_CREATE_MODAL.write().take();
            if *nostr_client::HAS_SIGNER.peek() {
                picker.set(false);
                show_place_editor.set(true);
            }
        }
    });

    let area_label = location()
        .map(|l| l.display_name)
        .unwrap_or_else(|| "Choose area".into());

    rsx! {
        div { class: "flex flex-col h-[calc(100dvh-4rem)] md:h-dvh min-h-[28rem]",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top shrink-0",
                div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "flex items-center gap-1.5 min-w-0",
                            MapPinIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                "Places"
                            }
                        }
                        // Desktop inline tabs
                        nav { class: "hidden sm:flex items-center gap-1 ml-3",
                            for title in ["Nearby", "Trip Boards", "Passport", "Guides", "Communities"] {
                                button {
                                    key: "dtab-{title}",
                                    r#type: "button",
                                    class: if tab() == title {
                                        "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer whitespace-nowrap"
                                    } else {
                                        "px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer whitespace-nowrap"
                                    },
                                    onclick: move |_| tab.set(title),
                                    "{title}"
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-xs font-medium bg-muted/80 hover:bg-accent text-foreground max-w-40 sm:max-w-52 transition cursor-pointer",
                            onclick: move |_| picker.set(true),
                            title: "Change search area",
                            CompassIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                            span { class: "truncate", "{area_label}" }
                        }
                        PublishQueueIndicator {}
                    }
                }
                // Mobile horizontal tabs row
                div { class: "flex sm:hidden items-center gap-1 px-3 pb-2 overflow-x-auto scrollbar-none",
                    for title in ["Nearby", "Trip Boards", "Passport", "Guides", "Communities"] {
                        button {
                            key: "mtab-{title}",
                            r#type: "button",
                            class: if tab() == title {
                                "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                            } else {
                                "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                            },
                            onclick: move |_| tab.set(title),
                            "{title}"
                        }
                    }
                }
            }

            if tab() == "Trip Boards" {
                TripBoardsBrowser {}
            } else if tab() == "Passport" {
                TravelPassportTab {}
            } else if tab() == "Communities" {
                CommunityRanking {}
            } else if tab() == "Guides" {
                super::guides::GuideBrowser {}
            } else if let Some(loc) = location()
                && let Some(point) = Point::new(loc.lat, loc.lon)
            {
                for _ in std::iter::once(()) {
                    Directory {
                        key: "{loc.lat}/{loc.lon}",
                        start: point,
                        city_hint: loc.city.clone(),
                    }
                }
            } else {
                div { class: "m-auto text-center p-6 max-w-md space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-2xl bg-primary/10 text-primary flex items-center justify-center",
                        MapPinIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "font-bold text-xl text-foreground",
                        "Explore local places & plan trips"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Discover open cafes, Bitcoin-friendly merchants, community reviews, and collaborative Trip Boards anywhere."
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| picker.set(true),
                        CompassIcon { class: "w-4 h-4".to_string() }
                        "Choose an area"
                    }
                }
            }

            if picker() {
                PlacesLocationSearch {
                    on_close: move |_| picker.set(false),
                    on_select: move |l: LocationResult| {
                        let loc = CachedLocation {
                            lat: l.lat,
                            lon: l.lon,
                            display_name: l.display_name,
                            city: l.city,
                            state: l.state,
                        };
                        save_cached_location(&loc);
                        location.set(Some(loc));
                        picker.set(false);
                        tab.set("Nearby");
                    },
                }
            }

            if show_place_editor() {
                {
                    let (lat, lng) = location()
                        .map(|l| (l.lat, l.lon))
                        .or_else(|| map_store::last_view().map(|v| (v.center.lat, v.center.lon)))
                        .unwrap_or((37.7749, -122.4194));
                    rsx! {
                        PlaceEditorModal {
                            lat,
                            lng,
                            on_close: move |_| show_place_editor.set(false),
                            on_created: move |created: Place| {
                                show_place_editor.set(false);
                                nav.push(super::place_route(&created));
                            },
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct Row {
    place: Place,
    stars: f64,
    count: usize,
    network: f64,
    open_at_selected: Option<bool>,
}

fn full_map(center: Point, add: bool) -> crate::route_paths::RoutePath {
    let mut query = MapQuery::layers(vec![MapLayer::Places, MapLayer::BtcMap]);
    query.0.point = Some(center);
    query.0.z = Some(14);
    if add {
        query.0.mode = Some("add".into())
    }
    crate::route_paths::maps_with_query(&(query))
}

const OPEN_OFFSET_PRESETS: &[(&str, i64)] = &[
    ("Now", 0),
    ("+2h", 2 * 3600),
    ("Tonight", 6 * 3600),
    ("Tomorrow", 24 * 3600),
];

#[component]
fn Directory(start: Point, #[props(default)] city_hint: Option<String>) -> Element {
    let mut center = use_signal(|| start);
    let mut radius_km = use_signal(|| 5.0_f64);
    let mut category = use_signal(|| None::<String>);
    let mut input = use_signal(String::new);
    let mut keyword = use_signal(String::new);
    let mut show_map = use_signal(|| false);
    let mut filters = use_signal(std::collections::BTreeSet::<&'static str>::new);
    let mut open_offset_secs = use_signal(|| 0_i64);
    let mut sort = use_signal(|| "Nearest".to_string());
    let mut spun_place = use_signal(|| None::<Place>);

    let (catalog, status) =
        places_store::use_merchants(settings_store::SETTINGS.peek().maps.btcmap_url.clone());
    // 1. Nostr kind-37515 places via geohash
    let nostr = use_resource(move || directory::nearby(center(), radius_km()));
    // 2. OpenStreetMap POIs (Overpass / Nominatim)
    let osm = use_resource(move || directory::search(center(), radius_km(), category(), keyword()));
    // 3. BTCMap v4 API hydrated nearby merchants (fills full names/OSM IDs/payment badges even when CDN snapshot is sparse)
    let btcmap_nearby = use_resource(move || {
        let p = center();
        let r = radius_km();
        async move {
            let Ok(c) = directory::client() else {
                return Vec::new();
            };
            let rows = c.viewport_search(p, r).await.unwrap_or_default();
            places_store::merge_merchant_details_batch(&rows);
            rows
        }
    });
    // 4. BTCMap v4 API text search when keyword >= 3 chars
    let bitcoin = use_resource(move || {
        let q = keyword();
        let p = center();
        async move {
            if q.chars().count() < 3 {
                return Vec::new();
            }
            let Ok(c) = directory::client() else {
                return vec![];
            };
            c.search(&q, p).await.unwrap_or_default()
        }
    });
    // 5. BTCMap v4 API local communities (includes community upcoming_events)
    let areas = use_resource(move || {
        let p = center();
        async move { directory::client().ok()?.communities(p).await.ok() }
    });
    // 6. BTCMap v4 API global/regional Bitcoin meetups (`GET /v4/events`, cached locally)
    let btcmap_meetups = use_resource(move || async move {
        let Ok(c) = directory::client() else {
            return Vec::<BtcMapMeetup>::new();
        };
        let key = format!("{}/events", c.base());
        let mut cal = map_cache::read::<BtcMapCalendar>(key.clone())
            .await
            .unwrap_or_default();
        let now = crate::platform::timestamp::now_secs() as i64;
        if c.meetups(&mut cal, now).await.is_ok() {
            let _ = map_cache::write(key, std::sync::Arc::new(cal.clone())).await;
        }
        cal.events
            .into_values()
            .filter(|m| m.ends_at.unwrap_or(m.starts_at).timestamp() >= now)
            .collect::<Vec<_>>()
    });
    // 7. Nostr NIP-52 geohash-tagged calendar events near center (`kind 31922`/`31923`)
    let nostr_area_events = use_resource(move || {
        let p = center();
        let r = radius_km().max(25.0);
        async move {
            let dy = r / 111.0;
            let dx = dy / p.lat.to_radians().cos().max(0.01);
            let b = Bounds {
                south: (p.lat - dy).max(-90.0),
                north: (p.lat + dy).min(90.0),
                west: (p.lon - dx).max(-180.0),
                east: (p.lon + dx).min(180.0),
            };
            let Some(cov) = visible_geohash_cells(b, 8) else {
                return Vec::<UnifiedEvent>::new();
            };
            let now = crate::platform::timestamp::now_secs();
            calendar_store::fetch_events_by_geohash_cells(
                &cov.cells,
                50,
                &calendar_store::EventRelaySource::AutoWithCommunity,
            )
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.is_cancelled() && e.effective_end_timestamp() >= now)
            .collect::<Vec<_>>()
        }
    });

    // Combined upcoming Bitcoin meetups near this area (BTCMap `/v4/events` + community `upcoming_events`)
    let nearby_btc_events = use_memo(move || {
        let p = center();
        let max_km = radius_km().max(80.0);
        let now = crate::platform::timestamp::now_secs() as i64;
        let mut by_id = std::collections::BTreeMap::<u64, BtcMapMeetup>::new();
        if let Some(list) = &*btcmap_meetups.read() {
            for m in list {
                let dist = places::haversine_km(p.lat, p.lon, m.lat, m.lon);
                if dist <= max_km && m.ends_at.unwrap_or(m.starts_at).timestamp() >= now {
                    by_id.insert(m.id, m.clone());
                }
            }
        }
        if let Some(Some(comms)) = &*areas.read() {
            for area in comms {
                for m in &area.upcoming_events {
                    if m.ends_at.unwrap_or(m.starts_at).timestamp() >= now {
                        by_id.entry(m.id).or_insert_with(|| m.clone());
                    }
                }
            }
        }
        let mut out: Vec<(BtcMapMeetup, f64)> = by_id
            .into_values()
            .map(|m| {
                let d = places::haversine_km(p.lat, p.lon, m.lat, m.lon);
                (m, d)
            })
            .collect();
        out.sort_compact_by_key(|a| a.0.starts_at);
        out
    });

    let sources = use_memo(move || {
        let p = center();
        let radius = radius_km();
        let lat_delta = radius / 111.0 + 0.01;
        let lon_delta = radius / (111.0 * p.lat.to_radians().cos().max(0.01)) + 0.01;
        let term = keyword().to_lowercase();
        let cat = category();
        let language = crate::stores::ui::i18n::ACTIVE_LOCALE.read().code();
        let matches = |v: &Place| {
            term.is_empty()
                || [
                    &v.name,
                    v.cuisine.as_deref().unwrap_or_default(),
                    v.amenity.as_deref().unwrap_or_default(),
                    v.description.as_deref().unwrap_or_default(),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(&term))
        };
        let mut rows = places_store::PLACES
            .read()
            .iter()
            .filter(|v| v.distance(p) <= radius)
            .cloned()
            .collect::<Vec<_>>();
        let mut remote = std::collections::HashSet::new();
        if let Some(Ok(items)) = &*osm.read() {
            remote.extend(items.iter().filter_map(Place::osm));
            rows.extend(items.clone());
        }
        let db = catalog.read();
        rows.extend(
            db.merchants
                .values()
                .filter(|r| {
                    (r.lat - p.lat).abs() <= lat_delta
                        && (((r.lon - p.lon + 180.0).rem_euclid(360.0) - 180.0).abs()
                            <= lon_delta)
                })
                .filter_map(directory::merchant_place),
        );
        if let Some(items) = &*btcmap_nearby.read() {
            for info in items {
                if let Some(mut item) = directory::from_details(info) {
                    if let Some(name) = info
                        .localized_name
                        .as_ref()
                        .and_then(|names| names.get(language))
                    {
                        item.name.clone_from(name);
                    }
                    rows.push(item);
                }
            }
        }
        if let Some(items) = &*bitcoin.read() {
            for info in items {
                if let Some(mut item) = directory::from_details(info) {
                    remote.extend(item.osm());
                    if let Some(name) = info
                        .localized_name
                        .as_ref()
                        .and_then(|names| names.get(language))
                    {
                        item.name.clone_from(name);
                    }
                    rows.push(item)
                }
            }
        }
        directory::merge_within(p, radius, rows)
            .into_iter()
            .filter(|v| {
                (matches(v) || v.osm().is_some_and(|id| remote.contains(&id)))
                    && (cat.is_none() || v.amenity == cat)
            })
            .collect::<Vec<_>>()
    });
    let reviews = use_resource(move || {
        let places = sources();
        async move {
            crate::platform::timer::sleep_ms(200).await;
            directory::reviews(&places).await
        }
    });
    let results = use_memo(move || {
        let active = filters.read();
        let offset = *open_offset_secs.read();
        let reviews = reviews.read();
        let _version = wot_store::WOT_VERSION.read();
        let mut rows = sources()
            .into_iter()
            .filter_map(|place| {
                let merchant = place.btcmap_match.as_ref();
                let open_at_selected = places::open_at_offset(&place, offset);
                let ratings = reviews
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|m| m.get(&place.id));
                let mut count = 0;
                let mut trusted = 0;
                let mut stars = 0.;
                let mut network = 0.;
                for (pk, r) in ratings.into_iter().flatten() {
                    count += 1;
                    stars += 5. * r.rating;
                    if wot_store::is_known_or_trusted(&pk.to_hex()) {
                        trusted += 1;
                        network += 5. * r.rating
                    }
                }
                for &f in active.iter() {
                    let yes = match f {
                        "Open" => open_at_selected == Some(true),
                        "Bitcoin" => merchant.is_some(),
                        "Nostr" => place.coordinate().is_some(),
                        "Lightning" | "NFC" => {
                            merchant.is_some_and(|m| m.payments().any(|p| p == f))
                        }
                        "Verified" => merchant.is_some_and(|m| m.verified_at.is_some()),
                        "Wheelchair" => place.wheelchair.as_deref() == Some("yes"),
                        "Reviewed" => count > 0,
                        "WoT trusted" => trusted > 0,
                        _ => true,
                    };
                    if !yes {
                        return None;
                    }
                }
                Some(Row {
                    place,
                    stars: stars / count.max(1) as f64,
                    count,
                    network: network / f64::from(trusted.max(1)),
                    open_at_selected,
                })
            })
            .collect::<Vec<_>>();
        match sort().as_str() {
            "Top rated" => rows.sort_compact_by(|a, b| b.stars.total_cmp(&a.stars)),
            "Most reviewed" => rows.sort_compact_by_key(|r| std::cmp::Reverse(r.count)),
            "WoT best" => rows.sort_compact_by(|a, b| b.network.total_cmp(&a.network)),
            _ => {}
        }
        rows
    });

    let searching = osm.read().is_none() && nostr.read().is_none();
    let cur_offset = *open_offset_secs.read();
    let city_topic_slug = city_hint
        .as_deref()
        .map(|c| {
            c.trim()
                .to_ascii_lowercase()
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());

    let handle_spin_nearby = move |_| {
        let rows = results.read();
        if rows.is_empty() {
            return;
        }
        let idx = (crate::platform::timestamp::now_millis() as usize) % rows.len();
        if let Some(chosen) = rows.get(idx) {
            spun_place.set(Some(chosen.place.clone()));
        }
    };

    let nostr_events_list = nostr_area_events.read().clone().unwrap_or_default();
    let btc_events_list = nearby_btc_events.read().clone();
    let has_upcoming_events = !btc_events_list.is_empty() || !nostr_events_list.is_empty();
    let results_snapshot = results.read().clone();

    rsx! {
        div { class: "flex flex-col min-h-0 grow",
            // Full-width search, view mode (`List | Map`), and filter toolbar
            div { class: "border-b border-border/70 bg-background/80 backdrop-blur-sm shrink-0",
                div { class: "max-w-6xl mx-auto px-3 sm:px-5 py-3 space-y-2.5",
                    form {
                        class: "flex flex-wrap sm:flex-nowrap items-center gap-2",
                        onsubmit: move |e| {
                            e.prevent_default();
                            keyword.set(input().trim().to_string())
                        },
                        div { class: "relative flex-1 min-w-[12rem]",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                class: "{FIELD} w-full pl-9",
                                r#type: "search",
                                aria_label: "Search places",
                                placeholder: "Coffee, tacos, bike repair, Bitcoin merchants…",
                                value: "{input}",
                                oninput: move |e| {
                                    input.set(e.value());
                                    if input().is_empty() {
                                        keyword.set(String::new())
                                    }
                                },
                            }
                        }
                        button { class: ACTION, r#type: "submit", "Search" }
                        // Full-width List | Map segmented switcher (all screen sizes — no cramped split screen!)
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted border border-border/60 shrink-0",
                            button {
                                r#type: "button",
                                class: if !show_map() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| show_map.set(false),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                                "List"
                            }
                            button {
                                r#type: "button",
                                class: if show_map() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| show_map.set(true),
                                MapPinIcon { class: "w-3.5 h-3.5".to_string() }
                                "Map"
                            }
                        }
                    }

                    AmenityFilter {
                        selected: category(),
                        on_change: move |c| category.set(c),
                    }

                    // Open At… future hours offset + quick filters
                    div { class: "flex items-center gap-1.5 overflow-x-auto pb-0.5 scrollbar-none",
                        div { class: "inline-flex items-center gap-0.5 p-0.5 rounded-full bg-muted/80 shrink-0",
                            ClockIcon { class: "w-3.5 h-3.5 text-muted-foreground ml-1.5 mr-0.5".to_string() }
                            for (label, secs) in OPEN_OFFSET_PRESETS {
                                button {
                                    key: "open-at-{label}",
                                    r#type: "button",
                                    class: if cur_offset == *secs {
                                        "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background text-foreground shadow-xs cursor-pointer whitespace-nowrap"
                                    } else {
                                        "px-2 py-0.5 rounded-full text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer whitespace-nowrap"
                                    },
                                    onclick: move |_| {
                                        open_offset_secs.set(*secs);
                                        if *secs != 0 {
                                            filters.write().insert("Open");
                                        }
                                    },
                                    "{label}"
                                }
                            }
                        }
                        for f in [
                            "Open",
                            "Bitcoin",
                            "Nostr",
                            "Lightning",
                            "NFC",
                            "Verified",
                            "Reviewed",
                            "WoT trusted",
                            "Wheelchair",
                        ] {
                            button {
                                key: "flt-{f}",
                                r#type: "button",
                                class: if filters.read().contains(f) {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-secondary hover:bg-accent text-foreground whitespace-nowrap cursor-pointer"
                                },
                                aria_pressed: filters.read().contains(f),
                                onclick: move |_| {
                                    let mut fs = filters.write();
                                    if !fs.remove(f) {
                                        fs.insert(f);
                                    }
                                },
                                "{f}"
                            }
                        }
                    }

                    // Results summary + Spin Nearby roulette + Sort + Add
                    div { class: "flex gap-2 items-center text-xs flex-wrap",
                        span { class: "text-muted-foreground font-medium",
                            "{results_snapshot.len()} places · within {radius_km():.0} km"
                        }
                        if !results_snapshot.is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-primary/10 text-primary hover:bg-primary/15 font-semibold transition cursor-pointer",
                                title: "Pick a random matching place nearby",
                                onclick: handle_spin_nearby,
                                ShuffleIcon { class: "w-3.5 h-3.5".to_string() }
                                "Spin Nearby"
                            }
                        }
                        if let Some(ref slug) = city_topic_slug {
                            Link {
                                to: crate::route_paths::topic_feed(slug),
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground font-medium transition",
                                title: "Neighborhood discussion board",
                                SparklesIcon { class: "w-3 h-3 text-primary".to_string() }
                                "#{slug}"
                            }
                        }
                        select {
                            aria_label: "Sort places",
                            class: "rounded-lg bg-background border border-border px-2 py-1 text-xs ml-auto",
                            onchange: move |e| sort.set(e.value()),
                            for s in ["Nearest", "Top rated", "Most reviewed", "WoT best"] {
                                option { value: s, "{s}" }
                            }
                        }
                    }
                }
            }

            if show_map() {
                // Dedicated full-width interactive map view (no cramped split screen!)
                PlacesFullMapView {
                    center: center(),
                    rows: results_snapshot,
                    btc_events: btc_events_list,
                    on_search_area: move |(new_center, new_radius): (Point, f64)| {
                        center.set(new_center);
                        radius_km.set(new_radius);
                    },
                    on_back_to_list: move |_| show_map.set(false),
                }
            } else {
                // Full-width spacious scrollable directory view
                div { class: "flex-1 overflow-y-auto scrollbar-minimal",
                    div { class: "max-w-6xl mx-auto px-3 sm:px-5 py-4 space-y-5",
                        // Spin Nearby roulette spotlight
                        if let Some(ref pick) = *spun_place.read() {
                            div { class: "rounded-2xl border border-primary/40 bg-primary/5 p-4 space-y-2",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "inline-flex items-center gap-1.5 text-xs font-bold uppercase tracking-wide text-primary",
                                        SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Tonight's Pick"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                        onclick: move |_| spun_place.set(None),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                div { class: "flex items-center justify-between gap-3",
                                    div { class: "min-w-0",
                                        p { class: "font-semibold text-base text-foreground truncate", "{pick.name}" }
                                        if let Some(ref am) = pick.amenity {
                                            p { class: "text-xs text-muted-foreground",
                                                "{places::amenity_display_name(am)}"
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent cursor-pointer",
                                            onclick: handle_spin_nearby,
                                            "Again"
                                        }
                                        Link {
                                            to: super::place_route(pick),
                                            class: "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90",
                                            "Open"
                                        }
                                    }
                                }
                            }
                        }

                        // Local Bitcoin Communities banner (BTCMap API)
                        if let Some(Some(list)) = &*areas.read()
                            && !list.is_empty()
                        {
                            div { class: "flex flex-wrap gap-2",
                                for area in list.iter().take(3) {
                                    if crate::utils::validation::is_valid_http_url(&area.website_url) {
                                        a {
                                            key: "area-{area.name}",
                                            class: "inline-flex items-center gap-2 px-3.5 py-2 rounded-xl bg-orange-500/10 border border-orange-500/20 text-xs font-medium text-foreground hover:bg-orange-500/15 transition",
                                            href: area.website_url.clone(),
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            BitcoinIcon { class: "w-3.5 h-3.5 text-orange-500 shrink-0".to_string() }
                                            span {
                                                "{area.name} · {area.upcoming_events.len()} upcoming event"
                                                if area.upcoming_events.len() != 1 { "s" }
                                            }
                                            ExternalLinkIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                                        }
                                    }
                                }
                            }
                        }

                        // Upcoming Bitcoin & Nostr Events near this area (BTCMap API + NIP-52 Nostr)
                        if has_upcoming_events {
                            section { class: "space-y-2.5",
                                div { class: "flex items-center justify-between gap-2",
                                    h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                                        CalendarDaysIcon { class: "w-4 h-4 text-orange-500".to_string() }
                                        "Upcoming Local & Bitcoin Events"
                                    }
                                    Link {
                                        to: crate::route_paths::events(),
                                        class: "text-xs font-medium text-primary hover:underline",
                                        "All Events →"
                                    }
                                }
                                div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3",
                                    // BTCMap API events
                                    for (ev, dist_km) in btc_events_list.iter().take(6) {
                                        div {
                                            key: "btc-ev-{ev.id}",
                                            class: "rounded-2xl border border-orange-500/25 bg-orange-500/5 p-3.5 flex flex-col justify-between gap-2",
                                            div { class: "space-y-1",
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-orange-500/15 text-orange-600 dark:text-orange-400",
                                                        BitcoinIcon { class: "w-3 h-3".to_string() }
                                                        "BTCMap Event"
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                        "{places::format_distance_km(*dist_km)}"
                                                    }
                                                }
                                                p { class: "text-sm font-semibold text-foreground leading-snug break-words",
                                                    "{ev.name}"
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    {ev.starts_at.format("%a, %b %e · %H:%M UTC").to_string()}
                                                }
                                            }
                                            div { class: "flex flex-wrap items-center gap-3 pt-1 text-xs",
                                                if crate::utils::validation::is_valid_http_url(&ev.website) {
                                                    a {
                                                        href: ev.website.clone(),
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "inline-flex items-center gap-1 font-semibold text-primary hover:underline",
                                                        "Event Details"
                                                        ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                                    }
                                                }
                                                if let Some(osm_id) = ev
                                                    .place_osm_id
                                                    .as_deref()
                                                    .and_then(|s| s.parse::<nostrblue_protocol::places::OsmId>().ok())
                                                {
                                                    Link {
                                                        to: super::osm_route(&osm_id),
                                                        class: "font-medium text-muted-foreground hover:text-foreground hover:underline",
                                                        "Venue →"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    // Nostr NIP-52 nearby events
                                    for ev in nostr_events_list.iter().take(6) {
                                        {
                                            let naddr = ev.naddr().to_string();
                                            let date_label = chrono::DateTime::from_timestamp(
                                                ev.start_timestamp() as i64,
                                                0,
                                            )
                                            .map(|dt| dt.format("%a, %b %e · %H:%M UTC").to_string())
                                            .unwrap_or_else(|| "Upcoming".to_string());
                                            let loc_label = ev.locations().first().cloned();
                                            rsx! {
                                                Link {
                                                    key: "nostr-ev-{ev.coordinate()}",
                                                    to: crate::route_paths::calendar_event_detail(&naddr, Some("places")),
                                                    class: "rounded-2xl border border-border/80 bg-card hover:border-primary/40 p-3.5 flex flex-col justify-between gap-2 transition",
                                                    div { class: "space-y-1",
                                                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary w-fit",
                                                            CalendarDaysIcon { class: "w-3 h-3".to_string() }
                                                            "Nostr Event"
                                                        }
                                                        p { class: "text-sm font-semibold text-foreground leading-snug break-words",
                                                            "{ev.title()}"
                                                        }
                                                        p { class: "text-xs text-muted-foreground", "{date_label}" }
                                                        if let Some(loc) = loc_label {
                                                            p { class: "text-[11px] text-muted-foreground line-clamp-1", "{loc}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if searching {
                            div { class: "grid grid-cols-1 lg:grid-cols-2 gap-3.5 animate-pulse",
                                for i in 0..6 {
                                    div {
                                        key: "place-skel-{i}",
                                        class: "h-28 rounded-2xl bg-muted/70",
                                    }
                                }
                            }
                        }
                        if matches!(&*osm.read(), Some(Err(_))) {
                            p { class: "text-muted-foreground text-xs",
                                "OpenStreetMap results unavailable — showing Nostr & BTCMap places."
                            }
                        }
                        if !status().is_empty() {
                            p { class: "text-muted-foreground text-xs", "{status}" }
                        }
                        if results_snapshot.is_empty() && !searching {
                            div { class: "p-10 text-center text-muted-foreground space-y-2 border border-dashed border-border rounded-2xl",
                                MapPinIcon { class: "w-8 h-8 mx-auto opacity-40".to_string() }
                                p { class: "text-sm font-semibold text-foreground",
                                    "No places match within {radius_km():.0} km."
                                }
                                p { class: "text-xs",
                                    "Try clearing filters, expanding your search area in Map view, or choosing a nearby city."
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 lg:grid-cols-2 gap-3.5",
                                for r in results_snapshot.iter() {
                                    PlaceCard {
                                        key: "{r.place.id}",
                                        place: r.place.clone(),
                                        user_lat: center().lat,
                                        user_lon: center().lon,
                                        rating: r.stars,
                                        count: r.count,
                                        open_override: Some(r.open_at_selected),
                                    }
                                }
                            }
                        }

                        // Quiet below-the-list collaborative Trip Boards rail (§15)
                        DomainBoardsRail {
                            domain: BoardDomainId::TripBoard,
                            heading: Some("Collaborative Trip Boards".to_string()),
                            subtitle: Some("Curated itineraries & map pinboards from Nostr".to_string()),
                            limit: 10,
                        }

                        a {
                            class: "block pt-2 text-[11px] text-muted-foreground hover:underline",
                            href: "https://www.openstreetmap.org/copyright",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "© OpenStreetMap contributors · BTCMap v4 · Nostr (kind 37515)"
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
enum SelectedMapMarker {
    Place(Box<Row>),
    Meetup(BtcMapMeetup),
}

#[component]
fn PlacesFullMapView(
    center: Point,
    rows: Vec<Row>,
    btc_events: Vec<(BtcMapMeetup, f64)>,
    on_search_area: EventHandler<(Point, f64)>,
    on_back_to_list: EventHandler<()>,
) -> Element {
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let mut view = use_signal(|| center);
    let mut view_radius_km = use_signal(|| 5.0_f64);
    let mut error = use_signal(String::new);
    let mut selected = use_signal(|| None::<SelectedMapMarker>);

    let rows_for_effect = rows.clone();
    let events_for_effect = btc_events.clone();
    use_effect(use_reactive(
        (&*ready.read(), &rows_for_effect, &events_for_effect),
        move |(is_ready, rows_list, events_list)| {
            if !is_ready {
                return;
            }
            let pins = rows_list
                .iter()
                .map(|r| MapPoint {
                    id: r.place.id.clone(),
                    name: r.place.name.clone(),
                    point: r.place.point(),
                    highlight: r.place.btcmap_match.is_some(),
                })
                .collect::<Vec<_>>();
            handle.set_points("directory", &pins, "#9333ea");

            let meetup_features: Vec<serde_json::Value> = events_list
                .iter()
                .filter_map(|(ev, _)| {
                    let pt = Point::new(ev.lat, ev.lon)?;
                    Some(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Point", "coordinates": [pt.lon, pt.lat] },
                        "properties": {
                            "id": ev.id.to_string(),
                            "name": format!("{} · {}", ev.name, ev.starts_at.date_naive()),
                        }
                    }))
                })
                .collect();
            handle.upsert_geojson_layer(
                "meetups",
                &serde_json::json!({
                    "type": "FeatureCollection",
                    "features": meetup_features
                }),
                &GeoJsonLayerSpec {
                    color: "#ea580c".into(),
                    radius: 8,
                    cluster_radius: Some(42),
                    direction_property: None,
                },
            );
        },
    ));

    let rows_for_click = rows.clone();
    let events_for_click = btc_events.clone();

    rsx! {
        div { class: "relative flex-1 min-h-[24rem] isolate overflow-hidden",
            MapCanvas {
                handle,
                center,
                zoom: 13,
                interactive: true,
                on_event: move |e| match e {
                    MapJsEvent::Ready { .. } => ready.set(true),
                    MapJsEvent::Viewport(v) => {
                        view.set(v.center);
                        view_radius_km.set(v.radius_km.clamp(2.0, 25.0));
                    }
                    MapJsEvent::FeatureSelect { layer, id, .. } => {
                        if layer == "meetups" {
                            if let Ok(mid) = id.parse::<u64>()
                                && let Some((ev, _)) = events_for_click.iter().find(|(m, _)| m.id == mid)
                            {
                                selected.set(Some(SelectedMapMarker::Meetup(ev.clone())));
                            }
                        } else if let Some(row) = rows_for_click.iter().find(|r| r.place.id == id) {
                            selected.set(Some(SelectedMapMarker::Place(Box::new(row.clone()))));
                        }
                    }
                    MapJsEvent::Error { message } => error.set(message),
                    _ => {}
                },
            }

            // Floating map action bar
            div { class: "absolute top-3 left-3 right-12 flex flex-wrap gap-2 items-center pointer-events-none",
                button {
                    r#type: "button",
                    class: "pointer-events-auto px-3.5 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground shadow-md hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| on_search_area.call((view(), view_radius_km())),
                    "Search this area"
                }
                button {
                    r#type: "button",
                    class: "pointer-events-auto inline-flex items-center gap-1.5 px-3 py-2 rounded-full text-xs font-semibold bg-background/95 backdrop-blur-md border border-border shadow-md hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_back_to_list.call(()),
                    ListIcon { class: "w-3.5 h-3.5".to_string() }
                    "List ({rows.len()})"
                }
                Link {
                    class: "pointer-events-auto inline-flex items-center gap-1 px-3 py-2 rounded-full text-xs font-medium bg-background/95 backdrop-blur-md border border-border shadow-md hover:bg-accent transition",
                    to: full_map(view(), false),
                    "Open in Maps"
                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                }
                if !error().is_empty() {
                    span { class: "pointer-events-auto text-xs bg-background/95 border border-border rounded-lg px-2.5 py-1.5 shadow",
                        "{error}"
                    }
                }
            }

            // Floating bottom preview card when user selects a marker on the map
            if let Some(marker) = selected.read().clone() {
                div { class: "absolute bottom-4 left-3 right-3 sm:left-1/2 sm:-translate-x-1/2 sm:w-full sm:max-w-md z-10",
                    match marker {
                        SelectedMapMarker::Place(row) => rsx! {
                            div { class: "rounded-2xl border border-border bg-background/95 backdrop-blur-md shadow-xl p-3.5 space-y-2",
                                div { class: "flex items-start justify-between gap-2",
                                    div { class: "min-w-0",
                                        p { class: "text-sm font-bold text-foreground truncate", "{row.place.name}" }
                                        div { class: "flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground mt-0.5",
                                            if let Some(ref am) = row.place.amenity {
                                                span { "{places::amenity_display_name(am)}" }
                                                span { "·" }
                                            }
                                            span { "{places::format_distance_km(row.place.distance(center))}" }
                                            if row.place.btcmap_match.is_some() {
                                                span { class: "inline-flex items-center gap-0.5 text-orange-600 dark:text-orange-400 font-semibold",
                                                    BitcoinIcon { class: "w-3 h-3".to_string() }
                                                    "Bitcoin"
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer shrink-0",
                                        onclick: move |_| selected.set(None),
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                                div { class: "flex items-center justify-end gap-2",
                                    Link {
                                        to: super::place_route(&row.place),
                                        class: "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                        "View Place →"
                                    }
                                }
                            }
                        },
                        SelectedMapMarker::Meetup(ev) => rsx! {
                            div { class: "rounded-2xl border border-orange-500/30 bg-background/95 backdrop-blur-md shadow-xl p-3.5 space-y-2",
                                div { class: "flex items-start justify-between gap-2",
                                    div { class: "min-w-0",
                                        span { class: "inline-flex items-center gap-1 text-[10px] font-semibold text-orange-600 dark:text-orange-400",
                                            BitcoinIcon { class: "w-3 h-3".to_string() }
                                            "Bitcoin Event (BTCMap)"
                                        }
                                        p { class: "text-sm font-bold text-foreground break-words", "{ev.name}" }
                                        p { class: "text-xs text-muted-foreground",
                                            {ev.starts_at.format("%a, %b %e · %H:%M UTC").to_string()}
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer shrink-0",
                                        onclick: move |_| selected.set(None),
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                                div { class: "flex items-center justify-end gap-2",
                                    if crate::utils::validation::is_valid_http_url(&ev.website) {
                                        a {
                                            href: ev.website.clone(),
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-1 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-orange-500 text-white hover:bg-orange-600 transition",
                                            "Event Details"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn TripBoardsBrowser() -> Element {
    let mut boards = use_signal(Vec::<crate::lifecycle::PinboardSummary>::new);
    let mut loading = use_signal(|| true);
    let guard = use_stale_guard();

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            if let Some(port) = crate::lifecycle::pinboard_query_port()
                && let Ok(found) = port.fetch_pinboards_by_domain(BoardDomainId::TripBoard, 40).await
                && !guard.is_stale(stamp)
            {
                boards.set(found);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    let items = boards.read().clone();

    rsx! {
        section { class: "max-w-6xl w-full mx-auto px-4 py-5 space-y-5 overflow-y-auto scrollbar-minimal",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                div {
                    h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                        PinIcon { class: "w-5 h-5 text-primary".to_string(), filled: false }
                        "Trip Planning Boards"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Collaborative itineraries powered by NBIP-01 Pinboards — map routes, day sections, private packing lists, and GPX exports."
                    }
                }
                Link {
                    to: crate::route_paths::pinboard_new(),
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition self-start sm:self-auto",
                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "New Trip Board"
                }
            }

            if *loading.read() {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 animate-pulse",
                    for i in 0..6 {
                        div {
                            key: "tb-skel-{i}",
                            class: "rounded-2xl border border-border bg-card overflow-hidden",
                            div { class: "h-36 bg-muted" }
                            div { class: "p-3.5 space-y-2",
                                div { class: "h-4 w-2/3 bg-muted rounded" }
                                div { class: "h-3 w-full bg-muted rounded" }
                            }
                        }
                    }
                }
            } else if items.is_empty() {
                div { class: "text-center py-14 border border-dashed border-border rounded-2xl space-y-3",
                    CompassIcon { class: "w-9 h-9 mx-auto text-muted-foreground/50".to_string() }
                    p { class: "text-sm font-semibold text-foreground",
                        "No Trip Boards published on your relays yet"
                    }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                        "Start a Trip Board to pin cafes, stays, sights, and events with Day 1 / Day 2 sections, an interactive route map, and GPX export."
                    }
                    Link {
                        to: crate::route_paths::pinboard_new(),
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "Create First Trip Board"
                    }
                }
            } else {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                    for board in items.iter() {
                        Link {
                            key: "{board.a_tag}",
                            to: crate::route_paths::pinboard_detail(&board.naddr),
                            class: "group rounded-2xl border border-border/80 bg-card overflow-hidden hover:border-primary/40 hover:shadow-md transition flex flex-col",
                            div { class: "relative h-36 bg-muted overflow-hidden",
                                if let Some(ref img) = board.image {
                                    img {
                                        src: "{img}",
                                        alt: "{board.title}",
                                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                        loading: "lazy",
                                    }
                                } else {
                                    div { class: "w-full h-full bg-gradient-to-br from-primary/20 via-muted to-emerald-500/15 flex items-center justify-center",
                                        CompassIcon { class: "w-8 h-8 text-primary/60".to_string() }
                                    }
                                }
                                if board.collaborative {
                                    span { class: "absolute top-2.5 right-2.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background/85 backdrop-blur-sm text-foreground",
                                        UsersIcon { class: "w-3 h-3 text-primary".to_string() }
                                        "Collaborative"
                                    }
                                }
                            }
                            div { class: "p-3.5 space-y-1.5 flex-1 flex flex-col",
                                h3 { class: "font-semibold text-sm text-foreground group-hover:text-primary transition-colors line-clamp-1",
                                    "{board.title}"
                                }
                                if let Some(ref desc) = board.description {
                                    p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                                }
                                div { class: "flex flex-wrap gap-1 pt-2 mt-auto",
                                    for tag in board.tags.iter().take(4) {
                                        span {
                                            key: "{board.a_tag}-{tag}",
                                            class: "px-2 py-0.5 rounded-full text-[10px] font-medium bg-muted text-muted-foreground",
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
}

#[component]
fn TravelPassportTab() -> Element {
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);

    use_effect(use_reactive(&has_signer, move |signed_in| {
        if signed_in {
            spawn(async {
                let _ = trip_companion_store::load_travel_passport().await;
            });
        }
    }));

    let passport_visits = trip_companion_store::TRAVEL_PASSPORT.read().visits.clone();
    let unique_cities: std::collections::BTreeSet<String> = passport_visits
        .iter()
        .filter_map(|v| v.city.as_deref())
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let btc_checkins = passport_visits.iter().filter(|v| v.paid_bitcoin).count();

    use_effect(move || {
        if !*ready.read() {
            return;
        }
        let visits = trip_companion_store::TRAVEL_PASSPORT.read().visits.clone();
        let regular_pts: Vec<MapPoint> = visits
            .iter()
            .filter(|v| !v.paid_bitcoin)
            .filter_map(|v| {
                Point::new(v.lat, v.lon).map(|pt| MapPoint {
                    id: v.target.clone(),
                    name: v.name.clone(),
                    point: pt,
                    highlight: false,
                })
            })
            .collect();
        let btc_pts: Vec<MapPoint> = visits
            .iter()
            .filter(|v| v.paid_bitcoin)
            .filter_map(|v| {
                Point::new(v.lat, v.lon).map(|pt| MapPoint {
                    id: v.target.clone(),
                    name: v.name.clone(),
                    point: pt,
                    highlight: true,
                })
            })
            .collect();
        handle.set_points("passport-std", &regular_pts, "#10b981");
        handle.set_points("passport-btc", &btc_pts, "#f97316");
        let all_pts: Vec<MapPoint> = visits
            .iter()
            .filter_map(|v| {
                Point::new(v.lat, v.lon).map(|pt| MapPoint {
                    id: v.target.clone(),
                    name: v.name.clone(),
                    point: pt,
                    highlight: v.paid_bitcoin,
                })
            })
            .collect();
        if all_pts.len() >= 2 {
            handle.fit_points(&all_pts);
        } else if let Some(only) = all_pts.first() {
            handle.set_pin(Some(only.point));
        }
    });

    rsx! {
        section { class: "max-w-6xl w-full mx-auto px-4 py-5 space-y-5 overflow-y-auto scrollbar-minimal",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-2",
                div {
                    h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                        AwardIcon { class: "w-5 h-5 text-primary".to_string() }
                        "Travel Scratch Map Passport"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Your private NIP-44 encrypted travel log (`kind 30078`) — populated automatically whenever you Check In at a place."
                    }
                }
                span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-medium bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 self-start sm:self-auto",
                    LockIcon { class: "w-3 h-3".to_string() }
                    "Encrypted & Private"
                }
            }

            if !has_signer {
                div { class: "text-center py-14 border border-dashed border-border rounded-2xl space-y-2.5",
                    LockIcon { class: "w-9 h-9 mx-auto text-muted-foreground/50".to_string() }
                    p { class: "text-sm font-semibold text-foreground",
                        "Sign in to unlock your private Travel Passport"
                    }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                        "Your passport stamps, scratch map coordinates, and Bitcoin circular-economy check-ins sync exclusively via your encrypted Private Outbox."
                    }
                }
            } else {
                // Summary tiles
                div { class: "grid grid-cols-3 gap-3",
                    div { class: "rounded-2xl border border-border/80 bg-card p-3.5 text-center",
                        p { class: "text-2xl font-bold text-foreground", "{passport_visits.len()}" }
                        p { class: "text-[11px] text-muted-foreground", "Places Visited" }
                    }
                    div { class: "rounded-2xl border border-border/80 bg-card p-3.5 text-center",
                        p { class: "text-2xl font-bold text-foreground", "{unique_cities.len()}" }
                        p { class: "text-[11px] text-muted-foreground", "Cities Explored" }
                    }
                    div { class: "rounded-2xl border border-border/80 bg-card p-3.5 text-center",
                        p { class: "text-2xl font-bold text-orange-500", "{btc_checkins}" }
                        p { class: "text-[11px] text-muted-foreground", "Bitcoin Check-Ins" }
                    }
                }

                if passport_visits.is_empty() {
                    div { class: "text-center py-12 border border-dashed border-border rounded-2xl space-y-2",
                        CompassIcon { class: "w-9 h-9 mx-auto text-muted-foreground/50".to_string() }
                        p { class: "text-sm font-semibold text-foreground", "No passport stamps yet" }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Open any place on the Nearby tab and tap \"Check In\" to stamp your private scratch map."
                        }
                    }
                } else {
                    // Interactive scratch map of private visited locations
                    div { class: "h-72 sm:h-80 rounded-2xl overflow-hidden border border-border/80 bg-muted isolate",
                        MapCanvas {
                            handle,
                            center: passport_visits
                                .first()
                                .and_then(|v| Point::new(v.lat, v.lon))
                                .unwrap_or(Point { lat: 20.0, lon: 0.0 }),
                            zoom: 3,
                            interactive: true,
                            on_event: move |evt: MapJsEvent| {
                                if matches!(evt, MapJsEvent::Ready { .. }) {
                                    ready.set(true);
                                }
                            },
                        }
                    }

                    // Chronological Passport Stamps
                    div { class: "space-y-2.5",
                        h3 { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                            "Passport Stamps ({passport_visits.len()})"
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3",
                            for visit in passport_visits.iter() {
                                {
                                    let date_str = crate::utils::format_relative_time_or(
                                        visit.visited_at,
                                        "Recently",
                                    );
                                    let target_route = if let Some(rest) = visit.target.strip_prefix("osm:") {
                                        let mut parts = rest.splitn(2, ':');
                                        match (parts.next(), parts.next().and_then(|n| n.parse::<u64>().ok())) {
                                            (Some(kind), Some(id)) => Some(crate::route_paths::osm_place(kind, id)),
                                            _ => None,
                                        }
                                    } else if visit.target.starts_with("37515:") {
                                        nostr::nips::nip01::Coordinate::parse(&visit.target)
                                            .ok()
                                            .and_then(|c| nostr::nips::nip19::ToBech32::to_bech32(&c).ok())
                                            .map(|naddr| crate::route_paths::address(&naddr))
                                    } else {
                                        None
                                    };
                                    rsx! {
                                        div {
                                            key: "stamp-{visit.target}-{visit.visited_at}",
                                            class: "rounded-2xl border border-border/80 bg-card p-3.5 flex items-start gap-3",
                                            div { class: if visit.paid_bitcoin {
                                                "w-9 h-9 rounded-xl bg-orange-500/15 text-orange-500 flex items-center justify-center shrink-0"
                                            } else {
                                                "w-9 h-9 rounded-xl bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0"
                                            },
                                                if visit.paid_bitcoin {
                                                    BitcoinIcon { class: "w-4 h-4".to_string() }
                                                } else {
                                                    MapPinIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                            div { class: "flex-1 min-w-0 space-y-0.5",
                                                if let Some(route) = target_route {
                                                    Link {
                                                        to: route,
                                                        class: "text-sm font-semibold text-foreground hover:text-primary transition line-clamp-1 block",
                                                        "{visit.name}"
                                                    }
                                                } else {
                                                    p { class: "text-sm font-semibold text-foreground line-clamp-1",
                                                        "{visit.name}"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground",
                                                    if let Some(ref city) = visit.city {
                                                        span { "{city}" }
                                                        span { "·" }
                                                    }
                                                    span { "{date_str}" }
                                                }
                                                if visit.paid_bitcoin {
                                                    span { class: "inline-flex items-center gap-1 mt-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-orange-500/10 text-orange-600 dark:text-orange-400",
                                                        BitcoinIcon { class: "w-3 h-3".to_string() }
                                                        "Paid with Bitcoin"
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
            }
        }
    }
}

#[component]
fn CommunityRanking() -> Element {
    let top = use_resource(|| async move { directory::client()?.top_communities().await });
    rsx! {
        section { class: "max-w-3xl w-full mx-auto p-4 space-y-3 overflow-auto",
            div { class: "flex items-center gap-2",
                BitcoinIcon { class: "w-5 h-5 text-orange-500".to_string() }
                h2 { class: "font-bold text-lg text-foreground", "Top Bitcoin Communities" }
            }
            p { class: "text-sm text-muted-foreground",
                "BTCMap grades each circular-economy community by the share of merchants verified in the past year."
            }
            match &*top.read() {
                None => rsx! {
                    div { class: "space-y-2 animate-pulse",
                        for i in 0..5 {
                            div { key: "com-skel-{i}", class: "h-16 rounded-xl bg-muted/70" }
                        }
                    }
                },
                Some(Err(_)) => rsx! {
                    p { class: "text-sm text-muted-foreground", "Community rankings unavailable" }
                },
                Some(Ok(rows)) => rsx! {
                    for item in rows {
                        a {
                            class: "flex items-center gap-3 p-4 border border-border rounded-2xl bg-card hover:border-primary/40 hover:bg-accent/50 transition",
                            href: format!("https://btcmap.org/community/{}", urlencoding::encode(&item.alias)),
                            target: "_blank",
                            rel: "noopener noreferrer",
                            div { class: "grow min-w-0",
                                strong { class: "text-sm font-semibold text-foreground block truncate",
                                    "{item.name}"
                                }
                                p { class: "text-muted-foreground text-xs mt-0.5",
                                    "{item.places_verified_1y} of {item.places_total} merchants verified"
                                }
                            }
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-orange-500/10 text-orange-600 dark:text-orange-400 shrink-0",
                                "{item.grade}/5"
                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }
                },
            }
        }
    }
}
