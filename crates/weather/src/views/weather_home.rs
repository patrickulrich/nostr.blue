use dioxus::prelude::*;
use nostrblue_services_api::weather::types::WmoCode;
use nostrblue_ui::sheet::{Sheet, SheetContent, SheetSide, SheetTitle};
use nostrblue_ui::use_stale_guard;

use crate::components::*;
use crate::stores::location_store;
use crate::stores::weather_settings::{format_iso_clock, format_iso_hour, WEATHER_SETTINGS};
use crate::stores::weather_store;

#[component]
pub fn WeatherHome(
    radar: weather_radar::RadarSettings,
    #[props(default)] mobile_menu_trigger: Option<Element>,
    #[props(default)] on_select_day: Option<EventHandler<String>>,
    /// Optional contextual AI handoff receiving `(location_title, concise_excerpt, detailed_system_context)`.
    #[props(default)] on_ask_ai: Option<EventHandler<(String, String, String)>>,
) -> Element {
    let fetch_gen = use_stale_guard();
    let mut refetch_trigger = use_signal(|| 0u32);
    let mut show_picker = use_signal(|| false);
    let mut show_settings = use_signal(|| false);
    let expanded_alert = use_signal(|| None::<usize>);
    let mut show_search = use_signal(|| false);
    let mut swipe_start_x = use_signal(|| None::<f64>);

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
    let locations = location_store::LOCATIONS.read().clone();
    let selected_idx = *location_store::SELECTED_LOCATION_INDEX.read();
    let selected_loc = locations.get(selected_idx).cloned();
    let loc_name = selected_loc
        .as_ref()
        .map(|l| l.name.clone())
        .unwrap_or_else(|| "Weather".to_string());
    let is_gps = selected_loc.as_ref().is_some_and(|l| l.is_current_gps);
    let city_count = locations.len();

    rsx! {
        div {
            class: "min-h-dynamic-screen outline-hidden",
            tabindex: "0",
            onkeydown: move |evt: KeyboardEvent| {
                if city_count > 1 {
                    match evt.key() {
                        Key::ArrowLeft => location_store::step_location(-1),
                        Key::ArrowRight => location_store::step_location(1),
                        _ => {}
                    }
                }
            },
            // Unified 52px frosted mobile/desktop header
            div { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                div { class: "h-[52px] flex items-center justify-between px-3 sm:px-4 gap-2 max-w-5xl mx-auto",
                    div { class: "flex items-center gap-2 min-w-0",
                        if let Some(trigger) = mobile_menu_trigger {
                            {trigger}
                        }
                        button {
                            r#type: "button",
                            class: "flex items-center gap-1.5 hover:bg-accent rounded-xl px-2.5 py-1.5 transition min-w-0 cursor-pointer",
                            onclick: move |_| show_picker.set(true),
                            if is_gps {
                                nostrblue_icons::MapPinIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            }
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "{loc_name}" }
                            nostrblue_icons::ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        }
                    }

                    div { class: "flex items-center gap-0.5 shrink-0",
                        if let Some(ask_ai_cb) = on_ask_ai
                            && let Some(data_for_ai) = weather_store::get_current_weather()
                        {
                            {
                                let city_for_ai = loc_name.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        aria_label: "Ask AI about this forecast",
                                        title: "Ask AI about this forecast",
                                        class: "p-2 hover:bg-accent rounded-xl text-blue-500 hover:text-blue-600 transition cursor-pointer",
                                        onclick: move |_| {
                                            let settings = WEATHER_SETTINGS.peek();
                                            let now_s = nostrblue_platform::timestamp::now_secs();
                                            let summary = weather_store::natural_weather_summary(
                                                &data_for_ai,
                                                now_s,
                                                settings.temperature_unit,
                                                settings.time_format,
                                            );
                                            let unit_lbl = match settings.temperature_unit {
                                                nostrblue_services_api::weather::units::TemperatureUnit::Celsius => "°C",
                                                nostrblue_services_api::weather::units::TemperatureUnit::Fahrenheit => "°F",
                                            };
                                            let conv_temp = |c: f64| match settings.temperature_unit {
                                                nostrblue_services_api::weather::units::TemperatureUnit::Celsius => c,
                                                nostrblue_services_api::weather::units::TemperatureUnit::Fahrenheit => c * 9.0 / 5.0 + 32.0,
                                            };
                                            let cur = &data_for_ai.current;
                                            let mut ctx = format!(
                                                "Weather Forecast for {city_for_ai}\nSummary: {summary}\nCurrent: {:.0}{unit_lbl} (feels like {:.0}{unit_lbl}), {}, humidity {}%, wind {:.0} km/h, UV {:.1}\n",
                                                conv_temp(cur.temperature),
                                                conv_temp(cur.feels_like),
                                                cur.weather_code.description(),
                                                cur.relative_humidity,
                                                cur.wind_speed,
                                                cur.uv_index,
                                            );
                                            if let Some(aq_hour) = data_for_ai
                                                .air_quality
                                                .as_ref()
                                                .and_then(|aq| aq.hourly.first())
                                                && let Some(pm25) = aq_hour.pm2_5
                                            {
                                                ctx.push_str(&format!("Air quality: PM2.5 {:.1} µg/m³", pm25));
                                                if let Some(pm10) = aq_hour.pm10 {
                                                    ctx.push_str(&format!(", PM10 {:.1} µg/m³", pm10));
                                                }
                                                if let Some(o3) = aq_hour.ozone {
                                                    ctx.push_str(&format!(", Ozone {:.0} µg/m³", o3));
                                                }
                                                ctx.push('\n');
                                            }
                                            let t_idx = weather_store::today_index(&data_for_ai, now_s);
                                            let next_days: Vec<String> = data_for_ai
                                                .daily
                                                .get(t_idx..)
                                                .unwrap_or(&data_for_ai.daily)
                                                .iter()
                                                .take(3)
                                                .map(|d| {
                                                    format!(
                                                        "- {}: {} · High {:.0}{unit_lbl} / Low {:.0}{unit_lbl} · Rain {}%",
                                                        d.date,
                                                        d.weather_code.description(),
                                                        conv_temp(d.temperature_max),
                                                        conv_temp(d.temperature_min),
                                                        d.precipitation_probability_max
                                                    )
                                                })
                                                .collect();
                                            if !next_days.is_empty() {
                                                ctx.push_str("\n3-Day Outlook:\n");
                                                ctx.push_str(&next_days.join("\n"));
                                            }
                                            ask_ai_cb.call((city_for_ai.clone(), summary, ctx));
                                        },
                                        nostrblue_icons::SparklesIcon { class: "w-5 h-5".to_string() }
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Search locations",
                            title: "Add location",
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| show_search.set(true),
                            nostrblue_icons::SearchIcon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh weather",
                            title: "Refresh forecast",
                            disabled: loading,
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let next = *refetch_trigger.peek() + 1;
                                refetch_trigger.set(next);
                            },
                            nostrblue_icons::RefreshIcon {
                                class: if loading {
                                    "w-5 h-5 animate-spin".to_string()
                                } else {
                                    "w-5 h-5".to_string()
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Weather settings",
                            title: "Units & settings",
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| show_settings.set(true),
                            nostrblue_icons::SettingsIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
            }

            div {
                class: "p-4 space-y-4 max-w-5xl mx-auto",
                ontouchstart: move |evt| {
                    if let Some(touch) = evt.touches().first() {
                        swipe_start_x.set(Some(touch.client_coordinates().x));
                    }
                },
                ontouchend: move |evt| {
                    if let Some(start_x) = *swipe_start_x.peek()
                        && let Some(touch) = evt.touches_changed().first()
                    {
                        let dx = touch.client_coordinates().x - start_x;
                        if dx.abs() > 55.0 && city_count > 1 {
                            if dx < 0.0 {
                                location_store::step_location(1);
                            } else {
                                location_store::step_location(-1);
                            }
                        }
                    }
                    swipe_start_x.set(None);
                },

                // Multi-city pager indicator strip
                if city_count > 1 {
                    div { class: "flex items-center justify-center gap-2",
                        button {
                            r#type: "button",
                            aria_label: "Previous city",
                            class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| location_store::step_location(-1),
                            nostrblue_icons::ChevronLeftAltIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "flex items-center gap-1.5",
                            for (idx, loc) in locations.iter().enumerate() {
                                button {
                                    key: "{loc.id}",
                                    r#type: "button",
                                    aria_label: "Switch to {loc.name}",
                                    title: "{loc.name}",
                                    class: if idx == selected_idx {
                                        "w-5 h-1.5 rounded-full bg-primary transition-all cursor-pointer"
                                    } else {
                                        "w-1.5 h-1.5 rounded-full bg-muted-foreground/35 hover:bg-muted-foreground/70 transition-all cursor-pointer"
                                    },
                                    onclick: move |_| location_store::select_location(idx),
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Next city",
                            class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| location_store::step_location(1),
                            nostrblue_icons::ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                if locations.is_empty() {
                    { empty_state(show_search) }
                } else if loading && !weather_store::has_any_weather_data() {
                    { loading_skeleton() }
                } else if let Some(err) = &error {
                    {
                        let stale_data = weather_store::get_current_weather();
                        rsx! {
                            div { class: "p-3.5 bg-amber-500/10 border border-amber-500/30 text-amber-800 dark:text-amber-200 rounded-2xl flex items-center justify-between gap-3",
                                div { class: "flex items-center gap-2.5 text-sm min-w-0",
                                    nostrblue_icons::AlertTriangleIcon { class: "w-4 h-4 shrink-0 text-amber-500".to_string() }
                                    span { class: "truncate", "Forecast temporarily unavailable: {err}" }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1 rounded-full bg-amber-500/20 hover:bg-amber-500/30 text-xs font-semibold shrink-0 transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = *refetch_trigger.peek() + 1;
                                        refetch_trigger.set(next);
                                    },
                                    "Retry"
                                }
                            }
                            if let Some(data) = stale_data {
                                { weather_content(data, expanded_alert, radar.clone(), on_select_day) }
                            }
                        }
                    }
                } else if let Some(data) = weather_store::get_current_weather() {
                    { weather_content(data, expanded_alert, radar.clone(), on_select_day) }
                } else {
                    { loading_skeleton() }
                }
            }

            if *show_picker.read() {
                LocationPicker {
                    on_close: move |_| show_picker.set(false),
                    on_search: move |_| {
                        show_picker.set(false);
                        show_search.set(true);
                    },
                }
            }

            if *show_search.read() {
                crate::views::weather_search::WeatherSearchInline {
                    on_close: move |_| show_search.set(false),
                }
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
    radar: weather_radar::RadarSettings,
    on_select_day: Option<EventHandler<String>>,
) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let t_idx = weather_store::today_index(&data, now_secs);
    let today = data.daily.get(t_idx).cloned();
    let yesterday = weather_store::yesterday_day(&data, now_secs).cloned();
    let forecast_daily: Vec<_> = data.daily.get(t_idx..).unwrap_or(&data.daily).to_vec();

    let current_hourly = weather_store::upcoming_hourly(&data, now_secs, 48);
    let recent_pressure = weather_store::recent_pressure_series(&data, now_secs);
    let nowcast = weather_store::upcoming_nowcast(&data, now_secs);
    let summary = weather_store::natural_weather_summary(
        &data,
        now_secs,
        settings.temperature_unit,
        settings.time_format,
    );
    let local_clock = {
        let local_ts = now_secs as i64 + data.utc_offset_seconds as i64;
        chrono::DateTime::from_timestamp(local_ts, 0).map(|dt| {
            let iso = dt.format("%Y-%m-%dT%H:%M").to_string();
            format_iso_clock(&iso, settings.time_format)
        })
    };

    // Compute today's peak UV hour from upcoming hourly data
    let peak_uv = today.as_ref().and_then(|day| {
        let today_hours: Vec<_> = current_hourly
            .iter()
            .filter(|h| h.time.starts_with(&day.date))
            .collect();
        today_hours
            .into_iter()
            .max_by(|a, b| a.uv_index.total_cmp(&b.uv_index))
            .filter(|h| h.uv_index >= 2.0)
            .map(|h| (h.uv_index, format_iso_hour(&h.time, settings.time_format)))
    });

    rsx! {
        WeatherHeader {
            current: data.current.clone(),
            today: today.clone(),
            summary: Some(summary),
            local_clock,
        }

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

        PrecipitationNowcast { minutely: nowcast }

        HourlyTrendCard { hourly: current_hourly.clone() }

        DailyTrendCard {
            daily: forecast_daily,
            current_temp: Some(data.current.temperature),
            on_select_day,
        }

        div { class: "grid grid-cols-2 lg:grid-cols-3 gap-3",
            WindCard {
                speed: data.current.wind_speed,
                direction: data.current.wind_direction,
                gusts: data.current.wind_gusts,
            }
            UvCard {
                uv_index: data.current.uv_index,
                peak_uv,
            }
            HumidityCard {
                humidity: data.current.relative_humidity,
                dew_point: data.current.dew_point,
            }
            PressureCard {
                pressure: data.current.pressure,
                hourly_pressure: recent_pressure,
            }
            AirQualityCard { hourly: current_hourly }
            VisibilityCard {
                visibility: data.current.visibility,
                cloud_cover: Some(data.current.cloud_cover),
            }
            if let Some(today) = &today {
                PrecipitationCard {
                    sum: today.precipitation_sum,
                    probability: today.precipitation_probability_max,
                    rain: today.rain_sum,
                    snow: today.snowfall_sum,
                }
                SunMoonCard {
                    sunrise: today.sunrise.clone(),
                    sunset: today.sunset.clone(),
                    utc_offset_seconds: data.utc_offset_seconds,
                    daylight_duration_secs: Some(today.daylight_duration),
                    yesterday_daylight_secs: yesterday.map(|y| y.daylight_duration),
                }
            }
        }

        if let Some(loc) = location_store::get_selected() {
            for (loc, radar) in std::iter::once((loc, radar)) {
                WeatherRadar {
                    key: "{loc.id}",
                    lat: loc.lat,
                    lon: loc.lon,
                    settings: radar,
                    utc_offset_seconds: Some(data.utc_offset_seconds),
                }
            }
        }
    }
}

fn empty_state(mut show_search: Signal<bool>) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center text-center py-20 px-4",
            div { class: "mb-4",
                WeatherIllustration {
                    code: WmoCode::PartlyCloudy,
                    is_day: true,
                    size: 92,
                }
            }
            h2 { class: "nb-font-editorial text-2xl font-bold mb-2 text-foreground",
                "Check the sky anywhere"
            }
            p { class: "text-sm text-muted-foreground mb-6 max-w-sm",
                "Search for a city or enable GPS to see hourly trends, live precipitation nowcasts, radar, and air quality."
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-2 px-5 py-2.5 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                onclick: move |_| show_search.set(true),
                nostrblue_icons::SearchIcon { class: "w-4 h-4".to_string() }
                "Add a location"
            }
        }
    }
}

fn loading_skeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-4",
            div { class: "h-52 bg-muted rounded-3xl" }
            div { class: "h-36 bg-muted rounded-2xl" }
            div { class: "h-64 bg-muted rounded-2xl" }
            div { class: "grid grid-cols-2 lg:grid-cols-3 gap-3",
                for _ in 0..6 {
                    div { class: "h-44 bg-muted rounded-2xl" }
                }
            }
        }
    }
}

#[component]
fn WeatherSettingsSheet(open: Signal<bool>) -> Element {
    use crate::stores::weather_settings::*;
    use nostrblue_services_api::weather::units::*;

    let current = WEATHER_SETTINGS.read().clone();

    rsx! {
        Sheet {
            open: open(),
            on_open_change: move |next: bool| open.set(next),
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-6 max-w-lg mx-auto rounded-t-3xl max-h-[85vh] overflow-auto".to_string(),
                div { class: "flex flex-col gap-5",
                    div { class: "flex items-center justify-between",
                        SheetTitle { class: "text-lg font-bold tracking-tight", "Weather Settings" }
                        button {
                            r#type: "button",
                            aria_label: "Close settings",
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| open.set(false),
                            nostrblue_icons::XIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    // Temperature
                    div {
                        label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                            "Temperature"
                        }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [(TemperatureUnit::Fahrenheit, "°F"), (TemperatureUnit::Celsius, "°C")] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if unit == current.temperature_unit {
                                        "px-4 py-1.5 rounded-full text-sm font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-4 py-1.5 rounded-full text-sm bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut s = WEATHER_SETTINGS.peek().clone();
                                        s.temperature_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Wind speed
                    div {
                        label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                            "Wind Speed"
                        }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [
                                (WindSpeedUnit::Mph, "mph"),
                                (WindSpeedUnit::Kmh, "km/h"),
                                (WindSpeedUnit::Ms, "m/s"),
                                (WindSpeedUnit::Knots, "kn"),
                            ] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if unit == current.wind_speed_unit {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut s = WEATHER_SETTINGS.peek().clone();
                                        s.wind_speed_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Pressure
                    div {
                        label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                            "Pressure"
                        }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [
                                (PressureUnit::Inhg, "inHg"),
                                (PressureUnit::Hpa, "hPa"),
                                (PressureUnit::Mmhg, "mmHg"),
                            ] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if unit == current.pressure_unit {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut s = WEATHER_SETTINGS.peek().clone();
                                        s.pressure_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Precipitation
                    div {
                        label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                            "Precipitation"
                        }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [(PrecipitationUnit::Inch, "Inches (in)"), (PrecipitationUnit::Mm, "Millimeters (mm)")] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if unit == current.precipitation_unit {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut s = WEATHER_SETTINGS.peek().clone();
                                        s.precipitation_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Distance / Visibility
                    div {
                        label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                            "Distance & Visibility"
                        }
                        div { class: "flex gap-2 flex-wrap",
                            for (unit, label) in [(DistanceUnit::Miles, "Miles (mi)"), (DistanceUnit::Km, "Kilometers (km)")] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if unit == current.distance_unit {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut s = WEATHER_SETTINGS.peek().clone();
                                        s.distance_unit = unit;
                                        save_settings(&s);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Clock format & AQI scale side-by-side
                    div { class: "grid grid-cols-2 gap-4",
                        div {
                            label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                                "Time Format"
                            }
                            div { class: "flex gap-2",
                                for (fmt, label) in [(TimeFormat::H12, "12-hour"), (TimeFormat::H24, "24-hour")] {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if fmt == current.time_format {
                                            "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut s = WEATHER_SETTINGS.peek().clone();
                                            s.time_format = fmt;
                                            save_settings(&s);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                        div {
                            label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground block mb-2",
                                "AQI Scale"
                            }
                            div { class: "flex gap-2",
                                for (scale, label) in [(AqiScale::Us, "US EPA"), (AqiScale::European, "EU EAQI")] {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if scale == current.aqi_scale {
                                            "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs bg-muted text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut s = WEATHER_SETTINGS.peek().clone();
                                            s.aqi_scale = scale;
                                            save_settings(&s);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }

                    p { class: "text-[11px] text-muted-foreground pt-2 border-t border-border/60",
                        "Saved cities and unit preferences sync automatically across your devices when signed in. Live GPS coordinates always stay local."
                    }
                }
            }
        }
    }
}
