use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::nip99_commerce::format_int_commas;
use super::FIELD;
use crate::components::icons::{
    AlertTriangleIcon, AwardIcon, BitcoinIcon, BookOpenIcon, CalendarDaysIcon, ChevronRightIcon,
    ClockIcon, CompassIcon, ExternalLinkIcon, ListIcon, LockIcon, MapPinIcon, PinIcon, PlusIcon,
    RefreshIcon, SearchIcon, ShuffleIcon, SparklesIcon, StarFilledIcon, UsersIcon, XIcon,
};
use crate::components::places::amenity_filter::AmenityFilter;
use crate::components::places::editor::PlaceEditorModal;
use crate::components::places::location_prompt::{LocationResult, PlacesLocationSearch};
use crate::components::places::place_card::PlaceCard;
use crate::components::{DomainBoardsRail, PublishQueueIndicator, ResilientImage};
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedLocation {
    lat: f64,
    lon: f64,
    display_name: String,
    city: Option<String>,
    state: Option<String>,
}

fn load_cached_location_for(pubkey: Option<&str>) -> Option<CachedLocation> {
    let key = places_store::places_location_storage_key(pubkey);
    crate::platform::storage::get(&key).ok()
}

fn save_cached_location(pubkey: Option<&str>, loc: &CachedLocation) {
    let loc_key = places_store::places_location_storage_key(pubkey);
    let city_key = places_store::places_city_storage_key(pubkey);
    let _ = crate::platform::storage::set(&loc_key, loc);
    if let Some(city) = &loc.city {
        let _ = crate::platform::storage::set(&city_key, city);
    } else {
        let _ = crate::platform::storage::delete(&city_key);
    }
    // Remove legacy unscoped keys so prior builds cannot leave leaked GPS state behind.
    let _ = crate::platform::storage::delete(places_store::LEGACY_PLACES_LOCATION_KEY);
    let _ = crate::platform::storage::delete(places_store::LEGACY_PLACES_CITY_KEY);
}

