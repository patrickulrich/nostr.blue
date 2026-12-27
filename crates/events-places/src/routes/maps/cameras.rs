use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::{
    services::deflock::{self, BoundingBox},
    stores::{deflock_cache_db as db, deflock_store as store, nostr_client, publish_queue},
};
use nostr_sdk::prelude::{EventBuilder, Filter, Kind, SingleLetterTag, Tag};
use nostrblue_protocol::attestations::{self, AssertionRef, AttestationStatus};
use serde_json::json;

async fn load_area(view: MapViewport) -> Result<(), String> {
    let boxes = deflock::bboxes_for_center_radius(
        view.center.lat,
        view.center.lon,
        view.radius_km.clamp(20., 250.),
    );
    for b in boxes {
        if store::is_viewport_covered(&b) {
            continue;
        }
        let rows = deflock::fetch_cameras_in_bbox(b).await?;
        store::merge_cameras(rows.clone());
        store::record_bbox(b);
        if let Ok(cache) = db::get_or_open().await
            && cache.bulk_insert_cameras(&rows).await.is_ok()
        {
            let compact = store::FETCHED_BBOXES.peek().clone();
            if cache.clear_bboxes().await.is_ok() {
                for b in compact {
                    let _ = cache
                        .insert_bbox(&db::CachedBbox {
                            south: b.south,
                            north: b.north,
                            west: b.west,
                            east: b.east,
                        })
                        .await;
                }
            }
        }
    }
    Ok(())
}
#[component]
pub(super) fn CameraLayer(
    handle: MapHandle,
    viewport: Signal<Option<MapViewport>>,
    mirror: String,
) -> Element {
    let mut warmed = use_signal(|| false);
    let archive = mirror
        .split('?')
        .next()
        .is_some_and(|s| s.ends_with(".pmtiles"));
    let custom = !mirror.is_empty();
    let mut mirrored = use_signal(Vec::new);
    use_future(move || {
        let mirror = mirror.clone();
        async move {
            *store::LAST_ERROR.write() = None;
            if archive {
                *store::LAST_ERROR.write() = handle.set_camera_archive(&mirror).err();
            } else if custom {
                match deflock::mirror_cameras(&mirror).await {
                    Ok(rows) => mirrored.set(rows),
                    Err(e) => *store::LAST_ERROR.write() = Some(e),
                }
            } else if let Ok(cache) = db::get_or_open().await
                && let Ok(cameras) = cache.get_all_cameras().await
            {
                if let Some(view) = viewport.peek().as_ref() {
                    *store::VIEWPORT.write() = Some(view.center)
                }
                let count = cameras.len();
                store::merge_cameras(cameras);
                use crate::stores::deflock_store::CamerasStoreExt;
                if store::CAMERAS.resolve().data().peek().len() >= count {
                    for b in cache.get_all_bboxes().await.unwrap_or_default() {
                        store::record_bbox(BoundingBox {
                            south: b.south,
                            north: b.north,
                            west: b.west,
                            east: b.east,
                        });
                    }
                }
            }
            warmed.set(true);
        }
    });
    let mut pending = use_signal(|| None::<dioxus::dioxus_core::Task>);
    use_effect(move || {
        if custom || !warmed() {
            return;
        }
        let Some(view) = viewport() else { return };
        *store::VIEWPORT.write() = Some(view.center);
        if let Some(task) = pending.write().take() {
            task.cancel()
        }
        *store::CAMERAS_LOADING.write() = false;
        if view.zoom < 5. {
            return;
        }
        pending.set(Some(spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            *store::CAMERAS_LOADING.write() = true;
            *store::LAST_ERROR.write() = load_area(view).await.err();
            *store::CAMERAS_LOADING.write() = false;
        })));
    });
    let mut count = use_signal(|| 0usize);
    use_effect(move || {
        if archive {
            return;
        }
        let cameras = if custom {
            let filters = store::FILTERS.read();
            mirrored
                .read()
                .iter()
                .filter(|c| filters.matches(c))
                .cloned()
                .collect()
        } else {
            store::get_filtered_cameras()
        };
        count.set(cameras.len());
        let features=cameras.iter().map(|c|json!({"type":"Feature","geometry":{"type":"Point","coordinates":[c.lon,c.lat]},"properties":{
            "name":c.operator.as_deref().unwrap_or("ALPR camera"),"id":c.osm_id.to_string(),"lat":c.lat,"lon":c.lon,"direction":c.directions.first()
        }})).collect::<Vec<_>>();
        handle.upsert_geojson_layer(
            "deflock",
            &json!({"type":"FeatureCollection","features":features}),
            &GeoJsonLayerSpec {
                color: "#dc2626".into(),
                radius: 7,
                cluster_radius: Some(42),
                direction_property: Some("direction".into()),
            },
        );
    });
    use_drop(move || {
        handle.remove_layer("deflock");
        *store::CAMERAS_LOADING.write() = false;
    });
    rsx! {
        if !archive {
            details {
                summary { class: "cursor-pointer", "{count} cameras · Filters" }
                crate::components::deflock::filter_bar::DeflockFilterBar {}
            }
        }
        if !custom && viewport().is_some_and(|v| v.zoom < 5.) {
            span { "Zoom in for cameras" }
        }
        if *store::CAMERAS_LOADING.read() {
            span { "Loading cameras…" }
        }
        if let Some(e) = &*store::LAST_ERROR.read() {
            span { "{e}" }
        }
    }
}

