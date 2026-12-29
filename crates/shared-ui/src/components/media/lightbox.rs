use super::GalleryIndicator;
use crate::stores::media;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::core::use_drop;
#[cfg(feature = "web")]
use crate::platform::dom::EventListener;

// Viewport size + readiness are intentionally `GlobalSignal`s (not
// component-local `use_signal`): the lightbox is unmounted/remounted when the
// gallery routes between items, and global state survives those cycles so the
// measured viewport isn't lost (re-measuring on every mount causes a flash).
static VIEWPORT_SIZE: GlobalSignal<(f64, f64)> = Signal::global(|| (1200.0, 800.0));
static VIEWPORT_KNOWN: GlobalSignal<bool> = Signal::global(|| false);

fn clamp_zoom(zoom: f64) -> f64 {
    zoom.clamp(0.5, 5.0)
}

fn clamp_pan_component(value: f64, zoom: f64, displayed_extent: f64, viewport_extent: f64) -> f64 {
    if zoom <= 1.0 {
        0.0
    } else {
        let max_offset = ((displayed_extent * zoom - viewport_extent) * 0.5).max(0.0);
        value.clamp(-max_offset, max_offset)
    }
}

fn contain_fit_extent(intrinsic: (f64, f64), viewport: (f64, f64)) -> (f64, f64) {
    let (intrinsic_w, intrinsic_h) = intrinsic;
    let (viewport_w, viewport_h) = viewport;
    if intrinsic_w <= 0.0 || intrinsic_h <= 0.0 || viewport_w <= 0.0 || viewport_h <= 0.0 {
        return viewport;
    }

    let scale = (viewport_w / intrinsic_w)
        .min(viewport_h / intrinsic_h)
        .min(1.0);
    (intrinsic_w * scale, intrinsic_h * scale)
}

fn clamp_pan(x: f64, y: f64, zoom: f64, intrinsic: (f64, f64), viewport: (f64, f64)) -> (f64, f64) {
    let displayed = contain_fit_extent(intrinsic, viewport);
    (
        clamp_pan_component(x, zoom, displayed.0, viewport.0),
        clamp_pan_component(y, zoom, displayed.1, viewport.1),
    )
}

fn distance_between(a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    (dx * dx + dy * dy).sqrt()
}

