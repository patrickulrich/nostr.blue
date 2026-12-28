//! Weather vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `nostrblue_weather` code, stores, and RSX templates live behind
//! `WEATHER_LOADER` so first-visit `main.wasm` pays zero bytes for the Weather
//! vertical until the user navigates to `/weather*` or opens Radar on `/maps`.

use std::sync::Once;

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;
use crate::define_vertical_loader;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::{
    map_store::MapLayer,
    settings_store::{AppSettingsStoreExt, SETTINGS},
};

#[derive(Clone, PartialEq)]
pub enum WeatherChunkArgs {
    Home,
    Detail {
        date: String,
    },
    Search,
    RadarControls {
        handle: nostrblue_platform::map::MapHandle,
        center: nostrblue_protocol::places::Point,
        server: String,
    },
}

static WEATHER_INIT: Once = Once::new();

fn ensure_weather_chunk_initialized() {
    WEATHER_INIT.call_once(|| {
        nostrblue_weather::stores::location_store::init_from_cache();
        nostrblue_weather::stores::weather_store::init_from_cache();
        nostrblue_weather::stores::weather_settings::init_settings();
        nostrblue_weather::register_prefs_change_hook(
            nostrblue_core::lifecycle::notify_main_prefs_changed,
        );
        nostrblue_core::lifecycle::register_vertical_prefs_adapter(
            "weather",
            nostrblue_core::lifecycle::VerticalPrefsAdapter {
                apply_json: |val| {
                    if let Ok(prefs) = serde_json::from_value(val) {
                        nostrblue_weather::apply_synced_prefs(prefs);
                    }
                },
                snapshot_json: || {
                    serde_json::to_value(nostrblue_weather::snapshot_syncable_prefs()).ok()
                },
            },
        );
        nostrblue_core::lifecycle::register_vertical_signal_reset_hook(
            nostrblue_weather::reset_account_state,
        );
    });
}

#[cfg(test)]
pub(crate) fn ensure_weather_chunk_initialized_for_test() {
    ensure_weather_chunk_initialized();
}

#[component]
fn WeatherChunkRoot(args: WeatherChunkArgs) -> Element {
    ensure_weather_chunk_initialized();
    match args {
        WeatherChunkArgs::Home => rsx! { WeatherHomeInner {} },
        WeatherChunkArgs::Detail { date } => rsx! { WeatherDetailInner { date } },
        WeatherChunkArgs::Search => rsx! { WeatherSearchInner {} },
        WeatherChunkArgs::RadarControls {
            handle,
            center,
            server,
        } => rsx! {
            WeatherRadarControlsInner { handle, center, server }
        },
    }
}

#[component]
fn WeatherHomeInner() -> Element {
    let prefs = SETTINGS.resolve().maps().read().clone();
    let nav = navigator();
    let radar = nostrblue_weather::components::weather_radar::RadarSettings {
        style: prefs.basemap,
        dark: crate::stores::theme_store::is_dark_mode(),
        server: prefs.radar_url,
        expand: use_callback(move |p| {
            let mut query = crate::routes::MapQuery::layers(vec![MapLayer::Radar]);
            query.0.point = Some(p);
            query.0.z = Some(7);
            nav.push(Route::Maps { query });
        }),
    };
    let on_select_day = use_callback(move |date: String| {
        nav.push(Route::WeatherDetail { date });
    });
    #[cfg(feature = "ai_chat")]
    let on_ask_ai = Some(use_callback(
        move |(city, excerpt, system_context): (String, String, String)| {
            crate::stores::ai_chat_seed_store::open_quick_ai(
                crate::stores::ai_chat_seed_store::AiContextPayload {
                    kind: crate::stores::ai_chat_seed_store::AiContextKind::Weather,
                    title: format!("Weather in {city}"),
                    subtitle: Some("Live Open-Meteo Forecast".to_string()),
                    excerpt,
                    system_context,
                    source_route: Some(Route::WeatherHome {}),
                    suggested_prompts: vec![
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "What to wear",
                            "Based on this forecast, what should I wear and bring today?",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Outdoor plans",
                            "What are the best windows for outdoor activities over the next 24–48 hours?",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Weather & air risks",
                            "Highlight any rain, wind, UV, or air quality precautions I should watch for.",
                        ),
                    ],
                    auto_prompt: None,
                },
            );
        },
    ));
    #[cfg(not(feature = "ai_chat"))]
    let on_ask_ai: Option<EventHandler<(String, String, String)>> = None;
    rsx! {
        nostrblue_weather::WeatherHome {
            radar,
            mobile_menu_trigger: Some(rsx! { MobileMenuAvatarTrigger {} }),
            on_select_day: Some(on_select_day),
            on_ask_ai,
        }
    }
}

