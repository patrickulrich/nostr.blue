use crate::stores::weather_settings::{format_clock_hm, TimeFormat, WEATHER_SETTINGS};
use dioxus::prelude::*;
use nostrblue_platform::map::{
    BasemapStyle, MapConfig, MapHandle, MapJsEvent, Point, RasterOverlaySpec,
};
use nostrblue_services_api::weather::radar;

#[derive(Clone, PartialEq)]
pub struct RadarSettings {
    pub style: BasemapStyle,
    pub dark: bool,
    pub server: String,
    pub expand: EventHandler<Point>,
}

/// Format a radar frame Unix timestamp into the location's (or local device's)
/// timezone honoring the user's 12h/24h weather time-format preference.
pub fn format_radar_frame_time(
    unix_secs: u64,
    utc_offset_seconds: Option<i32>,
    fmt: TimeFormat,
) -> String {
    if let Some(offset) = utc_offset_seconds {
        let local_secs = (unix_secs as i64).saturating_add(i64::from(offset));
        let secs_in_day = local_secs.rem_euclid(86_400) as u32;
        return format_clock_hm(secs_in_day / 3600, (secs_in_day % 3600) / 60, fmt);
    }
    if let Some(tz) = nostrblue_platform::timezone::local_iana_timezone()
        && let Some(parts) =
            nostrblue_platform::timezone::zoned_parts_from_utc(unix_secs as i64, tz)
    {
        return format_clock_hm(parts.hour, parts.minute, fmt);
    }
    format!("{:02}:{:02} UTC", unix_secs / 3600 % 24, unix_secs / 60 % 60)
}

