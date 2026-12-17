use dioxus::prelude::*;

use crate::components::*;
use crate::stores::location_store;
use crate::stores::weather_store;
use nostrblue_ui::use_stale_guard;
use nostrblue_ui::sheet::{Sheet, SheetContent, SheetSide, SheetTitle};

#[component]
pub fn WeatherHome(radar:weather_radar::RadarSettings) -> Element {
    let fetch_gen = use_stale_guard();
    let mut refetch_trigger = use_signal(|| 0u32);
    let mut show_picker = use_signal(|| false);
    let mut show_settings = use_signal(|| false);
    let expanded_alert = use_signal(|| None::<usize>);
    let mut show_search = use_signal(|| false);

    use_hook(|| {});

    use_effect(move || {
        let _ = refetch_trigger.read();
        let loc = location_store::get_selected();
        if loc.is_none() {
            return;
        }

        let generation = fetch_gen.bump();
        spawn(async move {
            let result = weather_store::fetch_weather_for_current_location().await;
            if fetch_gen.current() != generation {
                return;
            }
            if let Err(e) = result {
                log::error!("Weather fetch failed: {}", e);
            }
        });
    });

    let loading = *weather_store::WEATHER_LOADING.read();
    let error = weather_store::WEATHER_ERROR.read().clone();
    let locations = location_store::LOCATIONS.read();
    let selected_idx = *location_store::SELECTED_LOCATION_INDEX.read();
    let loc_name = locations
        .get(selected_idx)
        .map(|l| l.name.clone())
        .unwrap_or_else(|| "Weather".to_string());
    drop(locations);

    rsx! {
        div { class: "min-h-screen pb-20",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "flex items-center justify-between px-4 py-3",
                    button {
                        class: "flex items-center gap-2 hover:bg-accent rounded-lg px-2 py-1 transition",
                        onclick: move |_| show_picker.set(true),
                        h2 { class: "text-xl font-bold", "{loc_name}" }
                        span { class: "text-muted-foreground text-sm", "\u{25BE}" }
                    }
                    div { class: "flex items-center gap-1",
                        button {
                            class: "p-2 hover:bg-accent rounded-lg transition",
                            onclick: move |_| show_settings.set(true),
                            nostrblue_icons::SettingsIcon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            class: "p-2 hover:bg-accent rounded-lg transition",
                            onclick: move |_| {
                                let next = *refetch_trigger.peek() + 1;
                                refetch_trigger.set(next);
                            },
                            nostrblue_icons::CompassIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
            }

            div { class: "p-4 space-y-4 max-w-4xl mx-auto",
                if location_store::LOCATIONS.read().is_empty() {
                    { empty_state(show_search) }
                } else if loading && weather_store::WEATHER_DATA.read().is_empty() {
                    { loading_skeleton() }
                } else if let Some(err) = &error {
                    {
                        let stale_data = weather_store::get_current_weather();
                        rsx! {
                            div { class: "p-3 bg-yellow-100 dark:bg-yellow-900/30 text-yellow-800 dark:text-yellow-200 rounded-lg mb-4",
                                p { class: "text-sm", "Weather data temporarily unavailable: {err}" }
                                button {
                                    class: "text-sm underline mt-1",
                                    onclick: move |_| {
                                        let next = *refetch_trigger.peek() + 1;
                                        refetch_trigger.set(next);
                                    },
                                    "Retry"
                                }
                            }
                            if let Some(data) = stale_data {
                                { weather_content(data, expanded_alert, refetch_trigger,radar.clone()) }
                            }
                        }
                    }
                } else if let Some(data) = weather_store::get_current_weather() {
                    { weather_content(data, expanded_alert, refetch_trigger,radar.clone()) }
                } else {
                    { loading_skeleton() }
                }
            }

            if *show_picker.read() {
                { rsx! {
                    LocationPicker {
                        on_close: move |_| show_picker.set(false),
                        on_search: move |_| {
                            show_picker.set(false);
                            show_search.set(true);
                        },
                    }
                } }
            }

            if *show_search.read() {
                { rsx! {
                    crate::views::weather_search::WeatherSearchInline {
                        on_close: move |_| show_search.set(false),
                    }
                } }
            }

            if *show_settings.read() {
                WeatherSettingsSheet { open: show_settings }
            }
        }
    }
}

fn weather_content(
    data: nostrblue_services_api::weather::WeatherData,
    mut expanded_alert: Signal<Option<usize>>,
    _refetch_trigger: Signal<u32>,radar:weather_radar::RadarSettings,
) -> Element {
    let today = data.daily.first().cloned();
    let current_hourly: Vec<nostrblue_services_api::weather::HourlyForecast> = {
        let offset = data.utc_offset_seconds as i64;
        let cutoff_utc = nostrblue_platform::timestamp::now_secs() as i64 - 3600;
        data.hourly
            .iter()
            .filter(|h| {
                chrono::NaiveDateTime::parse_from_str(&h.time, "%Y-%m-%dT%H:%M")
                    .ok()
                    .map(|ndt| ndt.and_utc().timestamp() + offset)
                    .unwrap_or(i64::MIN) > cutoff_utc
            })
            .take(48)
            .cloned()
            .collect()
    };

    let hourly_for_pressure: Vec<f64> = current_hourly.iter().map(|h| h.pressure).collect();

    rsx! {
        WeatherHeader { current: data.current.clone(), today: today.clone() }

        if !data.alerts.is_empty() {
            AlertBanner {
                alerts: data.alerts.clone(),
                on_expand: move |i: usize| {
                    expanded_alert.set(Some(i));
                },
            }
        }

        if let Some(alert) = expanded_alert.read().and_then(|idx| data.alerts.get(idx)) {
            ExpandedAlert {
                alert: alert.clone(),
                on_close: move |_| expanded_alert.set(None),
            }
        }

        if let Some(loc) = location_store::get_selected() {
            WeatherRadar {key:"{loc.id}-{radar.dark}",lat: loc.lat, lon: loc.lon,settings:radar }
        }

        DailyTrendCard { daily: data.daily.clone() }
        HourlyTrendCard { hourly: data.hourly.clone(), utc_offset_seconds: data.utc_offset_seconds }

        div { class: "grid grid-cols-2 gap-3",
            WindCard { speed: data.current.wind_speed, direction: data.current.wind_direction, gusts: data.current.wind_gusts }
            AirQualityCard { hourly: current_hourly.clone() }
            UvCard { uv_index: data.current.uv_index }
            HumidityCard { humidity: data.current.relative_humidity, dew_point: data.current.dew_point }
            PressureCard { pressure: data.current.pressure, hourly_pressure: hourly_for_pressure }
            VisibilityCard { visibility: data.current.visibility }

            if let Some(today) = &today {
                PrecipitationCard { sum: today.precipitation_sum, probability: today.precipitation_probability_max, rain: today.rain_sum, snow: today.snowfall_sum }
                SunMoonCard { sunrise: today.sunrise.clone(), sunset: today.sunset.clone(), utc_offset_seconds: data.utc_offset_seconds }
            }
        }
    }
}

fn empty_state(mut show_search: Signal<bool>) -> Element {
    rsx! {
        div { class: "text-center py-20",
            div { class: "text-6xl mb-4", "\u{1F326}\u{FE0F}" }
            h2 { class: "text-xl font-semibold mb-2", "Add a location" }
            p { class: "text-muted-foreground mb-6", "Search for a city or use your current location" }
            button {
                class: "px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                onclick: move |_| show_search.set(true),
                "Search locations"
            }
        }
    }
}

fn loading_skeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-4",
            div { class: "h-48 bg-muted rounded-2xl" }
            div { class: "h-64 bg-muted rounded-2xl" }
            div { class: "h-48 bg-muted rounded-2xl" }
            div { class: "grid grid-cols-2 gap-3",
                for _ in 0..6 {
                    div { class: "aspect-square bg-muted rounded-2xl" }
                }
            }
        }
    }
}

