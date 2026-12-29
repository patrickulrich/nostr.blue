//! NIP-51 public bookmark sets. Standard a/i references remain usable by
//! other clients. Optional location tags let a guide open without N extra REQs.
use super::{ACTION, BUTTON, FIELD, Place};
use crate::{
    components::CopyButton,
    platform::map::{MapHandle, MapPoint},
    routes::MapQuery,
    services::{places, places_directory},
    stores::{
        auth_store, nostr_client,
        publish_queue::{self, types::QueueEventType},
    },
    utils::{
        event::{build_naddr, tag_value},
        nips::nip19::parse_naddr,
    },
};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventBuilder, Filter, Kind, PublicKey, Tag};
use nostrblue_protocol::places::{OsmId, Point};

fn address(e: &NostrEvent) -> Option<String> {
    build_naddr(e.kind.as_u16(), &e.pubkey.to_hex(), &tag_value(e, "d")?)
}
fn title(e: &NostrEvent) -> String {
    tag_value(e, "title").unwrap_or_else(|| "Place guide".into())
}
async fn browse(mine: bool) -> Result<Vec<NostrEvent>, String> {
    let mut filter = Filter::new()
        .kinds([Kind::Custom(30003), Kind::Custom(30004)])
        .hashtag("place-guide")
        .limit(80);
    if mine {
        let key = auth_store::get_pubkey().ok_or("Sign in to save places")?;
        filter = filter.author(PublicKey::parse(&key).map_err(|e| e.to_string())?);
    }
    nostr_client::fetch(filter, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())
}
#[component]
pub fn GuideBrowser() -> Element {
    let mut tab = use_signal(|| "Community");
    rsx! {
        div { class: "p-4 space-y-3 overflow-auto",
            div { class: "flex gap-2 flex-wrap",
                for label in ["Community", "My guides", "BTCMap saves"] {
                    button {
                        class: if tab() == label { ACTION } else { BUTTON },
                        aria_pressed: tab() == label,
                        onclick: move |_| tab.set(label),
                        "{label}"
                    }
                }
            }
            if tab() == "BTCMap saves" {
                if let Some(pk) = auth_store::get_pubkey() {
                    for _ in std::iter::once(()) {
                        SavedMerchants { key: "{pk}" }
                    }
                } else {
                    p { "Sign in to access saved Bitcoin merchants." }
                }
            } else {
                for _ in std::iter::once(()) {
                    GuideList { key: "{tab}", mine: tab() == "My guides" }
                }
            }
        }
    }
}

#[component]
fn SavedMerchants() -> Element {
    let connected = use_signal(|| crate::services::btcmap_account::account().is_ok());
    rsx! {
        p { class: "text-sm text-muted-foreground",
            "BTCMap saves stay separate from public guides. Open a saved place to add it to a guide."
        }
        crate::components::places::contributions::Connect { connected }
        if connected() {
            SavedList {}
        }
    }
}

