use crate::{
    components::{
        MediaUploader, Modal,
        map::MapCanvas,
        modal::{DialogTitle, ModalSize},
    },
    platform::map::{MapHandle, MapJsEvent},
    services::{
        geocoding,
        places::{self, Place},
        places_directory,
    },
    stores::{
        places_store,
        publish_queue::{self, types::QueueEventType},
    },
};
use dioxus::prelude::*;
use nostrblue_protocol::places::{OsmId, PlaceRecord, Point};

fn record(p: &Place, point: Point) -> PlaceRecord {
    let a = p.address.clone().unwrap_or_default();
    let fields = [
        ("alt", &p.description),
        ("amenity", &p.amenity),
        ("phone", &p.phone),
        ("website", &p.website),
        ("opening_hours", &p.opening_hours),
        ("timezone", &p.timezone),
        ("logo_url", &p.logo_url),
        ("addr:street", &a.street),
        ("addr:city", &a.city),
        ("addr:state", &a.state),
        ("addr:postcode", &a.postcode),
        ("addr:country", &a.country),
        ("wheelchair", &p.wheelchair),
        ("cuisine", &p.cuisine),
        ("lud16", &p.lud16),
    ]
    .into_iter()
    .filter_map(|(k, v)| Some((k.into(), v.clone()?)))
    .collect();
    PlaceRecord {
        identifier: if p.pubkey.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            p.d_tag.clone()
        },
        name: p.name.clone(),
        point,
        osm: p.osm(),
        photos: p.photos.clone(),
        fields,
    }
}

