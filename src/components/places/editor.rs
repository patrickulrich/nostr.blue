use crate::components::Modal;
use crate::components::modal::DialogTitle;
use crate::components::modal::ModalSize;
use crate::services::places;
use crate::stores::places_store;
use dioxus::prelude::*;
#[component]
pub fn PlaceCreateModal(
    lat: f64,
    lng: f64,
    on_close: EventHandler,
    on_created: EventHandler,
) -> Element {
    let open = use_signal(|| true);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut amenity = use_signal(String::new);
    let mut phone = use_signal(String::new);
    let mut website = use_signal(String::new);
    let mut street = use_signal(String::new);
    let mut city = use_signal(String::new);
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let can_publish = use_memo(move || !name.read().trim().is_empty() && !*loading.read());

    let handle_submit = move |_| {
        if *loading.peek() {
            return;
        }
        let name_val = name.read().clone();
        if name_val.trim().is_empty() {
            error_msg.set(Some("Name is required".to_string()));
            return;
        }
        loading.set(true);
        error_msg.set(None);

        let desc_val = description.read().clone();
        let amenity_val = amenity.read().clone();
        let phone_val = phone.read().clone();
        let website_val = website.read().clone();
        let street_val = street.read().clone();
        let city_val = city.read().clone();
        let lat = lat;
        let lng = lng;

        spawn(async move {
            let slug = name_val
                .to_lowercase()
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string();
            let geo = places::geohash_prefix(lat, lng, 6);
            let d_tag = format!("{}-{}", slug, geo);

            let address = if street_val.is_empty() && city_val.is_empty() {
                None
            } else {
                Some(places::PlaceAddress {
                    street: if street_val.is_empty() {
                        None
                    } else {
                        Some(street_val)
                    },
                    city: if city_val.is_empty() {
                        None
                    } else {
                        Some(city_val)
                    },
                    state: None,
                    postcode: None,
                    country: None,
                })
            };

            let builder = places::build_place_event_builder(
                &d_tag,
                &name_val,
                if desc_val.is_empty() {
                    None
                } else {
                    Some(&desc_val)
                },
                if amenity_val.is_empty() {
                    None
                } else {
                    Some(&amenity_val)
                },
                if phone_val.is_empty() {
                    None
                } else {
                    Some(&phone_val)
                },
                if website_val.is_empty() {
                    None
                } else {
                    Some(&website_val)
                },
                None,
                None,
                None,
                address.as_ref(),
                lat,
                lng,
            );

            match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                Ok(event) => {
                    if let Some(pl) = places::parse_place(&event) {
                        places_store::merge_place(pl);
                    }
                    crate::stores::publish_queue::enqueue(
                        event,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "place".to_string(),
                        ),
                        None,
                        std::collections::HashMap::new(),
                    )
                    .await;
                    loading.set(false);
                    on_created.call(());
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to sign: {}", e)));
                    loading.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "rounded-xl max-h-[85vh] overflow-y-auto".to_string(),
            on_close: Some(
                EventHandler::new(move |_| {
                    on_close.call(());
                }),
            ),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-lg font-semibold", "New Place" }
                button {
                    class: "p-1 rounded-lg hover:bg-accent transition",
                    onclick: move |_| {
                        on_close.call(());
                    },
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5 text-muted-foreground".to_string() }
                }
            }

            div { class: "p-4 space-y-4",
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "p-3 bg-red-500/10 border border-red-500/20 rounded-lg text-red-600 text-sm",
                        "{err}"
                    }
                }

                div { class: "flex items-center gap-2 text-sm text-muted-foreground bg-muted rounded-lg px-3 py-2",
                    crate::components::icons::MapPinOutlineAlt2Icon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "{lat:.4}, {lng:.4}" }
                }

                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Name" }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                        placeholder: "e.g. Satoshi's Coffee Shop",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }

                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Type" }
                    select {
                        class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                        value: "{amenity}",
                        onchange: move |e| amenity.set(e.value()),
                        option { value: "", "Choose type" }
                        for (val, label) in places::AMENITY_CATEGORIES {
                            option { value: "{val}", "{label}" }
                        }
                    }
                }

                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Description" }
                    textarea {
                        class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                        rows: "2",
                        placeholder: "What makes this place special?",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }

                div { class: "grid grid-cols-2 gap-3",
                    div { class: "space-y-1",
                        label { class: "text-sm font-medium", "Phone" }
                        input {
                            r#type: "tel",
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "+1-555-1234",
                            value: "{phone}",
                            oninput: move |e| phone.set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-sm font-medium", "Website" }
                        input {
                            r#type: "url",
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "https://...",
                            value: "{website}",
                            oninput: move |e| website.set(e.value()),
                        }
                    }
                }

                div { class: "grid grid-cols-2 gap-3",
                    div { class: "space-y-1",
                        label { class: "text-sm font-medium", "Street" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "123 Main St",
                            value: "{street}",
                            oninput: move |e| street.set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-sm font-medium", "City" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "City",
                            value: "{city}",
                            oninput: move |e| city.set(e.value()),
                        }
                    }
                }
            }

            div { class: "flex items-center justify-end gap-3 p-4 border-t border-border",
                button {
                    class: "px-4 py-2 rounded-lg border border-border hover:bg-accent transition",
                    onclick: move |_| {
                        on_close.call(());
                    },
                    "Cancel"
                }
                button {
                    class: "px-6 py-2 bg-purple-600 text-white rounded-lg hover:bg-purple-700 disabled:opacity-50 transition",
                    disabled: !*can_publish.read(),
                    onclick: handle_submit,
                    if *loading.read() {
                        "Publishing..."
                    } else {
                        "Publish"
                    }
                }
            }
        }
    }
}