#[component]
fn WeatherDetailInner(date: String) -> Element {
    let nav = navigator();
    let on_back = use_callback(move |_: ()| {
        if nav.can_go_back() {
            nav.go_back();
        } else {
            let _ = nav.replace(Route::WeatherHome {});
        }
    });
    let on_select_day = use_callback(move |next_date: String| {
        let _ = nav.replace(Route::WeatherDetail { date: next_date });
    });
    rsx! {
        nostrblue_weather::WeatherDetail {
            date,
            on_back: Some(on_back),
            on_select_day: Some(on_select_day),
        }
    }
}

#[component]
fn WeatherSearchInner() -> Element {
    let nav = navigator();
    rsx! {
        nostrblue_weather::views::WeatherSearchView {
            on_navigate_home: move |_| {
                nav.push(Route::WeatherHome {});
            },
        }
    }
}

#[component]
fn WeatherRadarControlsInner(
    handle: nostrblue_platform::map::MapHandle,
    center: nostrblue_protocol::places::Point,
    server: String,
) -> Element {
    let nav = use_navigator();
    rsx! {
        nostrblue_weather::components::weather_radar::RadarControls {
            handle,
            point: center,
            server,
        }
        button {
            class: "text-xs text-primary px-3 pb-2",
            onclick: move |_| {
                use nostrblue_weather::stores::location_store::*;
                let nostrblue_protocol::places::Point { lat, lon } = center;
                add_location(SavedLocation {
                    id: format!("map-{lat}-{lon}"),
                    name: format!("{lat:.3}, {lon:.3}"),
                    lat,
                    lon,
                    timezone: None,
                    country: None,
                    admin1: None,
                    is_current_gps: false,
                });
                let idx = LOCATIONS
                    .peek()
                    .iter()
                    .position(|l| (l.lat - lat).abs() < 0.01 && (l.lon - lon).abs() < 0.01);
                if let Some(idx) = idx {
                    select_location(idx)
                }
                nav.push(Route::WeatherHome {});
            },
            "Forecast at map center ↗"
        }
    }
}

fn render_weather_chunk(args: WeatherChunkArgs) -> Element {
    rsx! { WeatherChunkRoot { args } }
}

define_vertical_loader!(
    pub static WEATHER_LOADER: WeatherChunkArgs,
    module = "weather",
    entry = render_weather_chunk
);

#[component]
pub fn WeatherHome() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WEATHER_LOADER,
            args: WeatherChunkArgs::Home,
            label: "Weather".to_string(),
        }
    }
}

#[component]
pub fn WeatherDetail(date: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WEATHER_LOADER,
            args: WeatherChunkArgs::Detail { date },
            label: "Weather".to_string(),
        }
    }
}

#[component]
pub fn WeatherSearch() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WEATHER_LOADER,
            args: WeatherChunkArgs::Search,
            label: "Weather".to_string(),
        }
    }
}

#[component]
pub fn WeatherRadarControlsLazy(
    handle: nostrblue_platform::map::MapHandle,
    center: nostrblue_protocol::places::Point,
    server: String,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WEATHER_LOADER,
            args: WeatherChunkArgs::RadarControls {
                handle,
                center,
                server,
            },
            label: "Weather Radar".to_string(),
            compact: true,
        }
    }
}
