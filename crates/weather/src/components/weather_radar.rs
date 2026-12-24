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
#[component]
pub fn WeatherRadar(lat: f64, lon: f64, settings: RadarSettings) -> Element {
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let mut error = use_signal(String::new);
    let point = Point { lat, lon };
    let on_event = use_callback(move |ev| match ev {
        MapJsEvent::Ready { .. } => {
            ready.set(true);
            handle.set_pin(Some(point))
        }
        MapJsEvent::Error { message } => error.set(message),
        _ => {}
    });
    let style = settings.style;
    let dark = settings.dark;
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
                            center: point,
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
                    class: "absolute top-2 left-2 rounded-lg bg-background px-3 py-2 text-sm shadow",
                    onclick: move |_| settings.expand.call(point),
                    "Expand in Maps ↗"
                }
            }
            if !error().is_empty() {
                p { role: "status", "{error}" }
            }
            if ready() {
                RadarControls { handle, point, server: settings.server }
            }
        }
    }
}
#[component]
pub fn RadarControls(handle: MapHandle, point: Point, server: String) -> Element {
    let mut national = use_signal(|| {
        server.is_empty()
            && (24.0..=50.0).contains(&point.lat)
            && (-125.0..=-66.0).contains(&point.lon)
    });
    let mut playing = use_signal(|| false);
    let mut index = use_signal(|| usize::MAX);
    let custom = !server.is_empty();
    let frames = use_resource(move || {
        let national = national();
        let server = server.clone();
        async move {
            if national {
                Ok(radar::nexrad(nostrblue_platform::timestamp::now_secs()))
            } else {
                radar::global(&server).await
            }
        }
    });
    let mut error = use_signal(String::new);
    use_effect(move || {
        if let Some(Ok(list)) = &*frames.read()
            && !list.is_empty()
            && let Some(frame) = list.get(index().min(list.len() - 1))
        {
            let spec = RasterOverlaySpec {
                url: frame.url.clone(),
                opacity: 0.65,
                max_native_zoom: frame.max_zoom,
            };
            error.set(
                handle
                    .set_raster_overlay("radar", &spec)
                    .err()
                    .unwrap_or_default(),
            );
        } else {
            handle.remove_layer("radar")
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
                        && !list.is_empty()
                    {
                        let next = (*index.peek()).min(list.len() - 1) + 1;
                        index.set(next % list.len());
                    }
                }
            })));
        }
    });
    use_drop(move || handle.remove_layer("radar"));
    rsx! {
        div { class: "flex items-center gap-2 flex-wrap p-2 text-xs bg-background rounded-xl",
            select {
                aria_label: "Radar provider",
                class: "bg-secondary p-1 rounded",
                value: if national() { "us" } else { "global" },
                onchange: move |e| {
                    playing.set(false);
                    index.set(usize::MAX);
                    national.set(e.value() == "us");
                },
                option { value: "us", "NEXRAD · NOAA/IEM" }
                option { value: "global",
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
                    let label = format!("{:02}:{:02} UTC", t / 3600 % 24, t / 60 % 60);
                    rsx! {
                        button { class: "p-1 font-semibold", onclick: move |_| playing.toggle(),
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
                            min: "0",
                            max: "{list.len()-1}",
                            value: "{i}",
                            oninput: move |e| {
                                playing.set(false);
                                index.set(e.value().parse().unwrap_or_default())
                            },
                        }
                        span { "{label}" }
                    }
                }
                Some(Ok(_)) => rsx! {
                    p { "No radar frames available" }
                },
                Some(Err(e)) => rsx! {
                    p { "{e}" }
                },
                None => rsx! {
                    p { "Loading radar…" }
                },
            }
            if !error().is_empty() {
                p { role: "status", "{error}" }
            }
        }
    }
}