#[component]
fn WeatherSettingsSheet(open: Signal<bool>) -> Element {
    use crate::stores::weather_settings::*;
    use nostrblue_services_api::weather::units::*;

    let mut temp_unit = use_signal(|| WEATHER_SETTINGS.read().temperature_unit);
    let mut wind_unit = use_signal(|| WEATHER_SETTINGS.read().wind_speed_unit);
    let mut pressure_unit = use_signal(|| WEATHER_SETTINGS.read().pressure_unit);

    rsx! {
        Sheet {
            open: open(),
            on_open_change: move |next: bool| open.set(next),
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-6 max-w-lg mx-auto".to_string(),
                div { class: "flex flex-col",
                div { class: "flex items-center justify-between mb-6",
                    SheetTitle { class: "text-lg font-semibold", "Weather Settings" }
                    button {
                        class: "p-2 hover:bg-accent rounded-lg",
                        onclick: move |_| open.set(false),
                        "\u{2715}"
                    }
                }
                div { class: "space-y-4",
                    div {
                        label { class: "text-sm font-medium block mb-2", "Temperature" }
                        div { class: "flex gap-2",
                            for (unit, label) in [(TemperatureUnit::Celsius, "\u{00B0}C"), (TemperatureUnit::Fahrenheit, "\u{00B0}F")] {
                                button {
                                    key: "{label}",
                                    class: if unit == temp_unit() { "px-4 py-1.5 rounded-full text-sm bg-primary text-primary-foreground" } else { "px-4 py-1.5 rounded-full text-sm bg-muted text-muted-foreground hover:bg-accent" },
                                    onclick: move |_| {
                                        temp_unit.set(unit);
                                        let mut s = WEATHER_SETTINGS.read().clone();
                                        s.temperature_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }
                    div {
                        label { class: "text-sm font-medium block mb-2", "Wind Speed" }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [(WindSpeedUnit::Ms, "m/s"), (WindSpeedUnit::Kmh, "km/h"), (WindSpeedUnit::Mph, "mph"), (WindSpeedUnit::Knots, "kn")] {
                                button {
                                    key: "{label}",
                                    class: if unit == wind_unit() { "px-3 py-1.5 rounded-full text-xs bg-primary text-primary-foreground" } else { "px-3 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent" },
                                    onclick: move |_| {
                                        wind_unit.set(unit);
                                        let mut s = WEATHER_SETTINGS.read().clone();
                                        s.wind_speed_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }
                    div {
                        label { class: "text-sm font-medium block mb-2", "Pressure" }
                        div { class: "flex gap-2",
                            for (unit, label) in [(PressureUnit::Hpa, "hPa"), (PressureUnit::Mmhg, "mmHg"), (PressureUnit::Inhg, "inHg")] {
                                button {
                                    key: "{label}",
                                    class: if unit == pressure_unit() { "px-3 py-1.5 rounded-full text-xs bg-primary text-primary-foreground" } else { "px-3 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent" },
                                    onclick: move |_| {
                                        pressure_unit.set(unit);
                                        let mut s = WEATHER_SETTINGS.read().clone();
                                        s.pressure_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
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
