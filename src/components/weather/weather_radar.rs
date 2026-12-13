use dioxus::prelude::*;

use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::map::{self, MapInitConfig, TilePreset};
use crate::services::weather::rainviewer::{self, RainviewerMaps};

#[derive(Props, Clone, PartialEq)]
pub struct WeatherRadarProps {
    pub lat: f64,
    pub lon: f64,
}

#[component]
pub fn WeatherRadar(props: WeatherRadarProps) -> Element {
    let map_handle = map::use_leaflet_map(
        "radar-map",
        Some("const layers = window.leafletRadarLayers || new Map(); layers.delete(mapId);"),
    );
    let container_id = map_handle.container_id;
    let unmounted = map_handle.unmounted;
    let mut leaflet_loaded = use_signal(|| false);
    let mut map_initialized = use_signal(|| false);
    let mut radar_maps = use_signal(|| None::<RainviewerMaps>);
    let mut current_frame = use_signal(|| 0usize);
    let mut playing = use_signal(|| false);
    let mut loading_maps = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let anim_gen = use_stale_guard();

    let lat = props.lat;
    let lon = props.lon;

    use_effect(move || {
        if *leaflet_loaded.read() {
            return;
        }
        spawn(async move {
            let result = map::ensure_leaflet_loaded(false).await;
            if *unmounted.read() {
                return;
            }
            match result {
                Ok(()) => leaflet_loaded.set(true),
                Err(err_text) => error_msg.set(Some(err_text)),
            }
        });
    });

    use_effect(move || {
        if *loading_maps.read() || radar_maps.read().is_some() {
            return;
        }
        loading_maps.set(true);
        spawn(async move {
            let result = rainviewer::fetch_radar_maps().await;
            if *unmounted.read() {
                return;
            }
            match result {
                Ok(maps) => {
                    radar_maps.set(Some(maps));
                }
                Err(e) => {
                    log::error!("RainViewer fetch failed: {}", e);
                }
            }
            loading_maps.set(false);
        });
    });

    use_effect(move || {
        if !*leaflet_loaded.read() || radar_maps.read().is_none() || *map_initialized.read() {
            return;
        }
        let id = container_id.read().clone();
        let Some(maps) = radar_maps.read().clone() else {
            return;
        };
        let path = maps
            .radar
            .past
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_default();
        let radar_url = format!("{}{}/256/{{z}}/{{x}}/{{y}}/2/1_1.png", maps.host, path);
        spawn(async move {
            crate::platform::timer::sleep_ms(100).await;
            if *unmounted.read() {
                return;
            }
            let cfg = MapInitConfig {
                lat,
                lng: lon,
                zoom: 7,
                min_zoom: Some(2),
                max_zoom: Some(7),
                zoom_control: true,
                attribution_control: false,
                tile_preset: TilePreset::OpenStreetMapNoAttribution,
                dark_popups: false,
                enable_directions: false,
                viewport_key: None,
                seed_initial_viewport: false,
                extra_init_js: None,
            };
            if map::init_map(&id, &cfg).await.is_ok() {
                map::set_radar_tile_layer(&id, &radar_url, 0.65).await;
                map_initialized.set(true);
            }
        });
    });

    use_effect(move || {
        if !*playing.read() || !*map_initialized.read() {
            return;
        }
        let Some(maps) = radar_maps.read().clone() else {
            return;
        };
        let frames = maps.radar.past;
        if frames.is_empty() {
            return;
        }
        let this_gen = anim_gen.bump();
        let id = container_id.read().clone();
        let host = maps.host;
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(600).await;
                if *unmounted.read() || !*playing.read() || anim_gen.current() != this_gen {
                    break;
                }
                let next = (*current_frame.read() + 1) % frames.len();
                current_frame.set(next);
                let radar_url = format!("{}{}/256/{{z}}/{{x}}/{{y}}/2/1_1.png", host, frames[next].path);
                map::set_radar_tile_layer(&id, &radar_url, 0.65).await;
            }
        });
    });

    let maps = radar_maps.read().clone();
    let frame_count = maps
        .as_ref()
        .map(|m| m.radar.past.len())
        .unwrap_or(0);
    let frame_time = maps
        .as_ref()
        .and_then(|m| m.radar.past.get(*current_frame.read()))
        .map(|f| {
            let secs = f.time as i64;
            let utc: chrono::DateTime<chrono::Utc> = chrono::DateTime::from_timestamp(secs, 0)
                .unwrap_or_default();
            utc.format("%H:%M UTC").to_string()
        })
        .unwrap_or_default();

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4",
            div { class: "flex items-center gap-2 mb-3",
                crate::components::icons::DropletIcon { class: "w-5 h-5 text-muted-foreground".to_string() }
                span { class: "font-semibold", "Radar" }
                if frame_count > 0 {
                    span { class: "text-xs text-muted-foreground ml-auto",
                        if !frame_time.is_empty() {
                            "{frame_time}"
                        }
                        span { class: "ml-2 opacity-60",
                            "{*current_frame.read() + 1}/{frame_count}"
                        }
                    }
                }
            }

            div { class: "relative rounded-lg overflow-hidden isolate z-0",
                div {
                    id: "{container_id}",
                    class: "bg-muted",
                    style: "height: 400px; width: 100%;",
                }

                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "absolute inset-0 flex items-center justify-center bg-background/80",
                        div { class: "text-center p-4",
                            crate::components::icons::ExclamationCircleIcon { class: "w-12 h-12 mx-auto text-red-500 mb-2".to_string() }
                            p { class: "text-sm text-muted-foreground", "{err}" }
                        }
                    }
                } else if !*map_initialized.read() {
                    div { class: "absolute inset-0 flex items-center justify-center bg-background/80",
                        div { class: "flex flex-col items-center gap-2",
                            div { class: "w-8 h-8 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            span { class: "text-sm text-muted-foreground", "Loading radar..." }
                        }
                    }
                }
            }

            div { class: "flex items-center justify-between mt-3",
                div { class: "flex items-center gap-2",
                    if frame_count > 1 {
                        button {
                            class: if *playing.read() {
                                "p-2 rounded-lg bg-primary text-primary-foreground"
                            } else {
                                "p-2 rounded-lg bg-muted hover:bg-accent transition"
                            },
                            onclick: move |_| {
                                let next = !*playing.read();
                                playing.set(next);
                            },
                            if *playing.read() {
                                "Pause"
                            } else {
                                "Play"
                            }
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground",
                    "Radar data from "
                    a {
                        href: "https://www.rainviewer.com/",
                        target: "_blank",
                        class: "underline",
                        "RainViewer"
                    }
                }
            }
        }
    }
}
