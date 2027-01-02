//! NIP-51 public bookmark sets. Standard a/i references remain usable by
//! other clients. Optional location tags let a guide open without N extra REQs.
use super::{ACTION, BUTTON, FIELD, Place};
use crate::{
    components::{
        icons::{
            AlertTriangleIcon, ArrowLeftIcon, BitcoinIcon, BookOpenIcon, ChevronRightIcon,
            LockIcon, MapPinIcon, RefreshIcon,
        },
        CopyButton, PublishQueueIndicator,
    },
    platform::map::{MapHandle, MapPoint},
    routes::MapQuery,
    services::{places, places_directory},
    stores::{
        auth_store, nostr_client,
        publish_queue::{self, types::QueueEventType},
    },
    utils::{
        event::{build_naddr, tag_value},
        format::format_npub_short,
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
fn description(e: &NostrEvent) -> Option<String> {
    tag_value(e, "description")
        .or_else(|| tag_value(e, "summary"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
fn place_count(e: &NostrEvent) -> usize {
    e.tags
        .iter()
        .filter(|t| matches!(t.as_slice().first().map(String::as_str), Some("i" | "a")))
        .count()
}
async fn browse(mine: bool) -> Result<Vec<NostrEvent>, String> {
    let mut filter = Filter::new()
        .kinds([Kind::Custom(30003), Kind::Custom(30004)])
        .hashtag("place-guide")
        .limit(80);
    if mine {
        let key = auth_store::get_pubkey().ok_or("Sign in to view your saved guides")?;
        filter = filter.author(PublicKey::parse(&key).map_err(|e| e.to_string())?);
    }
    nostr_client::fetch(filter, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())
}
#[component]
pub fn GuideBrowser() -> Element {
    let mut tab = use_signal(|| "Community");
    let has_signer = *nostr_client::HAS_SIGNER.read();
    rsx! {
        section { class: "max-w-6xl w-full mx-auto px-3 sm:px-5 py-5 space-y-5",
            div { class: "flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-blue-500",
                        BookOpenIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        h2 { class: "text-lg font-bold tracking-tight text-foreground",
                            "Place Guides"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Curated NIP-51 place collections shared on Nostr, plus your optional BTCMap saves."
                        }
                    }
                }
                // Segmented view track (§8C)
                div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 overflow-x-auto scrollbar-hide self-start sm:self-auto shrink-0",
                    for label in ["Community", "My guides", "BTCMap saves"] {
                        button {
                            key: "guide-tab-{label}",
                            r#type: "button",
                            class: if tab() == label {
                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs whitespace-nowrap transition cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                            },
                            aria_pressed: tab() == label,
                            onclick: move |_| tab.set(label),
                            "{label}"
                        }
                    }
                }
            }

            if tab() == "BTCMap saves" {
                if has_signer && let Some(pk) = auth_store::get_pubkey() {
                    for _ in std::iter::once(()) {
                        SavedMerchants { key: "{pk}" }
                    }
                } else {
                    div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-orange-500",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground",
                            "Sign in to access saved Bitcoin merchants"
                        }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Connect your Nostr account to sync optional BTCMap saves separately from public Nostr guides."
                        }
                    }
                }
            } else if tab() == "My guides" && !has_signer {
                div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                        LockIcon { class: "w-6 h-6".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground",
                        "Sign in to view your place guides"
                    }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                        "Open any place and tap Save to guide to build shareable collections of your favorite spots."
                    }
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
        div { class: "space-y-4",
            p { class: "text-xs text-muted-foreground",
                "BTCMap saves stay separate from public Nostr guides. Open a saved merchant to add it to a guide or Trip Board."
            }
            crate::components::places::contributions::Connect { connected }
            if connected() {
                SavedList {}
            }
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
            None => rsx! {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3.5 animate-pulse",
                    for i in 0..6 {
                        div {
                            key: "saved-skel-{i}",
                            class: "h-20 rounded-2xl border border-border/60 bg-card p-4 space-y-2",
                            div { class: "h-4 w-2/3 bg-muted rounded" }
                            div { class: "h-3 w-1/3 bg-muted rounded" }
                        }
                    }
                }
            },
            Some(Err(e)) => rsx! {
                div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                        AlertTriangleIcon { class: "w-6 h-6".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground", "Couldn't load BTCMap saves" }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto", "{e}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                        onclick: move |_| saved.restart(),
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Retry"
                    }
                }
            },
            Some(Ok(rows)) => rsx! {
                if !error().is_empty() {
                    p { role: "status", class: "text-xs text-destructive rounded-xl border border-destructive/30 bg-destructive/10 px-3.5 py-2.5",
                        "{error}"
                    }
                }
                if rows.is_empty() {
                    div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-orange-500",
                            BitcoinIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground", "No saved merchants yet" }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Open any Bitcoin-friendly place on the Nearby tab and choose Save on BTCMap."
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3.5",
                        for row in rows {
                            {
                                let id = row.id;
                                let name = row.name.clone().unwrap_or_else(|| format!("Merchant #{id}"));
                                let point = row.lat.zip(row.lon).and_then(|(lat, lon)| Point::new(lat, lon));
                                rsx! {
                                    div {
                                        key: "{id}",
                                        class: "flex items-center gap-3 p-4 rounded-2xl border border-border/60 bg-card shadow-xs hover:border-blue-500/40 transition",
                                        div { class: "w-9 h-9 rounded-xl bg-orange-500/12 text-orange-500 flex items-center justify-center shrink-0",
                                            BitcoinIcon { class: "w-4 h-4".to_string() }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "grow min-w-0 text-left font-semibold text-sm text-foreground hover:text-blue-600 dark:hover:text-blue-400 transition truncate cursor-pointer",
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
                                            if opening() == Some(id) { "…" }
                                        }
                                        if let Some(point) = point {
                                            Link {
                                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-muted/80 hover:bg-accent text-foreground transition shrink-0",
                                                to: crate::route_paths::maps_with_query(&(MapQuery::pin(point, name.clone()))),
                                                MapPinIcon { class: "w-3 h-3 text-blue-500".to_string() }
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
    }
}

#[component]
fn GuideList(mine: bool) -> Element {
    let mut data = use_resource(move || browse(mine));
    rsx! {
        match &*data.read() {
            None => rsx! {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 animate-pulse",
                    for i in 0..6 {
                        div {
                            key: "guide-skel-{i}",
                            class: "rounded-2xl border border-border/60 bg-card p-4 space-y-2.5",
                            div { class: "flex items-center justify-between gap-2",
                                div { class: "h-4 w-2/3 bg-muted rounded" }
                                div { class: "h-5 w-16 bg-muted rounded-full" }
                            }
                            div { class: "h-3 w-full bg-muted rounded" }
                            div { class: "h-3 w-1/3 bg-muted rounded" }
                        }
                    }
                }
            },
            Some(Err(e)) => rsx! {
                div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                        AlertTriangleIcon { class: "w-6 h-6".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground", "Couldn't load place guides" }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto", "{e}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition cursor-pointer",
                        onclick: move |_| data.restart(),
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Retry"
                    }
                }
            },
            Some(Ok(list)) => rsx! {
                if list.is_empty() {
                    div { class: "text-center py-14 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            BookOpenIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground",
                            if mine { "You haven't created a place guide yet" } else { "No place guides found on your relays yet" }
                        }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Open any place from the Nearby tab and tap Save to guide to curate a shareable collection."
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for e in list {
                            if let Some(naddr) = address(e) {
                                {
                                    let count = place_count(e);
                                    let desc = description(e);
                                    let author_npub = format_npub_short(&e.pubkey.to_hex());
                                    rsx! {
                                        Link {
                                            key: "{e.id}",
                                            class: "group flex flex-col gap-2.5 rounded-2xl border border-border/60 bg-card shadow-xs p-4 hover:border-blue-500/40 hover:shadow-md transition",
                                            to: crate::route_paths::place_guide(&naddr),
                                            div { class: "flex items-start justify-between gap-2",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-xl bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                                                        BookOpenIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                    strong { class: "text-sm font-semibold text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition-colors line-clamp-1",
                                                        "{title(e)}"
                                                    }
                                                }
                                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground whitespace-nowrap shrink-0 tabular-nums",
                                                    "{count} "
                                                    if count == 1 { "place" } else { "places" }
                                                }
                                            }
                                            if let Some(ref text) = desc {
                                                p { class: "text-xs text-muted-foreground line-clamp-2", "{text}" }
                                            }
                                            div { class: "flex items-center justify-between gap-2 pt-1 mt-auto text-[11px] text-muted-foreground",
                                                span { class: "truncate font-mono", "{author_npub}" }
                                                ChevronRightIcon { class: "w-3.5 h-3.5 shrink-0 opacity-60 group-hover:opacity-100 group-hover:translate-x-0.5 transition".to_string() }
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
        div { class: "min-h-dynamic-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-3xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            to: crate::route_paths::places_home(),
                            title: "Back to Places",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            match &*data.read() {
                                Some(Ok(guide)) => guide.title.clone(),
                                _ => "Place Guide".to_string(),
                            }
                        }
                    }
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
                    }
                }
            }
            div { class: "p-4 sm:p-5 max-w-3xl mx-auto space-y-4",
                match &*data.read() {
                    Some(Ok(guide)) => rsx! {
                        h1 { class: "text-xl font-bold tracking-tight text-foreground", "{guide.title}" }
                        div { class: "flex gap-2 items-center flex-wrap",
                            if !guide.pins.is_empty() {
                                Link {
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 transition",
                                    to: crate::route_paths::maps_with_query(&(query)),
                                    MapPinIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Map all ({guide.pins.len()})"
                                }
                            }
                            CopyButton { value: format!("https://nostr.blue/places/list/{naddr}"), label: "Guide link" }
                        }
                        if guide.pins.is_empty() {
                            div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-2.5",
                                div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                    MapPinIcon { class: "w-5 h-5".to_string() }
                                }
                                p { class: "text-sm font-semibold text-foreground", "No places could be located for this guide." }
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for pin in &guide.pins {
                                    Link {
                                        key: "{pin.id}",
                                        class: "group flex items-center justify-between gap-3 rounded-2xl border border-border/60 bg-card shadow-xs p-4 hover:border-blue-500/40 hover:shadow-sm transition",
                                        to: route(&pin.id),
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            MapPinIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                            span { class: "text-sm font-medium text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition-colors truncate",
                                                "{pin.name}"
                                            }
                                        }
                                        ChevronRightIcon { class: "w-4 h-4 text-muted-foreground shrink-0 group-hover:translate-x-0.5 transition".to_string() }
                                    }
                                }
                            }
                        }
                    },
                    Some(Err(e)) => rsx! {
                        div { class: "text-center py-12 px-6 border border-dashed border-border/80 rounded-2xl bg-card/40 space-y-2.5",
                            div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                                AlertTriangleIcon { class: "w-5 h-5".to_string() }
                            }
                            p { class: "text-sm font-semibold text-foreground", "Couldn't load guide" }
                            p { class: "text-xs text-muted-foreground", "{e}" }
                        }
                    },
                    None => rsx! {
                        div { class: "space-y-3 animate-pulse",
                            div { class: "h-7 w-1/2 bg-muted rounded-lg" }
                            for i in 0..4 {
                                div { key: "gb-skel-{i}", class: "h-14 rounded-2xl bg-muted/70" }
                            }
                        }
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
            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-background/95 backdrop-blur-md border border-border shadow-md hover:bg-accent transition pointer-events-auto",
            to: crate::route_paths::place_guide(&naddr),
            ArrowLeftIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
            match &*data.read() {
                Some(Ok(t)) => rsx! { "{t}" },
                Some(Err(e)) => rsx! { "{e}" },
                None => rsx! { "Loading guide…" },
            }
        }
    }
}