#[component]
pub fn PlacesHome() -> Element {
    let mut location = use_signal(|| {
        let active_pk = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
        load_cached_location_for(active_pk.as_deref()).or_else(|| {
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
    let mut last_scope = use_signal(|| {
        places_store::places_storage_scope_for(
            crate::stores::auth_store::AUTH_STATE.peek().pubkey.as_deref(),
        )
    });

    // Reload/reset cached location & city reactively on logout or account switch so a
    // mounted `/places` view cannot keep displaying the outgoing account's GPS area.
    use_effect(move || {
        let active_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
        let next_scope = places_store::places_storage_scope_for(active_pk.as_deref());
        if *last_scope.peek() == next_scope {
            return;
        }
        last_scope.set(next_scope);
        let next_loc = load_cached_location_for(active_pk.as_deref());
        let has_loc = next_loc.is_some();
        location.set(next_loc);
        picker.set(!has_loc);
        show_place_editor.set(false);
    });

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
        div { class: "min-h-dynamic-screen flex flex-col",
            // Unified 52px frosted sticky header + underline tab bar (§8A, §8C)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0 shrink-0",
                div { class: "max-w-6xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-8 h-8 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-blue-500",
                            MapPinIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Places"
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/75 hover:bg-accent border border-border/60 text-foreground max-w-44 sm:max-w-56 transition cursor-pointer",
                            onclick: move |_| picker.set(true),
                            title: "Change search area",
                            CompassIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                            span { class: "truncate", "{area_label}" }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
                // Major view underline tabs across all viewports (§8C, scrollbar-hide)
                nav {
                    aria_label: "Places sections",
                    class: "border-t border-border/50",
                    div { class: "max-w-6xl mx-auto px-3 sm:px-5 flex items-center gap-1 overflow-x-auto scrollbar-hide",
                        for title in ["Nearby", "Trip Boards", "Passport", "Guides", "Communities"] {
                            button {
                                key: "ptab-{title}",
                                r#type: "button",
                                class: if tab() == title {
                                    "inline-flex items-center gap-1.5 px-3 py-2.5 text-xs sm:text-sm font-semibold text-blue-600 dark:text-blue-400 border-b-2 border-blue-500 whitespace-nowrap transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap transition cursor-pointer"
                                },
                                aria_current: if tab() == title { "page" } else { "false" },
                                onclick: move |_| tab.set(title),
                                match title {
                                    "Nearby" => rsx! { MapPinIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    "Trip Boards" => rsx! { PinIcon { class: "w-3.5 h-3.5 shrink-0".to_string(), filled: tab() == title } },
                                    "Passport" => rsx! { AwardIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    "Guides" => rsx! { BookOpenIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    _ => rsx! { BitcoinIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                }
                                "{title}"
                            }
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
                {
                    let dir_scope = last_scope.read().clone();
                    rsx! {
                        for _ in std::iter::once(()) {
                            Directory {
                                key: "{dir_scope}/{loc.lat}/{loc.lon}",
                                start: point,
                                city_hint: loc.city.clone(),
                            }
                        }
                    }
                }
            } else {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center max-w-md space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                            MapPinIcon { class: "w-7 h-7".to_string() }
                        }
                        h2 { class: "font-bold text-xl tracking-tight text-foreground",
                            "Explore local places & plan trips"
                        }
                        p { class: "text-sm text-muted-foreground",
                            "Discover open cafes, Bitcoin-friendly merchants, community reviews, and collaborative Trip Boards anywhere."
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm shadow-blue-500/30 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                            onclick: move |_| picker.set(true),
                            CompassIcon { class: "w-4 h-4".to_string() }
                            "Choose an area"
                        }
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
                        let active_pk = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
                        save_cached_location(active_pk.as_deref(), &loc);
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

    let has_active_filters =
        !filters.read().is_empty() || category().is_some() || !keyword().is_empty();

    rsx! {
        div { class: "flex flex-col grow",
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
                                class: "{FIELD} w-full pl-9 focus:outline-none focus:ring-2 focus:ring-blue-500/35 focus:border-blue-500/50 transition",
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
                        button {
                            class: "px-4 py-2 rounded-xl text-xs sm:text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer shrink-0",
                            r#type: "submit",
                            "Search"
                        }
                        // Full-width List | Map segmented switcher (§8C)
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 shrink-0",
                            button {
                                r#type: "button",
                                class: if !show_map() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| show_map.set(false),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                                "List"
                            }
                            button {
                                r#type: "button",
                                class: if show_map() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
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

                    // Open At… future hours offset + quick filters (scrollbar-hide)
                    div { class: "flex items-center gap-1.5 overflow-x-auto pb-0.5 scrollbar-hide",
                        div { class: "inline-flex items-center gap-0.5 p-0.5 rounded-full bg-muted/70 border border-border/60 shrink-0",
                            ClockIcon { class: "w-3.5 h-3.5 text-muted-foreground ml-1.5 mr-0.5".to_string() }
                            for (label, secs) in OPEN_OFFSET_PRESETS {
                                button {
                                    key: "open-at-{label}",
                                    r#type: "button",
                                    class: if cur_offset == *secs {
                                        "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer whitespace-nowrap"
                                    } else {
                                        "px-2 py-0.5 rounded-full text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer whitespace-nowrap"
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
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/35 whitespace-nowrap transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-card hover:bg-accent text-muted-foreground hover:text-foreground border border-border/70 whitespace-nowrap transition cursor-pointer"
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

                    // Results summary + Spin Nearby roulette + Clear + Sort
                    div { class: "flex gap-2 items-center text-xs flex-wrap",
                        span { class: "text-muted-foreground font-medium tabular-nums",
                            "{results_snapshot.len()} places · within {radius_km():.0} km"
                        }
                        if !results_snapshot.is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 font-semibold transition cursor-pointer",
                                title: "Pick a random matching place nearby",
                                onclick: handle_spin_nearby,
                                ShuffleIcon { class: "w-3.5 h-3.5".to_string() }
                                "Spin Nearby"
                            }
                        }
                        if has_active_filters {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/80 hover:bg-accent text-muted-foreground hover:text-foreground font-medium transition cursor-pointer",
                                onclick: move |_| {
                                    filters.write().clear();
                                    category.set(None);
                                    input.set(String::new());
                                    keyword.set(String::new());
                                    open_offset_secs.set(0);
                                },
                                XIcon { class: "w-3 h-3".to_string() }
                                "Clear filters"
                            }
                        }
                        if let Some(ref slug) = city_topic_slug {
                            Link {
                                to: crate::route_paths::topic_feed(slug),
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border/70 hover:bg-accent text-muted-foreground hover:text-foreground font-medium transition",
                                title: "Neighborhood discussion board",
                                SparklesIcon { class: "w-3 h-3 text-blue-500".to_string() }
                                "#{slug}"
                            }
                        }
                        select {
                            aria_label: "Sort places",
                            class: "rounded-full bg-card border border-border/70 px-3 py-1 text-xs text-foreground ml-auto cursor-pointer focus:outline-none focus:ring-2 focus:ring-blue-500/35",
                            onchange: move |e| sort.set(e.value()),
                            for s in ["Nearest", "Top rated", "Most reviewed", "WoT best"] {
                                option { value: s, "{s}" }
                            }
                        }
                    }
                }
            }

            if show_map() {
                // Dedicated full-width interactive map view (viewport-sized, zero double scrollbars)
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
                // Full-width natural document-scrolling directory view
                div { class: "max-w-6xl w-full mx-auto px-3 sm:px-5 py-4 space-y-5",
                    // Spin Nearby roulette spotlight
                    if let Some(ref pick) = *spun_place.read() {
                        div { class: "rounded-2xl border border-blue-500/35 bg-blue-500/8 p-4 space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "inline-flex items-center gap-1.5 text-xs font-bold uppercase tracking-wide text-blue-600 dark:text-blue-400",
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
                                        class: "px-3 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent cursor-pointer",
                                        onclick: handle_spin_nearby,
                                        "Again"
                                    }
                                    Link {
                                        to: super::place_route(pick),
                                        class: "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white hover:from-blue-600 hover:to-blue-700 transition",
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
                                    class: "inline-flex items-center gap-0.5 text-xs font-semibold text-blue-600 dark:text-blue-400 hover:underline",
                                    "All Events"
                                    ChevronRightIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3",
                                // BTCMap API events
                                for (ev, dist_km) in btc_events_list.iter().take(6) {
                                    div {
                                        key: "btc-ev-{ev.id}",
                                        class: "rounded-2xl border border-orange-500/25 bg-orange-500/5 p-3.5 flex flex-col justify-between gap-2 shadow-2xs",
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
                                                    class: "inline-flex items-center gap-1 font-semibold text-blue-600 dark:text-blue-400 hover:underline",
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
                                                    class: "inline-flex items-center gap-0.5 font-medium text-muted-foreground hover:text-foreground hover:underline",
                                                    "Venue"
                                                    ChevronRightIcon { class: "w-3 h-3".to_string() }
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
                                                class: "rounded-2xl border border-border/60 bg-card shadow-xs hover:border-blue-500/40 p-3.5 flex flex-col justify-between gap-2 transition",
                                                div { class: "space-y-1",
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 w-fit",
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
                                    class: "h-28 rounded-2xl border border-border/60 bg-card p-3.5 flex gap-3.5",
                                    div { class: "w-20 h-20 rounded-xl bg-muted shrink-0" }
                                    div { class: "flex-1 space-y-2 py-1",
                                        div { class: "h-4 w-2/3 bg-muted rounded" }
                                        div { class: "h-3 w-1/3 bg-muted rounded" }
                                        div { class: "h-3 w-1/2 bg-muted rounded" }
                                    }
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
                        div { class: "py-12 px-6 text-center text-muted-foreground space-y-3 border border-dashed border-border/80 rounded-2xl bg-card/40",
                            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                MapPinIcon { class: "w-6 h-6".to_string() }
                            }
                            p { class: "text-sm font-semibold text-foreground",
                                "No places match within {radius_km():.0} km."
                            }
                            p { class: "text-xs max-w-md mx-auto",
                                "Try clearing filters, expanding your search area in Map view, or choosing a nearby city."
                            }
                            if has_active_filters {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                                    onclick: move |_| {
                                        filters.write().clear();
                                        category.set(None);
                                        input.set(String::new());
                                        keyword.set(String::new());
                                        open_offset_secs.set(0);
                                    },
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Clear filters"
                                }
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
        div { class: "relative w-full h-[calc(100dvh-16rem)] sm:h-[calc(100dvh-14.5rem)] min-h-[26rem] isolate overflow-hidden",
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
                    class: "pointer-events-auto px-3.5 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-md shadow-blue-500/30 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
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
                                        class: "inline-flex items-center gap-1 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white hover:from-blue-600 hover:to-blue-700 transition",
                                        "View Place"
                                        ChevronRightIcon { class: "w-3.5 h-3.5".to_string() }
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

fn trip_board_cover_url(image: Option<&str>, full_proxy_active: bool) -> Option<&str> {
    if full_proxy_active {
        return None;
    }
    image
        .map(str::trim)
        .filter(|s| crate::utils::validation::is_public_media_url(s))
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
    let full_proxy_active = crate::platform::http::is_full_proxy_active();

    rsx! {
        section { class: "max-w-6xl w-full mx-auto px-3 sm:px-5 py-5 space-y-5",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-blue-500",
                        PinIcon { class: "w-5 h-5".to_string(), filled: false }
                    }
                    div { class: "min-w-0",
                        h2 { class: "text-lg font-bold tracking-tight text-foreground",
                            "Trip Planning Boards"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Collaborative itineraries powered by NBIP-01 Pinboards — map routes, day sections, private packing lists, and GPX exports."
                        }
                    }
                }
                Link {
                    to: crate::route_paths::pinboard_new(),
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition self-start sm:self-auto shrink-0",
                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "New Trip Board"
                }
            }

            if *loading.read() {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 animate-pulse",
                    for i in 0..6 {
                        div {
                            key: "tb-skel-{i}",
                            class: "rounded-2xl border border-border/60 bg-card overflow-hidden",
                            div { class: "h-36 bg-muted" }
                            div { class: "p-3.5 space-y-2",
                                div { class: "h-4 w-2/3 bg-muted rounded" }
                                div { class: "h-3 w-full bg-muted rounded" }
                            }
                        }
                    }
                }
            } else if items.is_empty() {
                div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                        CompassIcon { class: "w-6 h-6".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground",
                        "No Trip Boards published on your relays yet"
                    }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                        "Start a Trip Board to pin cafes, stays, sights, and events with Day 1 / Day 2 sections, an interactive route map, and GPX export."
                    }
                    Link {
                        to: crate::route_paths::pinboard_new(),
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition",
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
                            class: "group rounded-2xl border border-border/60 bg-card shadow-xs overflow-hidden hover:border-blue-500/40 hover:shadow-md transition flex flex-col",
                            div { class: "relative h-36 bg-muted overflow-hidden",
                                if let Some(img) = trip_board_cover_url(board.image.as_deref(), full_proxy_active) {
                                    ResilientImage {
                                        url: img.to_string(),
                                        alt: board.title.clone(),
                                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300".to_string(),
                                        container_class: "w-full h-full".to_string(),
                                        reserve_aspect: false,
                                        loading: "lazy".to_string(),
                                    }
                                } else {
                                    div { class: "w-full h-full bg-gradient-to-br from-blue-500/15 via-muted to-emerald-500/15 flex items-center justify-center",
                                        CompassIcon { class: "w-8 h-8 text-blue-500/60".to_string() }
                                    }
                                }
                                if board.collaborative {
                                    span { class: "absolute top-2.5 right-2.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background/85 backdrop-blur-sm text-foreground",
                                        UsersIcon { class: "w-3 h-3 text-blue-500".to_string() }
                                        "Collaborative"
                                    }
                                }
                            }
                            div { class: "p-3.5 space-y-1.5 flex-1 flex flex-col",
                                h3 { class: "font-semibold text-sm text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition-colors line-clamp-1",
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
        section { class: "max-w-6xl w-full mx-auto px-3 sm:px-5 py-5 space-y-5",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-blue-500",
                        AwardIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        h2 { class: "text-lg font-bold tracking-tight text-foreground",
                            "Travel Scratch Map Passport"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Your private NIP-44 encrypted travel log — populated automatically whenever you Check In at a place."
                        }
                    }
                }
                span { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-[11px] font-semibold bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 self-start sm:self-auto shrink-0",
                    LockIcon { class: "w-3 h-3".to_string() }
                    "Encrypted & Private"
                }
            }

            if !has_signer {
                div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                        LockIcon { class: "w-6 h-6".to_string() }
                    }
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
                    div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-4 text-center",
                        p { class: "text-2xl font-bold text-foreground tabular-nums", "{passport_visits.len()}" }
                        p { class: "text-[11px] text-muted-foreground mt-0.5", "Places Visited" }
                    }
                    div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-4 text-center",
                        p { class: "text-2xl font-bold text-foreground tabular-nums", "{unique_cities.len()}" }
                        p { class: "text-[11px] text-muted-foreground mt-0.5", "Cities Explored" }
                    }
                    div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-4 text-center",
                        p { class: "text-2xl font-bold text-orange-500 tabular-nums", "{btc_checkins}" }
                        p { class: "text-[11px] text-muted-foreground mt-0.5", "Bitcoin Check-Ins" }
                    }
                }

                if passport_visits.is_empty() {
                    div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            CompassIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground", "No passport stamps yet" }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Open any place on the Nearby tab and tap \"Check In\" to stamp your private scratch map."
                        }
                    }
                } else {
                    // Interactive scratch map of private visited locations
                    div { class: "h-72 sm:h-80 rounded-2xl overflow-hidden border border-border/60 bg-muted shadow-xs isolate",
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
                        h3 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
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
                                            class: "rounded-2xl border border-border/60 bg-card shadow-xs hover:border-blue-500/40 p-3.5 flex items-start gap-3 transition",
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
                                                        class: "text-sm font-semibold text-foreground hover:text-blue-600 dark:hover:text-blue-400 transition line-clamp-1 block",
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommunityFilter {
    All,
    Grade5,
    Grade4Plus,
    Large50Plus,
}

impl CommunityFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Grade5 => "5/5 Grade",
            Self::Grade4Plus => "4+ Grade",
            Self::Large50Plus => "50+ Merchants",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommunitySort {
    Ranked,
    Merchants,
    VerifiedPct,
}

impl CommunitySort {
    fn label(self) -> &'static str {
        match self {
            Self::Ranked => "Top Ranked",
            Self::Merchants => "Most Merchants",
            Self::VerifiedPct => "Verified %",
        }
    }
}

fn verified_pct(verified: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    ((verified.min(total) * 100) + (total / 2)) / total
}

#[component]
fn CommunityRanking() -> Element {
    let mut top = use_resource(|| async move { directory::client()?.top_communities().await });
    let mut query = use_signal(String::new);
    let mut filter = use_signal(|| CommunityFilter::All);
    let mut sort = use_signal(|| CommunitySort::Ranked);

    let active_filter = *filter.read();
    let active_sort = *sort.read();
    let search_term = query.read().trim().to_ascii_lowercase();
    let has_filters = !search_term.is_empty() || active_filter != CommunityFilter::All;

    rsx! {
        section { class: "max-w-6xl w-full mx-auto px-3 sm:px-5 py-5 space-y-5",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-orange-500",
                        BitcoinIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        h2 { class: "text-lg font-bold tracking-tight text-foreground",
                            "Top Bitcoin Communities"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "BTCMap grades each circular-economy community by the share of local merchants verified in the past year."
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-card hover:bg-accent border border-border/70 text-muted-foreground hover:text-foreground transition self-start sm:self-auto shrink-0 cursor-pointer",
                    onclick: move |_| top.restart(),
                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                    "Refresh"
                }
            }

            match &*top.read() {
                None => rsx! {
                    div { class: "space-y-4 animate-pulse",
                        div { class: "grid grid-cols-3 gap-3",
                            for i in 0..3 {
                                div {
                                    key: "com-stat-skel-{i}",
                                    class: "h-20 rounded-2xl border border-border/60 bg-card",
                                }
                            }
                        }
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3.5",
                            for i in 0..8 {
                                div {
                                    key: "com-skel-{i}",
                                    class: "h-28 rounded-2xl border border-border/60 bg-card p-4 space-y-3",
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "h-4 w-1/2 bg-muted rounded" }
                                        div { class: "h-6 w-16 bg-muted rounded-full" }
                                    }
                                    div { class: "h-2 w-full bg-muted rounded-full" }
                                    div { class: "h-3 w-1/3 bg-muted rounded" }
                                }
                            }
                        }
                    }
                },
                Some(Err(err)) => rsx! {
                    div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground",
                            "Community rankings unavailable"
                        }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "{err}"
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                            onclick: move |_| top.restart(),
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            "Retry"
                        }
                    }
                },
                Some(Ok(rows)) => {
                    let total_communities = rows.len() as u64;
                    let total_merchants: u64 = rows.iter().map(|c| c.places_total).sum();
                    let total_verified: u64 = rows.iter().map(|c| c.places_verified_1y).sum();
                    let overall_pct = verified_pct(total_verified, total_merchants);

                    let mut filtered: Vec<(usize, &nostrblue_services_api::btcmap::RankedCommunity)> =
                        rows.iter()
                            .enumerate()
                            .filter(|(_, item)| {
                                let matches_search = search_term.is_empty()
                                    || item.name.to_ascii_lowercase().contains(&search_term)
                                    || item.alias.to_ascii_lowercase().contains(&search_term);
                                let matches_grade = match active_filter {
                                    CommunityFilter::All => true,
                                    CommunityFilter::Grade5 => item.grade >= 5,
                                    CommunityFilter::Grade4Plus => item.grade >= 4,
                                    CommunityFilter::Large50Plus => item.places_total >= 50,
                                };
                                matches_search && matches_grade
                            })
                            .collect();

                    match active_sort {
                        CommunitySort::Ranked => {}
                        CommunitySort::Merchants => {
                            filtered.sort_compact_by_key(|(_, item)| {
                                (
                                    std::cmp::Reverse(item.places_total),
                                    std::cmp::Reverse(item.places_verified_1y),
                                )
                            });
                        }
                        CommunitySort::VerifiedPct => {
                            filtered.sort_compact_by_key(|(_, item)| {
                                (
                                    std::cmp::Reverse(verified_pct(
                                        item.places_verified_1y,
                                        item.places_total,
                                    )),
                                    std::cmp::Reverse(item.places_verified_1y),
                                )
                            });
                        }
                    }

                    rsx! {
                        // Summary metric tiles matching Travel Passport
                        div { class: "grid grid-cols-3 gap-3",
                            div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-3.5 sm:p-4 text-center",
                                p { class: "text-xl sm:text-2xl font-bold text-foreground tabular-nums",
                                    "{format_int_commas(total_communities)}"
                                }
                                p { class: "text-[11px] text-muted-foreground mt-0.5", "Ranked Communities" }
                            }
                            div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-3.5 sm:p-4 text-center",
                                p { class: "text-xl sm:text-2xl font-bold text-orange-500 tabular-nums",
                                    "{format_int_commas(total_merchants)}"
                                }
                                p { class: "text-[11px] text-muted-foreground mt-0.5", "Total Merchants" }
                            }
                            div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-3.5 sm:p-4 text-center",
                                p { class: "text-xl sm:text-2xl font-bold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                    "{overall_pct}%"
                                }
                                p { class: "text-[11px] text-muted-foreground mt-0.5 tabular-nums",
                                    "{format_int_commas(total_verified)} Verified (1y)"
                                }
                            }
                        }

                        // Search, filter pills & segmented sort toolbar (§8C)
                        div { class: "space-y-2.5",
                            div { class: "flex flex-col sm:flex-row sm:items-center gap-2.5",
                                div { class: "relative flex-1 min-w-0",
                                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                    input {
                                        class: "{FIELD} w-full pl-9 pr-8 focus:outline-none focus:ring-2 focus:ring-blue-500/35 focus:border-blue-500/50 transition",
                                        r#type: "search",
                                        aria_label: "Filter communities",
                                        placeholder: "Filter communities by name or alias…",
                                        value: "{query}",
                                        oninput: move |e| query.set(e.value()),
                                    }
                                    if !query.read().is_empty() {
                                        button {
                                            r#type: "button",
                                            class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                            title: "Clear search",
                                            onclick: move |_| query.set(String::new()),
                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                                // Segmented sort track (§8C)
                                div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 overflow-x-auto scrollbar-hide self-start sm:self-auto shrink-0",
                                    for option in [
                                        CommunitySort::Ranked,
                                        CommunitySort::Merchants,
                                        CommunitySort::VerifiedPct,
                                    ] {
                                        button {
                                            key: "csort-{option.label()}",
                                            r#type: "button",
                                            class: if active_sort == option {
                                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs whitespace-nowrap transition cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                                            },
                                            onclick: move |_| sort.set(option),
                                            "{option.label()}"
                                        }
                                    }
                                }
                            }

                            // Horizontal filter pills (scrollbar-hide)
                            div { class: "flex items-center gap-1.5 overflow-x-auto pb-0.5 scrollbar-hide",
                                for preset in [
                                    CommunityFilter::All,
                                    CommunityFilter::Grade5,
                                    CommunityFilter::Grade4Plus,
                                    CommunityFilter::Large50Plus,
                                ] {
                                    button {
                                        key: "cflt-{preset.label()}",
                                        r#type: "button",
                                        class: if active_filter == preset {
                                            "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500 text-white border border-blue-500 shadow-2xs whitespace-nowrap transition cursor-pointer"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-card hover:bg-accent text-muted-foreground hover:text-foreground border border-border/70 whitespace-nowrap transition cursor-pointer"
                                        },
                                        aria_pressed: active_filter == preset,
                                        onclick: move |_| filter.set(preset),
                                        "{preset.label()}"
                                    }
                                }
                                if has_filters {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/80 hover:bg-accent text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer",
                                        onclick: move |_| {
                                            query.set(String::new());
                                            filter.set(CommunityFilter::All);
                                        },
                                        XIcon { class: "w-3 h-3".to_string() }
                                        "Clear"
                                    }
                                }
                                span { class: "ml-auto text-xs text-muted-foreground tabular-nums whitespace-nowrap pl-2",
                                    "{filtered.len()} shown"
                                }
                            }
                        }

                        if filtered.is_empty() {
                            div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                                div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                    SearchIcon { class: "w-6 h-6".to_string() }
                                }
                                p { class: "text-sm font-semibold text-foreground",
                                    "No communities match your filters"
                                }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Try a broader search term or reset the grade filter."
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                                    onclick: move |_| {
                                        query.set(String::new());
                                        filter.set(CommunityFilter::All);
                                    },
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Clear filters"
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-3.5",
                                for (orig_idx, item) in filtered {
                                    {
                                        let rank = orig_idx + 1;
                                        let pct = verified_pct(
                                            item.places_verified_1y,
                                            item.places_total,
                                        );
                                        let rank_cls = match rank {
                                            1 => "bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30",
                                            2 => "bg-slate-400/15 text-slate-600 dark:text-slate-300 border border-slate-400/30",
                                            3 => "bg-orange-500/15 text-orange-600 dark:text-orange-400 border border-orange-500/30",
                                            _ => "bg-muted text-muted-foreground border border-border/50",
                                        };
                                        let grade_cls = if item.grade >= 5 {
                                            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25"
                                        } else if item.grade >= 4 {
                                            "bg-orange-500/12 text-orange-600 dark:text-orange-400 border border-orange-500/25"
                                        } else {
                                            "bg-muted text-muted-foreground border border-border/60"
                                        };
                                        let bar_cls = if pct >= 80 {
                                            "bg-emerald-500"
                                        } else if pct >= 50 {
                                            "bg-orange-500"
                                        } else {
                                            "bg-blue-500"
                                        };
                                        rsx! {
                                            a {
                                                key: "comm-{item.alias}",
                                                class: "group flex flex-col gap-3 p-4 rounded-2xl border border-border/60 bg-card shadow-xs hover:border-blue-500/40 hover:shadow-md transition",
                                                href: format!("https://btcmap.org/community/{}", urlencoding::encode(&item.alias)),
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                div { class: "flex items-start justify-between gap-3",
                                                    div { class: "flex items-center gap-3 min-w-0",
                                                        span { class: "w-9 h-9 rounded-xl text-xs font-bold tabular-nums flex items-center justify-center shrink-0 {rank_cls}",
                                                            "#{rank}"
                                                        }
                                                        div { class: "min-w-0",
                                                            strong { class: "text-sm sm:text-base font-semibold text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition-colors block truncate",
                                                                "{item.name}"
                                                            }
                                                            span { class: "text-[11px] text-muted-foreground font-mono block truncate",
                                                                "@{item.alias}"
                                                            }
                                                        }
                                                    }
                                                    span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold tabular-nums shrink-0 {grade_cls}",
                                                        StarFilledIcon { class: "w-3 h-3".to_string() }
                                                        "{item.grade}/5"
                                                        ExternalLinkIcon { class: "w-3 h-3 opacity-75".to_string() }
                                                    }
                                                }
                                                div { class: "space-y-1.5",
                                                    div { class: "h-1.5 w-full rounded-full bg-muted overflow-hidden",
                                                        div {
                                                            class: "h-full rounded-full transition-all duration-300 {bar_cls}",
                                                            style: "width: {pct}%",
                                                        }
                                                    }
                                                    div { class: "flex items-center justify-between gap-2 text-xs",
                                                        span { class: "text-muted-foreground tabular-nums",
                                                            "{format_int_commas(item.places_verified_1y)} of {format_int_commas(item.places_total)} merchants verified"
                                                        }
                                                        span { class: "font-semibold text-foreground tabular-nums",
                                                            "{pct}%"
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
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::trip_board_cover_url;

    #[test]
    fn trip_board_cover_url_blocks_full_proxy_and_unsafe_urls() {
        assert_eq!(
            trip_board_cover_url(Some("https://cdn.example.com/trip.jpg"), false),
            Some("https://cdn.example.com/trip.jpg")
        );
        assert_eq!(
            trip_board_cover_url(Some("  https://cdn.example.com/trip.jpg  "), false),
            Some("https://cdn.example.com/trip.jpg")
        );
        assert_eq!(
            trip_board_cover_url(Some("https://cdn.example.com/trip.jpg"), true),
            None
        );
        assert_eq!(trip_board_cover_url(None, false), None);

        for rejected in [
            "http://cdn.example.com/trip.jpg",
            "file:///etc/passwd",
            "data:image/svg+xml,<svg/>",
            "javascript:alert(1)",
            "blob:https://cdn.example.com/uuid",
            "https://localhost/trip.jpg",
            "https://127.0.0.1/trip.jpg",
            "https://[::1]/trip.jpg",
            "https://192.168.1.5/trip.jpg",
            "https://user:pass@cdn.example.com/trip.jpg",
            "",
        ] {
            assert_eq!(
                trip_board_cover_url(Some(rejected), false),
                None,
                "{rejected} must be rejected"
            );
        }
    }
}
