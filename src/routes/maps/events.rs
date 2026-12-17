use super::*;
use crate::stores::calendar_store;
#[component]
pub(super) fn EventsLayer(handle: MapHandle, personal: bool) -> Element {
    let mut mine = use_signal(|| personal);
    let mut period = use_signal(|| "upcoming".to_string());
    let mut meetups = use_signal(|| false);
    let data = use_resource(move || async move {
        if mine() {
            calendar_store::fetch_personal_calendar_events().await
        } else {
            calendar_store::fetch_all_events_paginated(200, None)
                .await
                .map(|(events, _)| events)
        }
    });
    let now = crate::platform::timestamp::now_secs();
    let until = match period().as_str() {
        "today" => now - now % 86400 + 86400,
        "week" => now + 7 * 86400,
        _ => u64::MAX,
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
                option { value: "today", "Today (UTC)" }
                option { value: "week", "Next 7 days" }
            }
            match &*data.read() {
                Some(Ok(events)) => rsx! {
                    crate::components::calendar::event_map::EventMarkers {
                        handle,
                        fit: false,
                        events: events
                            .iter()
                            .filter(|e| e.effective_end_timestamp() >= now && e.start_timestamp() < until)
                            .cloned()
                            .collect::<Vec<_>>(),
                    }
                },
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
        let pins = data
            .read()
            .events
            .values()
            .filter(|e| {
                e.ends_at.unwrap_or(e.starts_at).timestamp() >= now
                    && e.starts_at.timestamp() < until.min(i64::MAX as u64) as i64
            })
            .filter_map(|e| {
                Some(MapPoint {
                    id: e.website.clone(),
                    name: format!("{} · {}", e.name, e.starts_at.date_naive()),
                    point: Point::new(e.lat, e.lon)?,
                    highlight: false,
                })
            })
            .collect::<Vec<_>>();
        handle.set_points("meetups", &pins, "#ea580c")
    }));
    use_drop(move || handle.remove_layer("meetups"));
    rsx! {
        if !error().is_empty() {
            p { "{error}" }
        }
    }
}