#[component]
fn SavedList() -> Element {
    let mut saved =
        use_resource(|| async { crate::services::btcmap_account::account()?.saved().await });
    let mut opening = use_signal(|| None::<u64>);
    let mut error = use_signal(String::new);
    let nav = navigator();
    rsx! {
        match &*saved.read() {
            None => rsx! { p { "Loading saved places…" } },
            Some(Err(e)) => rsx! {
                p { "{e}" }
                button { class: BUTTON, onclick: move |_| saved.restart(), "Retry" }
            },
            Some(Ok(rows)) => rsx! {
                if rows.is_empty() {
                    p { "No saved merchants yet. Open a Bitcoin place and choose Save on BTCMap." }
                }
                if !error().is_empty() {
                    p { role: "status", class: "text-sm text-destructive", "{error}" }
                }
                for row in rows {
                    {
                        let id = row.id;
                        let name = row.name.clone().unwrap_or_else(|| format!("Merchant #{id}"));
                        let point = row.lat.zip(row.lon).and_then(|(lat, lon)| Point::new(lat, lon));
                        rsx! {
                            div { key: "{id}", class: "flex items-center gap-3 p-3 border border-border rounded-xl",
                                button {
                                    class: "grow text-left font-medium hover:underline",
                                    disabled: opening().is_some(),
                                    onclick: move |_| async move {
                                        opening.set(Some(id));
                                        error.set(String::new());
                                        // Saved rows have no OSM ID. Look up only the chosen merchant.
                                        let result = async {
                                            let lang = crate::stores::ui::i18n::ACTIVE_LOCALE.read().code();
                                            let info = places_directory::client()?.details(id, lang).await?;
                                            places_directory::from_details(&info)
                                                .filter(|_| info.merchant.id == id)
                                                .ok_or_else(|| "Merchant unavailable".to_string())
                                        }.await;
                                        opening.set(None);
                                        match result {
                                            Ok(place) => { nav.push(super::place_route(&place)); }
                                            Err(e) => error.set(e),
                                        }
                                    },
                                    "{name}"
                                    if opening() == Some(id) { " …" }
                                }
                                if let Some(point) = point {
                                    Link {
                                        class: BUTTON,
                                        to: crate::route_paths::maps_with_query(&(MapQuery::pin(point, name.clone()))),
                                        "Map"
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
fn GuideList(mine: bool) -> Element {
    let data = use_resource(move || browse(mine));
    rsx! {
        div { class: "space-y-3",
            match &*data.read() {
                None => rsx! {
                    p { "Loading guides…" }
                },
                Some(Err(e)) => rsx! {
                    p { "{e}" }
                },
                Some(Ok(list)) => rsx! {
                    if list.is_empty() {
                        p { "No guides here yet. Save a place from its detail page to create one." }
                    }
                    for e in list {
                        if let Some(naddr) = address(e) {
                            Link {
                                class: "block rounded-xl border border-border p-4 hover:bg-accent",
                                to: crate::route_paths::place_guide(&naddr),
                                strong { "{title(e)}" }
                                p { class: "text-xs text-muted-foreground",
                                    "{crate::utils::truncate_pubkey(&e.pubkey.to_hex())}"
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}
#[component]
pub fn SavePlace(place: Place) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        button { class: BUTTON, onclick: move |_| open.toggle(),
            if open() {
                "Cancel"
            } else {
                "Save to guide"
            }
        }
        if open() {
            SaveForm { place }
        }
    }
}
#[component]
fn SaveForm(place: Place) -> Element {
    let data = use_resource(|| browse(true));
    let mut selected = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut message = use_signal(String::new);
    let nav = navigator();
    rsx! {
        div { class: "space-y-2",
            p { class: "text-sm", "Place guides are public." }
            select {
                class: FIELD,
                aria_label: "Place guide",
                onchange: move |e| selected.set(e.value()),
                option { value: "", "New guide" }
                if let Some(Ok(list)) = &*data.read() {
                    for e in list {
                        option { value: e.id.to_hex(), "{title(e)}" }
                    }
                }
            }
            if selected().is_empty() {
                input {
                    class: FIELD,
                    placeholder: "Guide name",
                    value: "{name}",
                    oninput: move |e| name.set(e.value()),
                }
            }
            button {
                class: ACTION,
                disabled: busy() || (selected().is_empty() && name().trim().is_empty()),
                onclick: move |_| {
                    let old = data
                        .read()
                        .as_ref()
                        .and_then(|v| v.as_ref().ok())
                        .and_then(|list| list.iter().find(|e| e.id.to_hex() == selected()))
                        .cloned();
                    let Some(builder) = append(old, &name(), &place) else {
                        message.set("Already saved or unavailable".into());
                        return;
                    };
                    busy.set(true);
                    spawn(async move {
                        let sent = publish_queue::enqueue_builder(
                                builder,
                                QueueEventType::Other("place guide".into()),
                            )
                            .await;
                        busy.set(false);
                        match sent {
                            Ok(e) => {
                                if let Some(naddr) = address(&e) {
                                    nostr_client::cache_queued_place_event(&e).await;
                                    nav.push(crate::route_paths::place_guide(&naddr));
                                }
                            }
                            Err(e) => message.set(e),
                        }
                    });
                },
                "Save publicly"
            }
            p { "{message}" }
        }
    }
}
fn append(old: Option<NostrEvent>, name: &str, p: &Place) -> Option<EventBuilder> {
    let (kind, body, mut tags) = if let Some(e) = old {
        if Some(e.pubkey.to_hex()) != auth_store::get_pubkey() || !e.content.is_empty() {
            return None;
        }
        (
            e.kind,
            e.content,
            e.tags.iter().cloned().collect::<Vec<_>>(),
        )
    } else {
        (
            Kind::Custom(30003),
            String::new(),
            vec![
                Tag::identifier(uuid::Uuid::new_v4().to_string()),
                Tag::custom("title", [name.trim()]),
                Tag::custom("t", ["place-guide"]),
            ],
        )
    };
    let (k, id) = if let Some(c) = p.coordinate() {
        ("a", c)
    } else {
        ("i", p.osm()?.to_string())
    };
    if tags
        .iter()
        .any(|t| t.as_slice().first().is_some_and(|s| s == k) && t.content() == Some(&id))
    {
        return None;
    }
    tags.push(Tag::custom(k, [&id]));
    tags.push(Tag::custom(
        "location",
        [
            id,
            p.point().lat.to_string(),
            p.point().lon.to_string(),
            p.name.clone(),
        ],
    ));
    Some(EventBuilder::new(kind, body).tags(tags))
}
struct Guide {
    title: String,
    pins: Vec<MapPoint>,
}
pub fn route(id: &str) -> crate::route_paths::RoutePath {
    if let Ok(osm) = id.parse::<OsmId>() {
        super::osm_route(&osm)
    } else {
        crate::route_paths::address(id)
    }
}
async fn load(naddr: String) -> Result<Guide, String> {
    let p = parse_naddr(&naddr)?;
    if !matches!(p.kind, 30003 | 30004) {
        return Err("Invalid guide kind".into());
    }
    let event = nostr_client::fetch_event_by_coordinate_with_relays(
        p.kind,
        p.pubkey,
        p.identifier,
        p.relay_hints,
    )
    .await?
    .ok_or("Guide not found")?;
    resolve(&event).await
}

async fn resolve(event: &NostrEvent) -> Result<Guide, String> {
    if !event
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("t") && t.content() == Some("place-guide"))
    {
        return Err("Not a place guide".into());
    }
    let mut targets = Vec::new();
    let mut missing_osm = Vec::new();
    let mut missing_places = Vec::new();
    for tag in event
        .tags
        .iter()
        .filter(|t| matches!(t.as_slice().first().map(String::as_str), Some("i" | "a")))
        .take(100)
    {
        let Some(reference) = tag.content() else {
            continue;
        };
        let osm = reference.parse::<OsmId>().ok();
        let id = if let Some(osm) = &osm {
            osm.to_string()
        } else if let Ok(c) = parse_naddr(reference)
            && c.kind == 37515
        {
            places::place_naddr(&c.pubkey, &c.identifier)
        } else {
            continue;
        };
        let snap = event.tags.iter().find_map(|t| {
            let s = t.as_slice();
            if s.len() < 5 || s[0] != "location" || s[1] != reference {
                return None;
            }
            Some((
                Point::new(s[2].parse().ok()?, s[3].parse().ok()?)?,
                s[4].clone(),
            ))
        });
        if snap.is_none() {
            if let Some(osm) = osm {
                missing_osm.push(osm);
            } else {
                let c = parse_naddr(&id)?;
                missing_places.push(
                    Filter::new()
                        .kind(Kind::Custom(37515))
                        .author(PublicKey::parse(&c.pubkey).map_err(|e| e.to_string())?)
                        .identifier(c.identifier)
                        .limit(1),
                );
            }
        }
        targets.push((id, snap));
    }
    // Resolve older sets that only have references with one request per source.
    let nostr = async {
        if missing_places.is_empty() {
            return Vec::new();
        }
        nostr_client::fetch(missing_places, nostr_client::FetchProfile::Ui)
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(places::parse_place)
            .collect::<Vec<_>>()
    };
    let (public, signed) = futures::join!(places_directory::lookup_many(&missing_osm), nostr);
    let mut resolved = std::collections::HashMap::new();
    for place in public.into_iter().chain(signed) {
        let id = if place.pubkey.is_empty() {
            place.id.clone()
        } else {
            places::place_naddr(&place.pubkey, &place.d_tag)
        };
        resolved.entry(id).or_insert((place.point(), place.name));
    }
    let pins = targets
        .into_iter()
        .filter_map(|(id, snap)| {
            let (point, name) = snap.or_else(|| resolved.remove(&id))?;
            Some(MapPoint {
                id,
                point,
                name,
                highlight: false,
            })
        })
        .collect();
    Ok(Guide {
        title: title(event),
        pins,
    })
}
#[component]
pub fn PlaceGuide(naddr: String) -> Element {
    rsx! {
        for naddr in std::iter::once(naddr) {
            GuideBody { key: "{naddr}", naddr }
        }
    }
}

#[component]
pub fn GuideBody(naddr: String, event: Option<NostrEvent>) -> Element {
    let mut query = MapQuery::default();
    query.0.list = Some(naddr.clone());
    let source = naddr.clone();
    let data = use_resource(move || {
        let source = source.clone();
        let event = event.clone();
        async move {
            if let Some(event) = event {
                resolve(&event).await
            } else {
                load(source).await
            }
        }
    });
    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-3xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            to: crate::route_paths::places_home(),
                            title: "Back to Places",
                            crate::components::icons::ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            match &*data.read() {
                                Some(Ok(guide)) => guide.title.clone(),
                                _ => "Place Guide".to_string(),
                            }
                        }
                    }
                    crate::components::PublishQueueIndicator {}
                }
            }
            div { class: "p-4 sm:p-5 max-w-3xl mx-auto space-y-3",
                match &*data.read() {
                    Some(Ok(guide)) => rsx! {
                        h1 { class: "text-xl font-bold", "{guide.title}" }
                        div { class: "flex gap-2 items-center flex-wrap",
                            if !guide.pins.is_empty() {
                                Link { class: ACTION, to: crate::route_paths::maps_with_query(&(query)), "Map all ({guide.pins.len()})" }
                            }
                            CopyButton { value: format!("https://nostr.blue/places/list/{naddr}"), label: "Guide link" }
                        }
                        if guide.pins.is_empty() {
                            p { "No places could be located for this guide." }
                        }
                        for pin in &guide.pins {
                            Link {
                                class: "block rounded-xl border border-border p-4 hover:bg-accent",
                                to: route(&pin.id),
                                "{pin.name}"
                            }
                        }
                    },
                    Some(Err(e)) => rsx! {
                        p { "{e}" }
                    },
                    None => rsx! {
                        p { "Loading guide…" }
                    },
                }
            }
        }
    }
}
#[component]
pub fn GuideLayer(naddr: String, handle: MapHandle) -> Element {
    let source = naddr.clone();
    let data = use_resource(move || {
        let source = source.clone();
        async move {
            let guide = load(source).await?;
            handle.set_points("guide", &guide.pins, "#9333ea");
            if !guide.pins.is_empty() {
                handle.fit_points(&guide.pins)
            }
            Ok::<_, String>(guide.title)
        }
    });
    use_drop(move || handle.remove_layer("guide"));
    rsx! {
        Link {
            class: "{BUTTON} pointer-events-auto",
            to: crate::route_paths::place_guide(&naddr),
            match &*data.read() {
                Some(Ok(t)) => rsx! { "← {t}" },
                Some(Err(e)) => rsx! { "{e}" },
                None => rsx! { "Loading guide…" },
            }
        }
    }
}