#[component]
pub fn WeatherRadar(
    lat: f64,
    lon: f64,
    settings: RadarSettings,
    #[props(default)] utc_offset_seconds: Option<i32>,
) -> Element {
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let mut error = use_signal(String::new);
    let point = Point { lat, lon };
    let mut latest_point = use_signal(|| point);
    let mut applied_point = use_signal(|| point);
    let style = settings.style.clone();
    let dark = settings.dark;
    let mut applied_style = use_signal(|| (style.clone(), dark));

    let on_event = use_callback(move |ev| match ev {
        MapJsEvent::Ready { .. } => {
            error.set(String::new());
            ready.set(true);
            let cur = *latest_point.peek();
            applied_point.set(cur);
            handle.set_pin(Some(cur));
        }
        MapJsEvent::Error { message } => error.set(message),
        _ => {}
    });

    // Reactively re-center & re-pin when GPS or location coordinates change
    // without remounting the map canvas.
    use_effect(use_reactive((&lat, &lon), move |(new_lat, new_lon)| {
        let next = Point {
            lat: new_lat,
            lon: new_lon,
        };
        latest_point.set(next);
        if *ready.read() {
            let prev = *applied_point.peek();
            if (prev.lat - next.lat).abs() > 1e-6 || (prev.lon - next.lon).abs() > 1e-6 {
                applied_point.set(next);
                handle.set_view(next, 7);
                handle.set_pin(Some(next));
            }
        }
    }));

    // Reactively update basemap style / theme changes once the map is mounted.
    let style_for_fx = style.clone();
    use_effect(use_reactive((&style_for_fx, &dark), move |(next_style, next_dark)| {
        if *ready.read() {
            let prev = applied_style.peek().clone();
            if prev.0 != next_style || prev.1 != next_dark {
                applied_style.set((next_style.clone(), next_dark));
                match handle.set_basemap_style(&next_style, next_dark) {
                    Ok(()) => error.set(String::new()),
                    Err(e) => error.set(e),
                }
            }
        }
    }));

    use_drop(move || handle.destroy());
    rsx! {
        div { class: "rounded-xl overflow-hidden border border-border",
            div { class: "relative isolate h-72",
                div {
                    id: handle.id(),
                    class: "absolute inset-0 isolate",
                    role: "region",
                    aria_label: "Weather radar",
                    onmounted: move |_| {
                        let cfg = MapConfig {
                            center: *latest_point.peek(),
                            zoom: 7,
                            style: style.clone(),
                            interactive: true,
                        };
                        async move {
                            if let Err(e) = handle.listen(cfg, dark, on_event).await {
                                error.set(e)
                            }
                        }
                    },
                }
                button {
                    r#type: "button",
                    class: "absolute top-2 left-2 rounded-lg bg-background px-3 py-2 text-sm shadow cursor-pointer",
                    onclick: move |_| settings.expand.call(*latest_point.peek()),
                    "Expand in Maps ↗"
                }
            }
            if !error().is_empty() {
                p { role: "status", class: "text-xs text-destructive px-2 py-1", "{error}" }
            }
            if ready() {
                RadarControls {
                    handle,
                    point,
                    server: settings.server,
                    utc_offset_seconds,
                }
            }
        }
    }
}
#[component]
pub fn RadarControls(
    handle: MapHandle,
    point: Point,
    server: ReadSignal<String>,
    #[props(default)] utc_offset_seconds: Option<i32>,
) -> Element {
    let mut national = use_signal(|| {
        server.peek().trim().is_empty()
            && (24.0..=50.0).contains(&point.lat)
            && (-125.0..=-66.0).contains(&point.lon)
    });
    let mut last_server = use_signal(|| server.peek().clone());
    let mut playing = use_signal(|| false);
    let mut index = use_signal(|| usize::MAX);
    let mut error = use_signal(String::new);

    // React to live Map Settings changes to `radar_url` without fighting
    // explicit user switches in the provider `<select>`.
    use_effect(move || {
        let next_server = server.read().clone();
        if next_server != *last_server.peek() {
            last_server.set(next_server.clone());
            playing.set(false);
            index.set(usize::MAX);
            error.set(String::new());
            if !next_server.trim().is_empty() {
                national.set(false);
            }
        }
    });

    let mut frames = use_resource(move || {
        let is_us = national();
        let server_url = server.read().clone();
        async move {
            if is_us {
                Ok(radar::nexrad(nostrblue_platform::timestamp::now_secs()))
            } else {
                radar::global(&server_url).await
            }
        }
    });

    use_effect(move || {
        match &*frames.read() {
            Some(Ok(list)) if !list.is_empty() => {
                if list.len() <= 1 && *playing.peek() {
                    playing.set(false);
                }
                if let Some(frame) = list.get(index().min(list.len() - 1)) {
                    let spec = RasterOverlaySpec {
                        url: frame.url.clone(),
                        opacity: 0.65,
                        max_native_zoom: frame.max_zoom,
                        allow_private: frame.allow_private,
                    };
                    error.set(
                        handle
                            .set_raster_overlay("radar", &spec)
                            .err()
                            .unwrap_or_default(),
                    );
                }
            }
            Some(Ok(_)) | Some(Err(_)) => {
                if *playing.peek() {
                    playing.set(false);
                }
                error.set(String::new());
                handle.remove_layer("radar");
            }
            None => {
                error.set(String::new());
                handle.remove_layer("radar");
            }
        }
    });

    // A single cancellable playback task. Paused timelines never wake up.
    let mut task = use_signal(|| None::<dioxus::dioxus_core::Task>);
    use_effect(move || {
        if let Some(prev) = task.write().take() {
            prev.cancel()
        }
        if playing() {
            task.set(Some(spawn(async move {
                loop {
                    nostrblue_platform::timer::sleep_ms(900).await;
                    if let Some(Ok(list)) = &*frames.peek()
                        && list.len() > 1
                    {
                        let next = (*index.peek()).min(list.len() - 1) + 1;
                        index.set(next % list.len());
                    }
                }
            })));
        }
    });
    use_drop(move || {
        if let Ok(mut guard) = task.try_write()
            && let Some(prev) = guard.take()
        {
            prev.cancel();
        }
        handle.remove_layer("radar");
    });

    let custom = !server.read().trim().is_empty();
    let is_us = national();
    let time_fmt = WEATHER_SETTINGS.read().time_format;

    rsx! {
        div { class: "flex items-center gap-2 flex-wrap p-2 text-xs bg-background rounded-xl",
            select {
                aria_label: "Radar provider",
                class: "bg-secondary p-1 rounded",
                value: if is_us { "us" } else { "global" },
                onchange: move |e| {
                    playing.set(false);
                    index.set(usize::MAX);
                    error.set(String::new());
                    national.set(e.value() == "us");
                },
                option { value: "us", selected: is_us, "NEXRAD · NOAA/IEM" }
                option { value: "global", selected: !is_us,
                    if custom {
                        "LibreWXR"
                    } else {
                        "Global · RainViewer"
                    }
                }
            }
            match &*frames.read() {
                Some(Ok(list)) if !list.is_empty() => {
                    let i = index().min(list.len() - 1);
                    let t = list[i].time;
                    let label = format_radar_frame_time(t, utc_offset_seconds, time_fmt);
                    let single_frame = list.len() <= 1;
                    rsx! {
                        button {
                            r#type: "button",
                            disabled: single_frame,
                            class: "p-1 font-semibold disabled:opacity-40 disabled:cursor-not-allowed cursor-pointer",
                            onclick: move |_| playing.toggle(),
                            if playing() {
                                "Pause"
                            } else {
                                "Play"
                            }
                        }
                        input {
                            class: "w-24",
                            r#type: "range",
                            aria_label: "Radar time",
                            disabled: single_frame,
                            min: "0",
                            max: "{list.len().saturating_sub(1)}",
                            value: "{i}",
                            oninput: move |e| {
                                playing.set(false);
                                index.set(e.value().parse().unwrap_or_default())
                            },
                        }
                        span { class: "tabular-nums text-muted-foreground", "{label}" }
                    }
                }
                Some(Ok(_)) => rsx! {
                    p { class: "text-muted-foreground", "No radar frames available" }
                },
                Some(Err(e)) => rsx! {
                    div { class: "flex items-center gap-2",
                        p { class: "text-xs text-destructive", "{e}" }
                        button {
                            r#type: "button",
                            class: "px-2 py-0.5 rounded border border-border bg-card hover:bg-accent text-foreground font-medium cursor-pointer",
                            onclick: move |_| {
                                error.set(String::new());
                                frames.restart();
                            },
                            "Retry"
                        }
                    }
                },
                None => rsx! {
                    p { class: "text-muted-foreground", "Loading radar…" }
                },
            }
            if !error().is_empty() {
                p { role: "status", class: "text-xs text-destructive px-2 py-1", "{error}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_radar_frame_times_in_local_offset_12h_and_24h() {
        // 1970-01-01 18:30:00 UTC -> UTC-5 is 13:30 (1:30 PM); UTC+9 is 03:30 next day.
        let ts = 18 * 3600 + 30 * 60;
        assert_eq!(
            format_radar_frame_time(ts, Some(-5 * 3600), TimeFormat::H12),
            "1:30 PM"
        );
        assert_eq!(
            format_radar_frame_time(ts, Some(-5 * 3600), TimeFormat::H24),
            "13:30"
        );
        assert_eq!(
            format_radar_frame_time(ts, Some(9 * 3600), TimeFormat::H24),
            "03:30"
        );
        // Negative wraparound: 01:15 UTC at UTC-5 -> 20:15 previous day (8:15 PM).
        let early = 3600 + 15 * 60;
        assert_eq!(
            format_radar_frame_time(early, Some(-5 * 3600), TimeFormat::H12),
            "8:15 PM"
        );
    }
}