#[component]
pub(super) fn CameraNotes(node: u64, point: Point) -> Element {
    let anchor = format!("osm:node:{node}");
    let mut q = MapQuery::layers(vec![MapLayer::Deflock]);
    q.0.osm = anchor.parse().ok();
    q.0.point = Some(point);
    q.0.label = Some("ALPR camera".into());
    let mut text = use_signal(String::new);
    let mut posting = use_signal(|| false);
    let mut error = use_signal(String::new);
    let fetch_anchor = anchor.clone();
    let mut notes = use_resource(move || {
        let note_filter = Filter::new()
            .kind(Kind::Custom(1111))
            .custom_tag(
                SingleLetterTag::from_char('I').unwrap(),
                fetch_anchor.clone(),
            )
            .limit(30);
        let att_filter = Filter::new()
            .kind(Kind::Custom(31871))
            .custom_tag(
                SingleLetterTag::from_char('i').unwrap(),
                fetch_anchor.clone(),
            )
            .limit(50);
        async move {
            nostr_client::fetch(vec![note_filter, att_filter], nostr_client::FetchProfile::Ui).await
        }
    });
    let mut send = move |status: Option<&'static str>| {
        let body = status
            .map(str::to_owned)
            .unwrap_or_else(|| text().trim().to_owned());
        if body.is_empty() || posting() {
            return;
        }
        let anchor = format!("osm:node:{node}");
        posting.set(true);
        spawn(async move {
            let result = publish_observation(anchor, body, status.is_some()).await;
            posting.set(false);
            match result {
                Ok(()) => {
                    text.set(String::new());
                    error.set("Queued for publishing".into());
                    notes.restart()
                }
                Err(e) => error.set(e),
            }
        });
    };
    let (active_count, removed_count, note_rows) = match &*notes.read() {
        Some(Ok(rows)) => {
            let mut latest_by_author = std::collections::HashMap::<String, (u64, String)>::new();
            let mut comments = Vec::new();
            for e in rows {
                if e.kind == Kind::Custom(31871) {
                    let pk = e.pubkey.to_hex();
                    let ts = e.created_at.as_secs();
                    latest_by_author
                        .entry(pk)
                        .and_modify(|cur| {
                            if ts > cur.0 {
                                *cur = (ts, e.content.clone());
                            }
                        })
                        .or_insert_with(|| (ts, e.content.clone()));
                } else if e.kind == Kind::Custom(1111) {
                    comments.push(e.clone());
                }
            }
            comments.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
            let active = latest_by_author
                .values()
                .filter(|(_, c)| c.eq_ignore_ascii_case("Still active"))
                .count();
            let removed = latest_by_author
                .values()
                .filter(|(_, c)| c.eq_ignore_ascii_case("Camera removed"))
                .count();
            (active, removed, comments)
        }
        _ => (0, 0, Vec::new()),
    };
    rsx! {
        a {
            class: "text-primary",
            href: "https://www.openstreetmap.org/node/{node}",
            target: "_blank",
            rel: "noopener noreferrer",
            "Inspect on OSM ↗"
        }
        crate::components::CopyButton {
            label: "Copy camera link",
            value: format!("https://nostr.blue/maps?{q}"),
        }
        if active_count > 0 || removed_count > 0 {
            div { class: "flex flex-wrap gap-2 text-xs",
                if active_count > 0 {
                    span { class: "px-2 py-0.5 rounded-full bg-red-500/15 text-red-600 dark:text-red-400 font-medium",
                        "Still active ({active_count})"
                    }
                }
                if removed_count > 0 {
                    span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-medium",
                        "Camera removed ({removed_count})"
                    }
                }
            }
        }
        details {
            summary { class: "cursor-pointer", "Camera notes & status" }
            for e in note_rows {
                {
                    let pk = e.pubkey.to_hex();
                    let author = crate::stores::profiles::get_profile(&pk)
                        .and_then(|p| crate::stores::profiles::display_name_or_name(&p))
                        .unwrap_or_else(|| crate::utils::truncate_pubkey(&pk));
                    let ago = crate::utils::format_relative_time_or(
                        e.created_at.as_secs() * 1000,
                        "",
                    );
                    rsx! {
                        div { key: "{e.id}", class: "text-sm break-words border-b border-border py-1.5 space-y-0.5",
                            div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                Link {
                                    class: "text-primary hover:underline",
                                    to: crate::route_paths::profile(&pk),
                                    "{author}"
                                }
                                span { "{ago}" }
                            }
                            p { "{e.content}" }
                        }
                    }
                }
            }
            input {
                class: "border rounded-lg w-full p-2 bg-background",
                placeholder: "Public Nostr note",
                value: text,
                oninput: move |e| text.set(e.value()),
            }
            button {
                class: BUTTON,
                disabled: posting(),
                onclick: move |_| send(None),
                "Post note"
            }
            for status in ["Still active", "Camera removed"] {
                button {
                    class: BUTTON,
                    disabled: posting(),
                    onclick: move |_| send(Some(status)),
                    "Attest · {status}"
                }
            }
            p { role: "status", "{error}" }
        }
    }
}
async fn publish_observation(anchor: String, body: String, attest: bool) -> Result<(), String> {
    use publish_queue::types::QueueEventType;
    let builder = EventBuilder::new(Kind::Custom(1111), body.clone()).tags([
        Tag::custom("I", [anchor.as_str()]),
        Tag::custom("K", ["osm"]),
        Tag::custom("i", [anchor.as_str()]),
        Tag::custom("k", ["osm"]),
    ]);
    let note = publish_queue::enqueue_builder(builder, QueueEventType::Other("camera note".into()))
        .await?;
    if attest {
        let builder = attestations::build_attestation_builder(
            &anchor,
            &AssertionRef::EventId(note.id.to_hex()),
            None,
            AttestationStatus::Valid,
            None,
            None,
            None,
            None,
            &body,
        )
        .tags([
            Tag::custom("i", [anchor.as_str()]),
            Tag::custom("k", ["osm"]),
        ]);
        publish_queue::enqueue_builder(builder, QueueEventType::Other("camera status".into()))
            .await?;
    }
    Ok(())
}