fn normalized_alt_text(alt: Option<&str>, index: usize) -> String {
    alt.map(str::trim)
        .filter(|alt| !alt.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Image {}", index + 1))
}

#[cfg(feature = "web")]
fn update_image_intrinsic_size(
    element: &web_sys::HtmlElement,
    mut image_intrinsic_size: Signal<(f64, f64)>,
) {
    let natural_width = js_sys::Reflect::get(
        element.as_ref(),
        &wasm_bindgen::JsValue::from_str("naturalWidth"),
    )
    .ok()
    .and_then(|value| value.as_f64())
    .unwrap_or(0.0);
    let natural_height = js_sys::Reflect::get(
        element.as_ref(),
        &wasm_bindgen::JsValue::from_str("naturalHeight"),
    )
    .ok()
    .and_then(|value| value.as_f64())
    .unwrap_or(0.0);

    if natural_width > 0.0 && natural_height > 0.0 {
        image_intrinsic_size.set((natural_width, natural_height));
    }
}

#[cfg(feature = "web")]
fn read_window_viewport_size() -> Option<(f64, f64)> {
    let window = web_sys::window()?;
    let width = window.inner_width().ok()?.as_f64()?;
    let height = window.inner_height().ok()?.as_f64()?;
    Some((width, height))
}

#[component]
pub fn MediaLightbox() -> Element {
    let overlay = crate::components::overlay::use_overlay(120);
    crate::components::overlay::use_focus_return(overlay);
    let state = media::LIGHTBOX_STATE.read().clone();
    let mut zoom_level = use_signal(|| 1.0f64);
    let mut pan_offset = use_signal(|| (0.0f64, 0.0f64));
    let mut is_dragging = use_signal(|| false);
    let mut drag_origin = use_signal(|| (0.0f64, 0.0f64));
    let mut swipe_start = use_signal(|| None::<(f64, f64)>);
    let mut pinch_start_distance = use_signal(|| None::<f64>);
    let mut pinch_start_zoom = use_signal(|| 1.0f64);
    let mut image_intrinsic_size = use_signal(|| (1200.0f64, 800.0f64));
    let mut active_image_src = use_signal(String::new);
    let mut failover_idx = use_signal(|| 0usize);
    let mut report_feedback = use_signal(|| None::<String>);
    #[cfg(feature = "web")]
    let mut viewport_resize_listeners = use_signal(|| None::<(EventListener, EventListener)>);
    #[cfg(feature = "web")]
    let mut image_load_listener = use_signal(|| None::<EventListener>);

    use_effect(use_reactive(
        &(state.is_open, state.current_index),
        move |_| {
            zoom_level.set(1.0);
            pan_offset.set((0.0, 0.0));
            is_dragging.set(false);
            swipe_start.set(None);
            pinch_start_distance.set(None);
            image_intrinsic_size.set((1200.0, 800.0));
            active_image_src.set(String::new());
            failover_idx.set(0);
            report_feedback.set(None);
        },
    ));

    #[cfg(feature = "web")]
    use_effect(move || {
        if viewport_resize_listeners.read().is_some() {
            return;
        }

        let Some(window) = web_sys::window() else {
            return;
        };

        if let Some(size) = read_window_viewport_size() {
            *VIEWPORT_SIZE.write() = size;
            *VIEWPORT_KNOWN.write() = true;
        }

        let resize_listener = EventListener::new(&window, "resize", move |_| {
            if let Some(size) = read_window_viewport_size() {
                *VIEWPORT_SIZE.write() = size;
                *VIEWPORT_KNOWN.write() = true;
            }
        });

        let orientation_listener = EventListener::new(&window, "orientationchange", move |_| {
            if let Some(size) = read_window_viewport_size() {
                *VIEWPORT_SIZE.write() = size;
                *VIEWPORT_KNOWN.write() = true;
            }
        });

        viewport_resize_listeners.set(Some((resize_listener, orientation_listener)));
    });

    #[cfg(feature = "web")]
    use_drop(move || {
        viewport_resize_listeners.set(None);
    });

    use_effect(move || {
        if !*VIEWPORT_KNOWN.read() {
            return;
        }
        let zoom = *zoom_level.read();
        let intrinsic = *image_intrinsic_size.read();
        let viewport = *VIEWPORT_SIZE.read();
        let current_pan = *pan_offset.read();
        let clamped_pan = clamp_pan(current_pan.0, current_pan.1, zoom, intrinsic, viewport);
        if clamped_pan != current_pan {
            pan_offset.set(clamped_pan);
        }
    });

    #[cfg(feature = "web")]
    {
        let current_image_url = state
            .images
            .get(
                state
                    .current_index
                    .min(state.images.len().saturating_sub(1)),
            )
            .map(|image| image.url.clone())
            .unwrap_or_default();
        use_effect(use_reactive(
            &(state.is_open, state.current_index, current_image_url),
            move |(_is_open, _, _)| image_load_listener.set(None),
        ));
    }

    if !state.is_open || state.images.is_empty() {
        return rsx! {};
    }

    let current_index = state
        .current_index
        .min(state.images.len().saturating_sub(1));
    let current_image = state.images[current_index].clone();
    let current_alt = normalized_alt_text(current_image.alt.as_deref(), current_index);

    let previous_url = current_index
        .checked_sub(1)
        .and_then(|idx| state.images.get(idx))
        .map(|image| image.url.clone());
    let next_url = state
        .images
        .get(current_index + 1)
        .map(|image| image.url.clone());

    let transform = format!(
        "transform: translate({:.2}px, {:.2}px) scale({:.3});",
        pan_offset.read().0,
        pan_offset.read().1,
        *zoom_level.read(),
    );

    let navigate_to = move |index: usize| {
        media::set_index(index);
    };

    rsx! {
        div {
            class: "fixed inset-0 bg-black/90 backdrop-blur-sm flex items-center justify-center px-4 pb-4 pt-safe-top",
            style: "z-index: {overlay.z_index()}",
            onclick: move |_| media::close_lightbox(),
            crate::components::overlay::OverlayShown { overlay }
            div {
                class: "relative flex h-full w-full max-w-7xl flex-col items-center justify-center",
                role: "dialog",
                aria_modal: "true",
                aria_label: "Image viewer",
                tabindex: "-1",
                onclick: move |evt| evt.stop_propagation(),
                onmounted: move |evt| async move {
                    let _ = evt.set_focus(true).await;
                    if let Ok(rect) = evt.data().get_client_rect().await {
                        *VIEWPORT_SIZE.write() = (rect.width(), rect.height());
                        *VIEWPORT_KNOWN.write() = true;
                    }
                },
                onkeydown: move |evt: KeyboardEvent| {
                    match evt.key() {
                        Key::Escape => {
                            evt.stop_propagation();
                            media::close_lightbox();
                        }
                        Key::ArrowLeft => {
                            evt.stop_propagation();
                            evt.prevent_default();
                            media::prev_image();
                        }
                        Key::ArrowRight => {
                            evt.stop_propagation();
                            evt.prevent_default();
                            media::next_image();
                        }
                        Key::Home => {
                            evt.stop_propagation();
                            evt.prevent_default();
                            navigate_to(0);
                        }
                        Key::End => {
                            evt.stop_propagation();
                            evt.prevent_default();
                            navigate_to(state.images.len().saturating_sub(1));
                        }
                        _ => {}
                    }
                },
                {
                    let blossom_sha = current_image
                        .sha256
                        .clone()
                        .or_else(|| {
                            media::active_media::extract_blossom_sha256_and_ext(&current_image.url)
                                .map(|(h, _)| h)
                        });
                    let origin = url::Url::parse(&current_image.url)
                        .ok()
                        .map(|u| u.origin().ascii_serialization())
                        .filter(|o| o.starts_with("https://") || o.starts_with("http://"));
                    if let Some(sha) = blossom_sha
                        && crate::stores::auth_store::is_authenticated()
                    {
                        rsx! {
                            div { class: "absolute left-0 top-0 z-10 flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "rounded-full bg-black/60 px-3 py-1.5 text-xs font-medium text-white/90 hover:bg-black/80 transition cursor-pointer",
                                    onclick: move |evt: MouseEvent| {
                                        evt.stop_propagation();
                                        let sha = sha.clone();
                                        let targets: Vec<String> = origin.clone().into_iter().collect();
                                        report_feedback.set(Some("Reporting…".to_string()));
                                        spawn(async move {
                                            match media::blossom_store::report_blob_dual(
                                                &sha,
                                                nostr::nips::nip56::Report::Other,
                                                "Reported from media lightbox",
                                                &targets,
                                                None,
                                                None,
                                            )
                                            .await
                                            {
                                                Ok(_) => report_feedback.set(Some("Reported (BUD-09)".to_string())),
                                                Err(e) => report_feedback.set(Some(format!("Report failed: {e}"))),
                                            }
                                        });
                                    },
                                    if let Some(msg) = report_feedback.read().as_ref() {
                                        "{msg}"
                                    } else {
                                        "Report Blob"
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                button {
                    class: "absolute right-0 top-0 z-10 rounded-full bg-black/60 px-3 py-2 text-xl text-white hover:bg-black/80 transition",
                    onclick: move |evt: MouseEvent| {
                        evt.stop_propagation();
                        media::close_lightbox();
                    },
                    "aria-label": "Close image viewer",
                    "×"
                }
                if current_index > 0 {
                    button {
                        class: "absolute left-0 top-1/2 z-10 -translate-y-1/2 rounded-full bg-black/60 px-4 py-3 text-2xl text-white hover:bg-black/80 transition",
                        onclick: move |evt: MouseEvent| {
                            evt.stop_propagation();
                            media::prev_image();
                        },
                        "aria-label": "Previous image",
                        "‹"
                    }
                }
                if current_index + 1 < state.images.len() {
                    button {
                        class: "absolute right-0 top-1/2 z-10 -translate-y-1/2 rounded-full bg-black/60 px-4 py-3 text-2xl text-white hover:bg-black/80 transition",
                        onclick: move |evt: MouseEvent| {
                            evt.stop_propagation();
                            media::next_image();
                        },
                        "aria-label": "Next image",
                        "›"
                    }
                }
                div {
                    class: "flex min-h-0 flex-1 w-full items-center justify-center overflow-hidden",
                    onwheel: move |evt: WheelEvent| {
                        evt.stop_propagation();
                        evt.prevent_default();
                        let delta_y = evt.delta().strip_units().y;
                        let next_zoom = clamp_zoom(*zoom_level.read() - delta_y * 0.0015);
                        zoom_level.set(next_zoom);
                        let (pan_x, pan_y) = if *VIEWPORT_KNOWN.read() {
                            clamp_pan(
                                pan_offset.read().0,
                                pan_offset.read().1,
                                next_zoom,
                                *image_intrinsic_size.read(),
                                *VIEWPORT_SIZE.read(),
                            )
                        } else {
                            (pan_offset.read().0, pan_offset.read().1)
                        };
                        pan_offset.set((pan_x, pan_y));
                    },
                    ondoubleclick: move |evt: MouseEvent| {
                        evt.stop_propagation();
                        let next_zoom = if *zoom_level.read() > 1.0 { 1.0 } else { 2.0 };
                        zoom_level.set(next_zoom);
                        let (pan_x, pan_y) = if *VIEWPORT_KNOWN.read() {
                            clamp_pan(
                                0.0,
                                0.0,
                                next_zoom,
                                *image_intrinsic_size.read(),
                                *VIEWPORT_SIZE.read(),
                            )
                        } else {
                            (0.0, 0.0)
                        };
                        pan_offset.set((pan_x, pan_y));
                    },
                    onpointerdown: move |evt: PointerEvent| {
                        evt.stop_propagation();
                        if evt.pointer_type() == "touch" {
                            return;
                        }
                        if *zoom_level.read() <= 1.0 {
                            return;
                        }
                        is_dragging.set(true);
                        let coords = evt.client_coordinates();
                        drag_origin.set((
                            coords.x - pan_offset.read().0,
                            coords.y - pan_offset.read().1,
                        ));
                    },
                    onpointermove: move |evt: PointerEvent| {
                        if evt.pointer_type() == "touch" {
                            return;
                        }
                        if !*is_dragging.read() {
                            return;
                        }
                        evt.stop_propagation();
                        let coords = evt.client_coordinates();
                        let next_pan = (
                            coords.x - drag_origin.read().0,
                            coords.y - drag_origin.read().1,
                        );
                        pan_offset.set(if *VIEWPORT_KNOWN.read() {
                            clamp_pan(
                                next_pan.0,
                                next_pan.1,
                                *zoom_level.read(),
                                *image_intrinsic_size.read(),
                                *VIEWPORT_SIZE.read(),
                            )
                        } else {
                            next_pan
                        });
                    },
                    onpointerup: move |evt: PointerEvent| {
                        if evt.pointer_type() == "touch" {
                            return;
                        }
                        is_dragging.set(false);
                    },
                    onpointercancel: move |evt: PointerEvent| {
                        if evt.pointer_type() == "touch" {
                            return;
                        }
                        is_dragging.set(false);
                    },
                    ontouchstart: move |evt| {
                        evt.stop_propagation();
                        let touches = evt.touches();
                        match touches.len() {
                            1 => {
                                let coords = touches[0].client_coordinates();
                                swipe_start.set(Some((coords.x, coords.y)));
                                pinch_start_distance.set(None);
                            }
                            2 => {
                                let first = touches[0].client_coordinates();
                                let second = touches[1].client_coordinates();
                                pinch_start_distance
                                    .set(Some(distance_between((first.x, first.y), (second.x, second.y))));
                                pinch_start_zoom.set(*zoom_level.read());
                            }
                            _ => {}
                        }
                    },
                    ontouchmove: move |evt| {
                        let touches = evt.touches();
                        if touches.len() == 2 {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let first = touches[0].client_coordinates();
                            let second = touches[1].client_coordinates();
                            let distance = distance_between((first.x, first.y), (second.x, second.y));
                            if let Some(start_distance) = *pinch_start_distance.read()
                                && start_distance > 0.0 {
                                    let next_zoom =
                                        clamp_zoom(*pinch_start_zoom.read() * (distance / start_distance));
                                    let current_pan = *pan_offset.read();
                                    zoom_level.set(next_zoom);
                                    if *VIEWPORT_KNOWN.read() {
                                        let viewport = *VIEWPORT_SIZE.read();
                                        pan_offset.set(clamp_pan(
                                            current_pan.0,
                                            current_pan.1,
                                            next_zoom,
                                            *image_intrinsic_size.read(),
                                            viewport,
                                        ));
                                    } else {
                                        pan_offset.set(current_pan);
                                    }
                                }
                        } else if touches.len() == 1 && *zoom_level.read() > 1.0 {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let coords = touches[0].client_coordinates();
                            let swipe_origin = {
                                let swipe_origin = swipe_start.read();
                                *swipe_origin
                            };
                            let (start_x, start_y) = if let Some((start_x, start_y)) = swipe_origin {
                                (start_x, start_y)
                            } else {
                                swipe_start.set(Some((coords.x, coords.y)));
                                (coords.x, coords.y)
                            };
                            let delta_x = coords.x - start_x;
                            let delta_y = coords.y - start_y;
                            let current_pan = *pan_offset.read();
                            let new_pan = (current_pan.0 + delta_x, current_pan.1 + delta_y);
                            pan_offset.set(if *VIEWPORT_KNOWN.read() {
                                clamp_pan(
                                    new_pan.0,
                                    new_pan.1,
                                    *zoom_level.read(),
                                    *image_intrinsic_size.read(),
                                    *VIEWPORT_SIZE.read(),
                                )
                            } else {
                                new_pan
                            });
                            swipe_start.set(Some((coords.x, coords.y)));
                        } else if touches.len() == 1 && *zoom_level.read() <= 1.0 {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let swipe_origin = *swipe_start.read();
                            if let Some((start_x, start_y)) = swipe_origin {
                                let coords = touches[0].client_coordinates();
                                let delta_x = coords.x - start_x;
                                let delta_y = coords.y - start_y;
                                if delta_x.abs() > 60.0 && delta_y.abs() < 80.0 {
                                    if delta_x > 0.0 {
                                        media::prev_image();
                                    } else {
                                        media::next_image();
                                    }
                                    swipe_start.set(None);
                                }
                            }
                        }
                    },
                    ontouchend: move |_| {
                        swipe_start.set(None);
                        pinch_start_distance.set(None);
                    },
                    {
                        let effective_src = {
                            let override_src = active_image_src.read().clone();
                            if override_src.is_empty() {
                                current_image.url.clone()
                            } else {
                                override_src
                            }
                        };
                        let img_for_err = current_image.clone();
                        rsx! {
                            for img_for_err in std::iter::once(img_for_err) {
                                img {
                                    key: "lightbox-image-{effective_src}",
                                    src: "{effective_src}",
                                    alt: "{current_alt}",
                                    class: "max-h-full max-w-full select-none object-contain transition-transform duration-100 ease-out",
                                    draggable: "false",
                                    style: "{transform}",
                                    onerror: move |_| {
                                        let sha = img_for_err
                                            .sha256
                                            .clone()
                                            .or_else(|| {
                                                media::active_media::extract_blossom_sha256_and_ext(
                                                    &img_for_err.url,
                                                )
                                                .map(|(h, _)| h)
                                            });
                                        let cached = sha
                                            .as_deref()
                                            .and_then(media::blossom_uri::cached_url);
                                        let servers = media::blossom_store::get_servers();
                                        let candidates = media::active_media::build_blossom_failover_urls(
                                            &img_for_err.url,
                                            &img_for_err.fallbacks,
                                            sha.as_deref(),
                                            cached.as_deref(),
                                            &servers,
                                        );
                                        let idx = *failover_idx.peek();
                                        if let Some(next_url) = candidates.get(idx).cloned() {
                                            failover_idx.set(idx + 1);
                                            active_image_src.set(next_url);
                                        }
                                    },
                                    onmounted: move |evt| async move {
                                        if let Ok(rect) = evt.data().get_client_rect().await
                                            && rect.width() > 0.0 && rect.height() > 0.0 {
                                                image_intrinsic_size.set((rect.width(), rect.height()));
                                            }
                                        #[cfg(feature = "web")]
                                        {
                                            if let Some(element) = evt.data().downcast::<web_sys::HtmlElement>() {
                                                update_image_intrinsic_size(element, image_intrinsic_size);
                                                let element_for_load = element.clone();
                                                image_load_listener.set(Some(EventListener::new(
                                                    element,
                                                    "load",
                                                    move |_| {
                                                        update_image_intrinsic_size(
                                                            &element_for_load,
                                                            image_intrinsic_size,
                                                        );
                                                    },
                                                )));
                                            }
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
                div { class: "mt-4 flex flex-col items-center gap-3 text-white",
                    div { class: "text-sm text-white/80",
                        "{current_index + 1} / {state.images.len()}"
                    }
                    GalleryIndicator {
                        current_index,
                        count: state.images.len(),
                        on_select: media::set_index,
                    }
                }
                if let Some(url) = previous_url {
                    img { class: "hidden", src: "{url}", alt: "", aria_hidden: "true" }
                }
                if let Some(url) = next_url {
                    img { class: "hidden", src: "{url}", alt: "", aria_hidden: "true" }
                }
            }
        }
    }
}