#[component]
pub fn PlaceEditorModal(
    lat: f64,
    lng: f64,
    #[props(default)] initial: Option<Place>,
    on_close: EventHandler,
    on_created: EventHandler<Place>,
) -> Element {
    let open = use_signal(|| true);
    let can_submit = initial
        .as_ref()
        .is_none_or(|p| p.pubkey.is_empty() && p.btcmap_match.is_none());
    let mut submit_to_btcmap = use_signal(|| false);
    let connected = use_signal(|| crate::services::btcmap_account::account().is_ok());
    let mut published = use_signal(|| None::<Place>);
    let editing = initial.as_ref().is_some_and(|p| !p.pubkey.is_empty());
    let mut draft = use_signal(|| record(&initial.unwrap_or_default(), Point { lat, lon: lng }));
    let mut osm = use_signal(|| {
        draft
            .peek()
            .osm
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    });
    let mut busy = use_signal(|| false);
    let mut error = use_signal(String::new);
    let handle = use_hook(MapHandle::default);
    let p = draft.read().point;
    let submit = move |_| {
        let mut data = draft();
        data.name = data.name.trim().to_string();
        if busy() || data.name.is_empty() {
            return;
        }
        if data
            .fields
            .get("timezone")
            .is_some_and(|v| !crate::platform::timezone::is_valid_iana_tz(v))
        {
            error.set("Use a time zone such as America/New_York".into());
            return;
        }
        data.osm = match osm().trim() {
            "" => None,
            s => match s.parse::<OsmId>() {
                Ok(id) => Some(id),
                Err(_) => {
                    error.set("Enter an OSM ID such as node:123".into());
                    return;
                }
            },
        };
        let submit_merchant = can_submit && submit_to_btcmap();
        if submit_merchant
            && (!connected()
                || data
                    .fields
                    .get("amenity")
                    .is_none_or(|c| c.trim().is_empty()))
        {
            error.set("Connect to BTCMap and enter a category before submitting.".into());
            return;
        }
        busy.set(true);
        spawn(async move {
            let result = publish_queue::enqueue_builder(
                data.builder(),
                QueueEventType::Other("place".into()),
            )
            .await;
            match result {
                Ok(e) => {
                    if let Some(place) = places::parse_place(&e) {
                        crate::stores::nostr_client::cache_queued_place_event(&e).await;
                        places_store::merge_place(place.clone());
                        if submit_merchant {
                            let result = async {
                                crate::services::btcmap_account::account()?
                                    .submit(&data)
                                    .await
                            }
                            .await;
                            if let Err(e) = result {
                                published.set(Some(place));
                                busy.set(false);
                                error.set(format!("Nostr publication queued. BTCMap submission was not confirmed. {e}"));
                                return;
                            }
                        }
                        busy.set(false);
                        on_created.call(place);
                        return;
                    } else {
                        error.set("Could not read the published place".into())
                    }
                }
                Err(e) => error.set(e),
            }
            busy.set(false);
        });
    };
    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "rounded-xl max-h-[85vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "p-4 space-y-3",
                DialogTitle { class: "text-xl font-semibold",
                    if editing {
                        "Edit place"
                    } else {
                        "Publish a place"
                    }
                }
                p { class: "text-sm text-muted-foreground",
                    "Tap the map to position the pin · {p.lat:.5}, {p.lon:.5}"
                }
                div { class: "relative isolate h-48 rounded-xl overflow-hidden",
                    MapCanvas {
                        handle,
                        center: p,
                        zoom: 16,
                        interactive: true,
                        on_event: move |e| match e {
                            MapJsEvent::Ready { .. } => handle.set_pin(Some(draft.peek().point)),
                            MapJsEvent::Click(p) => {
                                draft.write().point = p;
                                handle.set_pin(Some(p))
                            }
                            _ => {}
                        },
                    }
                }
                button {
                    class: "text-primary text-sm",
                    onclick: move |_| async move {
                        if let Ok(Some(loc)) = geocoding::reverse_geocode_city(p.lat, p.lon).await {
                            let mut data = draft.write();
                            if data.point == p {
                                for (key, value) in [
                                    ("addr:city", loc.city),
                                    ("addr:state", loc.state),
                                    ("addr:country", loc.country),
                                ] {
                                    if let Some(v) = value {
                                        data.fields.insert(key.into(), v);
                                    }
                                }
                            }
                        } else {
                            error.set("Could not find this city".into())
                        }
                    },
                    "Fill city, region and country from pin"
                }
                label { class: "block text-sm",
                    "Name"
                    input {
                        class: "block w-full bg-background border border-border rounded-xl p-2",
                        value: draft.read().name.clone(),
                        oninput: move |e| draft.write().name = e.value(),
                    }
                }
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                    for (k, title) in [
                        ("alt", "Description"),
                        ("amenity", "Category (e.g. cafe)"),
                        ("addr:street", "Street"),
                        ("addr:city", "City"),
                        ("addr:state", "State or region"),
                        ("addr:postcode", "Postal code"),
                        ("addr:country", "Country"),
                        ("phone", "Phone"),
                        ("website", "Website"),
                        ("opening_hours", "Hours (Mo-Fr 09:00-17:00)"),
                        ("timezone", "Time zone (e.g. Europe/Paris)"),
                        ("wheelchair", "Wheelchair (yes, limited, no)"),
                        ("cuisine", "Cuisine"),
                        ("lud16", "Lightning address"),
                    ]
                    {
                        label { class: "block text-sm", key: "{k}",
                            "{title}"
                            input {
                                class: "block w-full bg-background border border-border rounded-xl p-2",
                                value: draft.read().fields.get(k).cloned().unwrap_or_default(),
                                oninput: move |e| {
                                    let mut data = draft.write();
                                    if e.value().is_empty() {
                                        data.fields.remove(k);
                                    } else {
                                        data.fields.insert(k.into(), e.value());
                                    }
                                },
                            }
                        }
                    }
                    label { class: "block text-sm",
                        "OSM ID"
                        input {
                            class: "block w-full bg-background border border-border rounded-xl p-2",
                            placeholder: "node:123",
                            value: "{osm}",
                            oninput: move |e| osm.set(e.value()),
                        }
                    }
                }
                if !osm().trim().is_empty() {
                    button {
                        class: "text-sm text-primary",
                        disabled: busy(),
                        onclick: move |_| async move {
                            let Ok(id) = osm().trim().parse::<OsmId>() else {
                                error.set("Use an ID like node:123".into());
                                return;
                            };
                            busy.set(true);
                            let result = places_directory::lookup(&id).await;
                            busy.set(false);
                            if osm().trim().parse::<OsmId>().ok().as_ref() != Some(&id) {
                                return;
                            }
                            if let Some(place) = result {
                                let p = place.point();
                                let imported = record(&place, p);
                                let mut d = draft.write();
                                if d.name.trim().is_empty() {
                                    d.name = imported.name;
                                }
                                for (k, v) in imported.fields {
                                    d.fields.entry(k).or_insert(v);
                                }
                                d.point = p;
                                handle.set_view(p, 16);
                                handle.set_pin(Some(p));
                                error.set(String::new())
                            } else {
                                error.set("OpenStreetMap place unavailable".into())
                            }
                        },
                        "Move pin and fill empty fields from OpenStreetMap"
                    }
                }
                HoursBuilder { draft }
                div { class: "flex gap-2 overflow-auto",
                    for (i, photo) in draft.read().photos.iter().enumerate() {
                        button {
                            title: "Remove photo",
                            onclick: move |_| {
                                draft.write().photos.remove(i);
                            },
                            if !crate::platform::http::is_full_proxy_active()
                                && let Some(url) = places_directory::photos(std::slice::from_ref(photo)).next()
                            {
                                img { src: url, class: "h-16 rounded-lg" }
                            }
                            "Remove"
                        }
                    }
                }
                MediaUploader {
                    button_label: "Add photo".to_string(),
                    accept: "image/*",
                    on_upload: move |url: String| draft.write().photos.push(vec![format!("url {url}")]),
                }
                if can_submit && published.read().is_none() {
                    label { class: "flex gap-2 text-sm items-center",
                        input {
                            r#type: "checkbox",
                            checked: submit_to_btcmap(),
                            disabled: busy(),
                            onchange: move |e| submit_to_btcmap.set(e.checked()),
                        }
                        "Also submit this Bitcoin merchant to BTCMap"
                    }
                    if submit_to_btcmap() {
                        p { class: "text-xs text-muted-foreground",
                            "BTCMap will receive the name, category, coordinates and business details for public review."
                        }
                        super::contributions::Connect { connected }
                    }
                }
                if !error().is_empty() {
                    p { class: "text-destructive text-sm", "{error}" }
                }
                div { class: "flex justify-end gap-4",
                    if let Some(place) = published() {
                        button { onclick: move |_| on_created.call(place.clone()), "Done" }
                    } else {
                        button { onclick: move |_| on_close.call(()), "Cancel" }
                        button {
                            class: "bg-primary text-primary-foreground rounded-xl px-4 py-2 disabled:opacity-50",
                            disabled: busy() || draft.read().name.trim().is_empty(),
                            onclick: submit,
                            if submit_to_btcmap() {
                                "Publish and submit"
                            } else {
                                "Publish to Nostr"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn HoursBuilder(mut draft: Signal<PlaceRecord>) -> Element {
    let mut days = use_signal(|| "Mo-Fr".to_string());
    let mut start = use_signal(|| "09:00".to_string());
    let mut end = use_signal(|| "17:00".to_string());
    let mut closed = use_signal(|| false);
    let field = "rounded-lg border border-border bg-background p-2";
    rsx! {
        details { class: "text-sm",
            summary { class: "cursor-pointer text-primary", "Build opening hours" }
            div { class: "flex flex-wrap gap-2 items-center py-2",
                select {
                    class: field,
                    aria_label: "Days",
                    onchange: move |e| days.set(e.value()),
                    for day in ["Mo-Fr", "Sa-Su", "Mo-Su", "Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                        option { value: day, "{day}" }
                    }
                }
                if !closed() {
                    input {
                        class: field,
                        aria_label: "Opens",
                        r#type: "time",
                        value: "{start}",
                        oninput: move |e| start.set(e.value()),
                    }
                    input {
                        class: field,
                        aria_label: "Closes",
                        r#type: "time",
                        value: "{end}",
                        oninput: move |e| end.set(e.value()),
                    }
                }
                label {
                    input {
                        r#type: "checkbox",
                        checked: closed(),
                        onchange: move |e| closed.set(e.checked()),
                    }
                    " Closed"
                }
                button {
                    class: field,
                    disabled: !closed() && (start().is_empty() || end().is_empty()),
                    onclick: move |_| {
                        let interval = if closed() {
                            "off".to_string()
                        } else {
                            format!("{}-{}", start(), end())
                        };
                        let mut record = draft.write();
                        let hours = record.fields.entry("opening_hours".into()).or_default();
                        if !hours.trim().is_empty() {
                            hours.push_str("; ")
                        }
                        hours.push_str(&format!("{} {interval}", days()));
                    },
                    "Add hours"
                }
                button {
                    class: field,
                    onclick: move |_| {
                        draft.write().fields.insert("opening_hours".into(), "24/7".into());
                    },
                    "Set 24/7"
                }
            }
        }
    }
}
