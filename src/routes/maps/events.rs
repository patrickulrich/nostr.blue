use super::*;
use crate::stores::calendar_store::{self, UnifiedEvent};
use crate::utils::calendar_time;

#[component]
pub(super) fn EventsLayer(
    handle: MapHandle,
    personal: bool,
    viewport: Signal<Option<MapViewport>>,
) -> Element {
    let mut mine = use_signal(|| personal);
    let mut period = use_signal(|| "upcoming".to_string());
    let mut meetups = use_signal(|| false);
    let mut area_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut fetched_cells = use_signal(std::collections::HashSet::<String>::new);
    let guard = use_stale_guard();

    let data = use_resource(move || async move {
        if mine() {
            calendar_store::fetch_personal_calendar_events().await
        } else {
            calendar_store::fetch_all_events_paginated(200, None)
                .await
                .map(|(events, _)| events)
        }
    });

    // Fetch additional geohash-tagged events in the visible map viewport on pan/zoom.
    use_effect(move || {
        if mine() {
            return;
        }
        let Some(view) = viewport() else {
            return;
        };
        let stamp = guard.bump();
        spawn(async move {
            crate::platform::timer::sleep_ms(350).await;
            if guard.is_stale(stamp) {
                return;
            }
            let Some(coverage) =
                nostrblue_protocol::places::visible_geohash_cells(view.bounds, view.zoom as u8)
            else {
                return;
            };
            let missing: Vec<String> = {
                let seen = fetched_cells.peek();
                coverage
                    .cells
                    .into_iter()
                    .filter(|c| !seen.contains(c))
                    .collect()
            };
            if missing.is_empty() {
                return;
            }
            if let Ok(found) = calendar_store::fetch_events_by_geohash_cells(
                &missing,
                100,
                &calendar_store::EventRelaySource::AutoWithCommunity,
            )
            .await
            {
                if guard.is_stale(stamp) {
                    return;
                }
                {
                    let mut seen = fetched_cells.write();
                    for c in missing {
                        seen.insert(c);
                    }
                }
                if !found.is_empty() {
                    let mut cur = area_events.write();
                    for ev in found {
                        if !cur.iter().any(|e| e.coordinate() == ev.coordinate()) {
                            cur.push(ev);
                        }
                    }
                }
            }
        });
    });

    let now = crate::platform::timestamp::now_secs();
    let (window_start, until) = match period().as_str() {
        "today" => {
            let (s, e) = calendar_time::local_day_bounds(now);
            (s, e)
        }
        "weekend" => calendar_time::this_weekend_bounds(now),
        "week" => (now, now.saturating_add(7 * 86400)),
        _ => (now, u64::MAX),
    };

    rsx! {
        div { class: "flex flex-col gap-2 pl-3",
            label {
                input {
                    r#type: "checkbox",
                    checked: mine,
                    onchange: move |e| mine.set(e.checked()),
                }
                " My calendar"
            }
            select {
                class: BUTTON,
                aria_label: "Event dates",
                value: period,
                onchange: move |e| period.set(e.value()),
                option { value: "upcoming", "Upcoming" }
                option { value: "today", "Today" }
                option { value: "weekend", "This weekend" }
                option { value: "week", "Next 7 days" }
            }
            match &*data.read() {
                Some(Ok(events)) => {
                    let mut merged: Vec<UnifiedEvent> = events.clone();
                    if !mine() {
                        for ev in area_events.read().iter() {
                            if !merged.iter().any(|e| e.coordinate() == ev.coordinate()) {
                                merged.push(ev.clone());
                            }
                        }
                    }
                    let filtered: Vec<UnifiedEvent> = merged
                        .into_iter()
                        .filter(|e| {
                            !e.is_cancelled()
                                && e.effective_end_timestamp() >= window_start
                                && e.start_timestamp() < until
                        })
                        .collect();
                    rsx! {
                        crate::components::calendar::event_map::EventMarkers {
                            handle,
                            fit: false,
                            events: filtered,
                        }
                    }
                }
                Some(Err(e)) => rsx! {
                    p { "{e}" }
                },
                None => rsx! {
                    p { "Loading events…" }
                },
            }
            if cfg!(feature = "places") {
                label {
                    input {
                        r#type: "checkbox",
                        checked: meetups,
                        onchange: move |e| meetups.set(e.checked()),
                    }
                    " Bitcoin meetups"
                }
            }
            {
                #[cfg(feature = "places")]
                rsx! {
                    if meetups() {
                        Meetups { handle, until }
                    }
                }
                #[cfg(not(feature = "places"))]
                {
                    rsx! {}
                }
            }
            div { class: "flex flex-wrap gap-2 text-primary",
                Link { to: Route::Events {}, "Events" }
                Link { to: Route::Calendar {}, "Calendar" }
                Link {
                    to: Route::CalendarEventNew {
                        edit_naddr: None,
                        g: None,
                        date: None,
                        time: None,
                        duplicate: None,
                    },
                    "Create event"
                }
            }
        }
    }
}

#[cfg(feature = "places")]
#[component]
fn Meetups(handle: MapHandle, until: u64) -> Element {
    use nostrblue_services_api::btcmap::{Calendar, Client};
    use std::sync::Arc;
    let mut data = use_signal(|| Arc::new(Calendar::default()));
    let mut error = use_signal(String::new);
    use_future(move || async move {
        let Ok(client) = Client::new(&settings_store::SETTINGS.peek().maps.btcmap_url) else {
            error.set("Invalid BTCMap URL".into());
            return;
        };
        let key = format!("{}/events", client.base());
        let mut db = cache::read::<Calendar>(key.clone())
            .await
            .unwrap_or_default();
        data.set(Arc::new(db.clone()));
        if let Err(e) = client
            .meetups(&mut db, crate::platform::timestamp::now_secs() as i64)
            .await
        {
            error.set(e);
            return;
        }
        let updated = Arc::new(db);
        data.set(updated.clone());
        let _ = cache::write(key, updated).await;
    });
    use_effect(use_reactive((&until,), move |(until,)| {
        let now = crate::platform::timestamp::now_secs() as i64;
        let features = data
            .read()
            .events
            .values()
            .filter(|e| {
                e.ends_at.unwrap_or(e.starts_at).timestamp() >= now
                    && e.starts_at.timestamp() < until.min(i64::MAX as u64) as i64
            })
            .filter_map(|e| {
                let p = Point::new(e.lat, e.lon)?;
                Some(serde_json::json!({
                    "type": "Feature",
                    "geometry": { "type": "Point", "coordinates": [p.lon, p.lat] },
                    "properties": {
                        "id": e.id.to_string(),
                        "name": format!("{} · {}", e.name, e.starts_at.date_naive()),
                        "lat": p.lat,
                        "lon": p.lon,
                        "website": e.website,
                        "place_osm_id": e.place_osm_id,
                    }
                }))
            })
            .collect::<Vec<_>>();
        handle.upsert_geojson_layer(
            "meetups",
            &serde_json::json!({"type": "FeatureCollection", "features": features}),
            &GeoJsonLayerSpec {
                color: "#ea580c".into(),
                radius: 8,
                cluster_radius: Some(42),
                direction_property: None,
            },
        );
    }));
    use_drop(move || handle.remove_layer("meetups"));
    rsx! {
        if !error().is_empty() {
            p { "{error}" }
        }
    }
}
