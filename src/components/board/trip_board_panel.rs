//! Interactive Trip Board Mode Panel (NBIP-01 TripBoard + Encrypted Trip Companion)
//!
//! Renders an interactive route map (`#[cfg(feature = "places")]`), numbered itinerary with
//! sequential hop distances, visited checkoffs, along-the-route corridor suggestions,
//! GPX / GeoJSON / Markdown Memory Reel exports, and an encrypted Private Packing & Notes drawer.
#[cfg(feature = "places")]
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    CheckCircleIcon, CompassIcon, CopyIcon, DownloadIcon, LockIcon, MapPinIcon, PlusIcon,
    TrashBinIcon,
};
#[cfg(feature = "places")]
use crate::components::icons::SparklesIcon;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{Pin, PinMetadata, Pinboard};
use crate::stores::trip_companion_store;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::places::{
    export_trip_geojson, export_trip_gpx, export_trip_markdown_reel, haversine_km,
    total_route_distance_km, Point, TripStopExport,
};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone, PartialEq)]
struct ResolvedStop {
    pin: Pin,
    title: String,
    section: Option<String>,
    point: Point,
    hop_km_from_prev: Option<f64>,
}

#[component]
pub fn TripBoardPanel(
    board: Pinboard,
    pins: Vec<Pin>,
    metadata_map: HashMap<String, PinMetadata>,
    on_inspect_pin: EventHandler<(Pin, Option<PinMetadata>)>,
) -> Element {
    let toast = consume_toast();
    let board_a_tag = board.a_tag.clone();
    let has_signer = *HAS_SIGNER.read();

    let mut show_companion = use_signal(|| false);
    let mut new_pack_item = use_signal(String::new);
    let mut notes_draft = use_signal(String::new);
    let mut notes_synced_board = use_signal(String::new);
    let mut saving_pad = use_signal(|| false);

    // Load encrypted Trip Scratchpad on board open when signed in
    let board_for_load = board_a_tag.clone();
    use_effect(use_reactive((&board_for_load, &has_signer), move |(a_tag, signed_in)| {
        if !signed_in {
            return;
        }
        spawn(async move {
            let pad = trip_companion_store::load_trip_scratchpad(&a_tag).await;
            if *notes_synced_board.peek() != a_tag {
                notes_draft.set(pad.notes.clone());
                notes_synced_board.set(a_tag);
            }
        });
    }));

    let scratchpad = trip_companion_store::get_trip_scratchpad_tracked(&board_a_tag);
    let scratchpad_hydrated = trip_companion_store::is_trip_scratchpad_hydrated_tracked(&board_a_tag);
    let can_edit_scratchpad = scratchpad_hydrated && !scratchpad.is_read_only_future_schema();

    // Build ordered geographic stops
    let mut stops: Vec<ResolvedStop> = Vec::new();
    let mut prev_pt: Option<Point> = None;
    for pin in &pins {
        if let Some(geo) = pin.geo
            && let Some(pt) = Point::new(geo.lat, geo.lon)
        {
            let title = metadata_map
                .get(&pin.event_id)
                .and_then(|m| m.title.clone())
                .or_else(|| pin.title.clone())
                .unwrap_or_else(|| pin.display_title());
            let section = pin.section_labels().into_iter().next();
            let hop = prev_pt.map(|p| haversine_km(p, pt));
            prev_pt = Some(pt);
            stops.push(ResolvedStop {
                pin: pin.clone(),
                title,
                section,
                point: pt,
                hop_km_from_prev: hop,
            });
        }
    }

    let route_points: Vec<Point> = stops.iter().map(|s| s.point).collect();
    let total_km = total_route_distance_km(&route_points);
    let export_stops: Vec<TripStopExport> = stops
        .iter()
        .map(|s| TripStopExport {
            name: s.title.clone(),
            lat: s.point.lat,
            lon: s.point.lon,
            note: (!s.pin.content.trim().is_empty()).then(|| s.pin.content.trim().to_string()),
            section: s.section.clone(),
        })
        .collect();

    let slug: String = board
        .display_title()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let file_stem = if slug.is_empty() {
        "trip-board".to_string()
    } else {
        slug
    };

    let board_title_gpx = board.display_title().to_string();
    let stops_gpx = export_stops.clone();
    let stem_gpx = file_stem.clone();
    let handle_download_gpx = move |_| {
        let content = export_trip_gpx(&board_title_gpx, &stops_gpx);
        match crate::platform::download::save_file(
            &format!("{stem_gpx}.gpx"),
            &content,
            "application/gpx+xml",
        ) {
            Ok(_) => toast.success(
                "GPX exported".to_string(),
                ToastOptions::new()
                    .description("Saved route for offline GPS apps.")
                    .duration(Duration::from_secs(2))
                    .permanent(false),
            ),
            Err(e) => toast.error(
                "Export failed".to_string(),
                ToastOptions::new()
                    .description(e)
                    .duration(Duration::from_secs(3))
                    .permanent(false),
            ),
        }
    };

    let board_title_geo = board.display_title().to_string();
    let stops_geo = export_stops.clone();
    let stem_geo = file_stem.clone();
    let handle_download_geojson = move |_| {
        let content = export_trip_geojson(&board_title_geo, &stops_geo);
        match crate::platform::download::save_file(
            &format!("{stem_geo}.geojson"),
            &content,
            "application/geo+json",
        ) {
            Ok(_) => toast.success(
                "GeoJSON exported".to_string(),
                ToastOptions::new()
                    .description("Saved GeoJSON FeatureCollection.")
                    .duration(Duration::from_secs(2))
                    .permanent(false),
            ),
            Err(e) => toast.error(
                "Export failed".to_string(),
                ToastOptions::new()
                    .description(e)
                    .duration(Duration::from_secs(3))
                    .permanent(false),
            ),
        }
    };

    let board_title_md = board.display_title().to_string();
    let stops_md = export_stops.clone();
    let handle_copy_reel = move |_| {
        let md = export_trip_markdown_reel(&board_title_md, &stops_md);
        spawn(async move {
            match crate::platform::clipboard::copy_to_clipboard(&md).await {
                Ok(_) => toast.success(
                    "Memory Reel copied!".to_string(),
                    ToastOptions::new()
                        .description("Markdown trip summary copied to clipboard.")
                        .duration(Duration::from_secs(2))
                        .permanent(false),
                ),
                Err(e) => toast.error(
                    "Copy failed".to_string(),
                    ToastOptions::new()
                        .description(e)
                        .duration(Duration::from_secs(3))
                        .permanent(false),
                ),
            }
        });
    };

    let visited_count = stops
        .iter()
        .filter(|s| scratchpad.visited_pins.iter().any(|v| v == &s.pin.d_tag))
        .count();

    rsx! {
        div { class: "space-y-4",
            // Trip toolbar: stats + exports + Private Packing & Notes toggle
            div { class: "flex flex-wrap items-center justify-between gap-2 p-3 rounded-2xl border border-border/80 bg-card/80",
                div { class: "flex flex-wrap items-center gap-3 text-xs",
                    span { class: "inline-flex items-center gap-1.5 font-semibold text-foreground",
                        CompassIcon { class: "w-4 h-4 text-primary".to_string() }
                        {format!("{} mapped stop{}", stops.len(), if stops.len() == 1 { "" } else { "s" })}
                    }
                    if stops.len() >= 2 {
                        span { class: "text-muted-foreground",
                            {format!("{total_km:.1} km total route")}
                        }
                    }
                    if has_signer && !stops.is_empty() {
                        span { class: "px-2 py-0.5 rounded-full bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 font-medium",
                            "{visited_count}/{stops.len()} visited"
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-1.5",
                    if !stops.is_empty() {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent transition cursor-pointer",
                            onclick: handle_download_gpx,
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            "GPX"
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent transition cursor-pointer",
                            onclick: handle_download_geojson,
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            "GeoJSON"
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent transition cursor-pointer",
                            onclick: handle_copy_reel,
                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                            "Memory Reel"
                        }
                    }
                    if has_signer {
                        button {
                            r#type: "button",
                            class: if *show_companion.read() {
                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary/10 text-primary hover:bg-primary/15 transition cursor-pointer"
                            },
                            onclick: move |_| show_companion.toggle(),
                            LockIcon { class: "w-3.5 h-3.5".to_string() }
                            "Packing & Notes"
                        }
                    }
                }
            }

            // Encrypted Private Trip Companion Drawer
            if has_signer && *show_companion.read() {
                div { class: "rounded-2xl border border-primary/30 bg-card p-4 space-y-4",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2",
                            LockIcon { class: "w-4 h-4 text-primary".to_string() }
                            h3 { class: "text-sm font-bold text-foreground",
                                "Private Trip Packing & Notes"
                            }
                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary",
                                "Encrypted NIP-44 · Only You"
                            }
                        }
                        if scratchpad.is_read_only_future_schema() {
                            span { class: "text-xs text-amber-600 font-medium",
                                "Read-only: created by newer schema"
                            }
                        }
                    }

                    div { class: "grid md:grid-cols-2 gap-4",
                        // Packing checklist
                        div { class: "space-y-2.5",
                            p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Packing Checklist"
                            }
                            form {
                                class: "flex gap-1.5",
                                onsubmit: {
                                    let a_tag = board_a_tag.clone();
                                    move |e| {
                                        e.prevent_default();
                                        let text = new_pack_item.read().trim().to_string();
                                        if text.is_empty() {
                                            return;
                                        }
                                        new_pack_item.set(String::new());
                                        let a_tag_inner = a_tag.clone();
                                        spawn(async move {
                                            let _ = trip_companion_store::add_packing_item(
                                                &a_tag_inner,
                                                text,
                                            )
                                            .await;
                                        });
                                    }
                                },
                                input {
                                    class: "flex-1 px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                                    r#type: "text",
                                    placeholder: "Add item (passport, adapter, rain jacket…)",
                                    value: "{new_pack_item}",
                                    oninput: move |e| new_pack_item.set(e.value()),
                                }
                                button {
                                    r#type: "submit",
                                    disabled: !can_edit_scratchpad,
                                    class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    if scratchpad_hydrated { "Add" } else { "Syncing…" }
                                }
                            }
                            if scratchpad.packing.is_empty() {
                                p { class: "text-xs text-muted-foreground italic",
                                    "No packing items yet."
                                }
                            } else {
                                div { class: "space-y-1.5 max-h-48 overflow-y-auto scrollbar-styled",
                                    for item in scratchpad.packing.iter() {
                                        {
                                            let item_id = item.id.clone();
                                            let item_id_del = item.id.clone();
                                            let board_toggle = board_a_tag.clone();
                                            let board_del = board_a_tag.clone();
                                            let packed = item.packed;
                                            rsx! {
                                                div {
                                                    key: "{item.id}",
                                                    class: "flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg bg-muted/50 text-xs",
                                                    label { class: "flex items-center gap-2 cursor-pointer min-w-0 flex-1",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked: packed,
                                                            disabled: !can_edit_scratchpad,
                                                            onchange: move |_| {
                                                                let board_inner = board_toggle.clone();
                                                                let id_inner = item_id.clone();
                                                                spawn(async move {
                                                                    let _ = trip_companion_store::toggle_packing_item(
                                                                        &board_inner,
                                                                        &id_inner,
                                                                    )
                                                                    .await;
                                                                });
                                                            },
                                                        }
                                                        span {
                                                            class: if packed { "line-through text-muted-foreground truncate" } else { "text-foreground truncate" },
                                                            "{item.text}"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: !can_edit_scratchpad,
                                                        class: "p-1 rounded hover:bg-destructive/10 text-muted-foreground hover:text-destructive cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                                        title: "Remove item",
                                                        onclick: move |_| {
                                                            let board_inner = board_del.clone();
                                                            let id_inner = item_id_del.clone();
                                                            spawn(async move {
                                                                let _ = trip_companion_store::remove_packing_item(
                                                                    &board_inner,
                                                                    &id_inner,
                                                                )
                                                                .await;
                                                            });
                                                        },
                                                        TrashBinIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Private budget / confirmation notes
                        div { class: "space-y-2.5",
                            p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Private Notes & Budget"
                            }
                            textarea {
                                class: "w-full px-3 py-2 text-xs rounded-lg border border-border bg-background resize-none",
                                rows: "5",
                                placeholder: "Flight confirmation numbers, hotel codes, daily budget notes…",
                                value: "{notes_draft}",
                                oninput: move |e| notes_draft.set(e.value()),
                            }
                            div { class: "flex justify-end",
                                button {
                                    r#type: "button",
                                    disabled: *saving_pad.read() || !can_edit_scratchpad,
                                    class: "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: {
                                        let board_for_save = board_a_tag.clone();
                                        move |_| {
                                            let board_inner = board_for_save.clone();
                                            let draft_text = notes_draft.read().clone();
                                            saving_pad.set(true);
                                            spawn(async move {
                                                let res = trip_companion_store::update_trip_notes(
                                                    &board_inner,
                                                    draft_text,
                                                )
                                                .await;
                                                saving_pad.set(false);
                                                match res {
                                                    Ok(_) => toast.success(
                                                        "Saved encrypted notes".to_string(),
                                                        ToastOptions::new()
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    ),
                                                    Err(e) => toast.error(
                                                        "Save failed".to_string(),
                                                        ToastOptions::new()
                                                            .description(e)
                                                            .duration(Duration::from_secs(3))
                                                            .permanent(false),
                                                    ),
                                                }
                                            });
                                        }
                                    },
                                    if *saving_pad.read() {
                                        "Saving…"
                                    } else if !scratchpad_hydrated {
                                        "Syncing…"
                                    } else {
                                        "Save Notes"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Main Split: Map + Numbered Route Itinerary
            if stops.is_empty() {
                div { class: "rounded-2xl border border-dashed border-border p-8 text-center space-y-2 text-muted-foreground",
                    MapPinIcon { class: "w-8 h-8 mx-auto opacity-40".to_string() }
                    p { class: "text-sm font-medium text-foreground",
                        "No geo-tagged stops on this Trip Board yet"
                    }
                    p { class: "text-xs max-w-md mx-auto",
                        "Pin places from /places or attach coordinates to pins to unlock the live route map, corridor suggestions, and GPX exports."
                    }
                }
            } else {
                div { class: "grid lg:grid-cols-[1.15fr_1fr] gap-4",
                    // Interactive Map (only when `places` feature is enabled)
                    TripStopsMap {
                        stops: stops.clone(),
                        metadata_map: metadata_map.clone(),
                        on_inspect_pin,
                    }

                    // Numbered Route Itinerary
                    div { class: "rounded-2xl border border-border/80 bg-card p-3.5 space-y-2 max-h-[28rem] overflow-y-auto scrollbar-styled",
                        h3 { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground px-1",
                            "Route Itinerary"
                        }
                        for (idx, stop) in stops.iter().enumerate() {
                            {
                                let is_visited = scratchpad
                                    .visited_pins
                                    .iter()
                                    .any(|v| v == &stop.pin.d_tag);
                                let a_tag = board_a_tag.clone();
                                let pin_d = stop.pin.d_tag.clone();
                                let pin_for_inspect = stop.pin.clone();
                                let meta_for_inspect = metadata_map.get(&stop.pin.event_id).cloned();
                                rsx! {
                                    div {
                                        key: "stop-{stop.pin.event_id}",
                                        class: "flex items-start gap-2.5 p-2.5 rounded-xl border border-border/60 bg-background/70 hover:border-primary/40 transition",
                                        span { class: "w-6 h-6 rounded-full bg-primary text-primary-foreground text-xs font-bold flex items-center justify-center shrink-0 mt-0.5",
                                            "{idx + 1}"
                                        }
                                        div {
                                            class: "flex-1 min-w-0 cursor-pointer",
                                            onclick: move |_| {
                                                on_inspect_pin.call((
                                                    pin_for_inspect.clone(),
                                                    meta_for_inspect.clone(),
                                                ))
                                            },
                                            div { class: "flex items-center gap-1.5 flex-wrap",
                                                span {
                                                    class: if is_visited {
                                                        "text-sm font-semibold text-muted-foreground line-through truncate"
                                                    } else {
                                                        "text-sm font-semibold text-foreground truncate"
                                                    },
                                                    "{stop.title}"
                                                }
                                                if let Some(ref sec) = stop.section {
                                                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary",
                                                        "{sec}"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 text-[11px] text-muted-foreground mt-0.5",
                                                span { "{stop.point.lat:.4}, {stop.point.lon:.4}" }
                                                if let Some(hop) = stop.hop_km_from_prev {
                                                    span { "· +{hop:.1} km from stop {idx}" }
                                                }
                                            }
                                            if !stop.pin.content.trim().is_empty() {
                                                p { class: "text-xs text-muted-foreground line-clamp-2 mt-1",
                                                    "{stop.pin.content.trim()}"
                                                }
                                            }
                                        }
                                        if has_signer {
                                            button {
                                                r#type: "button",
                                                class: if is_visited {
                                                    "p-1.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 cursor-pointer shrink-0"
                                                } else {
                                                    "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer shrink-0"
                                                },
                                                title: if is_visited { "Mark unvisited" } else { "Mark visited (private)" },
                                                onclick: move |_| {
                                                    let a_inner = a_tag.clone();
                                                    let d_inner = pin_d.clone();
                                                    spawn(async move {
                                                        let _ = trip_companion_store::toggle_pin_visited(&a_inner, &d_inner).await;
                                                    });
                                                },
                                                CheckCircleIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Along-the-Route Corridor suggestions (when `places` feature enabled & >= 2 stops)
                RouteCorridorSuggestions {
                    route_points: route_points.clone(),
                    pinned_coords: pins
                        .iter()
                        .map(|p| p.d_tag.clone())
                        .collect(),
                }
            }
        }
    }
}

#[cfg(feature = "places")]
#[component]
fn TripStopsMap(
    stops: Vec<ResolvedStop>,
    metadata_map: HashMap<String, PinMetadata>,
    on_inspect_pin: EventHandler<(Pin, Option<PinMetadata>)>,
) -> Element {
    use crate::components::map::MapCanvas;
    use crate::platform::map::{MapHandle, MapJsEvent, MapPoint};

    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let first = stops
        .first()
        .map(|s| s.point)
        .unwrap_or_else(|| Point::new(0.0, 0.0).unwrap());

    let stops_for_effect = stops.clone();
    use_effect(use_reactive((&*ready.read(), &stops_for_effect), move |(is_ready, stops_list)| {
        if !is_ready {
            return;
        }
        let pts: Vec<MapPoint> = stops_list
            .iter()
            .enumerate()
            .map(|(i, s)| MapPoint {
                id: s.pin.event_id.clone(),
                name: format!("{}. {}", i + 1, s.title),
                point: s.point,
                highlight: i == 0,
            })
            .collect();
        handle.set_points("trip-route", &pts, "#2563eb");
        if pts.len() >= 2 {
            handle.fit_points(&pts);
        } else if let Some(only) = pts.first() {
            handle.set_pin(Some(only.point));
        }
    }));

    rsx! {
        div { class: "relative h-80 lg:h-[28rem] rounded-2xl overflow-hidden border border-border/80 isolate",
            MapCanvas {
                handle,
                center: first,
                zoom: 13,
                interactive: true,
                on_event: move |evt| match evt {
                    MapJsEvent::Ready { .. } => ready.set(true),
                    MapJsEvent::FeatureSelect { id, .. } => {
                        if let Some(stop) = stops.iter().find(|s| s.pin.event_id == id) {
                            let meta = metadata_map.get(&stop.pin.event_id).cloned();
                            on_inspect_pin.call((stop.pin.clone(), meta));
                        }
                    }
                    _ => {}
                },
            }
        }
    }
}

#[cfg(not(feature = "places"))]
#[component]
fn TripStopsMap(
    stops: Vec<ResolvedStop>,
    #[allow(unused_variables)] metadata_map: HashMap<String, PinMetadata>,
    #[allow(unused_variables)] on_inspect_pin: EventHandler<(Pin, Option<PinMetadata>)>,
) -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border/80 bg-muted/40 p-6 flex flex-col items-center justify-center text-center gap-2",
            CompassIcon { class: "w-7 h-7 text-primary/70".to_string() }
            p { class: "text-xs font-medium text-foreground",
                "{stops.len()} geo-referenced stops ready for GPX / GeoJSON export"
            }
        }
    }
}

#[cfg(feature = "places")]
#[component]
fn RouteCorridorSuggestions(route_points: Vec<Point>, pinned_coords: Vec<String>) -> Element {
    use nostrblue_protocol::places::point_to_segment_distance_km;
    if route_points.len() < 2 {
        return rsx! {};
    }
    let cached = crate::stores::places_store::PLACES.read();
    let mut nearby: Vec<(crate::services::places::Place, f64)> = cached
        .iter()
        .filter(|place| {
            let coord = place.coordinate();
            !coord.as_ref().is_some_and(|c| pinned_coords.contains(c))
        })
        .filter_map(|place| {
            let pt = place.point();
            let min_dist = route_points
                .windows(2)
                .map(|w| point_to_segment_distance_km(pt, w[0], w[1]))
                .fold(f64::INFINITY, f64::min);
            (min_dist <= 1.5).then(|| (place.clone(), min_dist))
        })
        .collect();
    nearby.sort_compact_by(|a, b| a.1.total_cmp(&b.1));
    nearby.truncate(6);

    if nearby.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-2xl border border-border/80 bg-card/60 p-3.5 space-y-2.5",
            div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                "Along Your Route (within 1.5 km)"
            }
            div { class: "flex gap-2.5 overflow-x-auto pb-1 scrollbar-none",
                for (place, dist_km) in nearby {
                    Link {
                        key: "corr-{place.id}",
                        to: nostrblue_events_places::routes::places::place_route(&place),
                        class: "w-48 shrink-0 rounded-xl border border-border/70 bg-background p-2.5 hover:border-primary/40 transition space-y-1",
                        p { class: "text-xs font-semibold text-foreground truncate", "{place.name}" }
                        p { class: "text-[11px] text-muted-foreground",
                            {format!("{:.1} km off route", dist_km)}
                        }
                    }
                }
            }
        }
    }
}

#[cfg(not(feature = "places"))]
#[component]
fn RouteCorridorSuggestions(
    #[allow(unused_variables)] route_points: Vec<Point>,
    #[allow(unused_variables)] pinned_coords: Vec<String>,
) -> Element {
    rsx! {}
}
