//! Shop Shipping New - Create a shipping option (NIP-99 market-spec Kind 30406)
use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::CheckIcon;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::shop_store::{publish_shipping_option, ShippingOptionFormData};
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::ISO_COUNTRIES;

/// Shipping option creation form (Kind 30406).
#[component]
pub fn ShopShippingNew() -> Element {
    let mut title = use_signal(String::new);
    let mut base_price = use_signal(String::new);
    let mut currency = use_signal(|| "USD".to_string());
    let mut countries = use_signal(String::new);
    let mut service = use_signal(|| "standard".to_string());
    let mut carrier = use_signal(String::new);
    let mut regions = use_signal(String::new);
    let mut location = use_signal(String::new);
    let mut geohash = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &title.read(),
            &base_price.read(),
            &currency.read(),
            &countries.read(),
            &service.read(),
            &carrier.read(),
            &regions.read(),
            &location.read(),
            &geohash.read(),
            &description.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let handle_submit = use_callback(move |_: ()| {
        if *publishing.peek() || *success.peek() {
            return;
        }
        publishing.set(true);
        error.set(None);
        let split_csv = |s: &String| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect::<Vec<String>>()
        };
        let form_data = ShippingOptionFormData {
            title: title.read().clone(),
            d_tag: None,
            base_price: base_price.read().parse().unwrap_or(0.0),
            currency: currency.read().clone(),
            countries: split_csv(&countries.read()),
            service: service.read().clone(),
            carrier: {
                let c = carrier.read().trim().to_string();
                if c.is_empty() { None } else { Some(c) }
            },
            regions: split_csv(&regions.read()),
            duration_min: None,
            duration_max: None,
            duration_unit: None,
            location: {
                let l = location.read().trim().to_string();
                if l.is_empty() { None } else { Some(l) }
            },
            geohash: {
                let g = geohash.read().trim().to_string();
                if g.is_empty() { None } else { Some(g) }
            },
            description: description.read().clone(),
        };
        spawn(async move {
            match publish_shipping_option(form_data).await {
                Ok(d_tag) => {
                    log::info!("Shipping option published: {}", d_tag);
                    unsaved.mark_saved(*content_hash.peek());
                    success.set(true);
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            publishing.set(false);
        });
    });

    let can_submit = !*success.read()
        && !*publishing.read()
        && !title.read().trim().is_empty()
        && !countries.read().trim().is_empty();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: "New Shipping Option".to_string(),
            subtitle: Some("NIP-99 Kind 30406 · Marketplace shipping rate".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::shop_merchant().into()),
            submit_label: "Create Shipping Option".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *publishing.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *success.read() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-4",
                        div { class: "w-14 h-14 rounded-full bg-emerald-500/12 text-emerald-500 flex items-center justify-center mx-auto",
                            CheckIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1",
                            h2 { class: "text-lg font-bold", "Shipping Option Created!" }
                            p { class: "text-sm text-muted-foreground",
                                "You can now reference it from a product via its coordinate."
                            }
                        }
                        Link {
                            to: crate::route_paths::shop_merchant(),
                            class: "inline-block px-6 py-2.5 rounded-full text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                            "Back to Seller Studio"
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Shipping Rate".to_string()),

                    ComposerField { label: "Title".to_string(), required: true,
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "e.g., Standard US Shipping",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    div { class: "grid grid-cols-2 gap-4",
                        ComposerField { label: "Base Price".to_string(), required: true,
                            input {
                                r#type: "number",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "0",
                                min: "0",
                                step: "any",
                                value: "{base_price}",
                                oninput: move |e| base_price.set(e.value()),
                            }
                        }
                        ComposerField { label: "Currency".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{currency}",
                                onchange: move |e| currency.set(e.value()),
                                option { value: "USD", "USD" }
                                option { value: "EUR", "EUR" }
                                option { value: "sats", "Sats" }
                                if cfg!(feature = "bch") {
                                    option { value: "BCH", "BCH (Bitcoin Cash)" }
                                    option { value: "bch-sat", "BCH sats (Bitcoin Cash)" }
                                }
                                if cfg!(feature = "scruple") {
                                    option { value: "XSL", "XSL (Scruple)" }
                                    option { value: "grains", "Grains (Scruple)" }
                                }
                            }
                        }
                    }

                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField { label: "Service Type".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{service}",
                                onchange: move |e| service.set(e.value()),
                                option { value: "standard", "Standard" }
                                option { value: "express", "Express" }
                                option { value: "overnight", "Overnight" }
                                option { value: "pickup", "Pickup" }
                            }
                        }
                        ComposerField { label: "Carrier (optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "UPS, USPS, FedEx...",
                                value: "{carrier}",
                                oninput: move |e| carrier.set(e.value()),
                            }
                        }
                    }
                }

                ComposerCard {
                    title: Some("Coverage & Pickup Details".to_string()),

                    ComposerField {
                        label: "Countries".to_string(),
                        required: true,
                        helper: Some("Pick countries below or enter comma-separated ISO-2 codes (e.g., US, CA, or WORLDWIDE).".to_string()),
                        div { class: "space-y-2",
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm text-foreground cursor-pointer",
                                value: "",
                                onchange: move |e| {
                                    let chosen = e.value().trim().to_ascii_uppercase();
                                    if chosen.is_empty() {
                                        return;
                                    }
                                    let mut list: Vec<String> = countries
                                        .peek()
                                        .split(',')
                                        .map(|s| s.trim().to_ascii_uppercase())
                                        .filter(|s| !s.is_empty())
                                        .collect();
                                    if !list.iter().any(|c| c.eq_ignore_ascii_case(&chosen)) {
                                        list.push(chosen);
                                        countries.set(list.join(", "));
                                    }
                                },
                                option { value: "", "Add country from ISO 3166-1 list..." }
                                option { value: "WORLDWIDE", "WORLDWIDE — All destinations" }
                                for (code, name) in ISO_COUNTRIES {
                                    option {
                                        key: "add-ctry-{code}",
                                        value: "{code}",
                                        "{name} ({code})"
                                    }
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "US, CA",
                                value: "{countries}",
                                oninput: move |e| countries.set(e.value()),
                            }
                        }
                    }

                    ComposerField {
                        label: "Regions (optional)".to_string(),
                        helper: Some("Comma-separated ISO 3166-2 codes (e.g., US-FL, US-NY).".to_string()),
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "US-FL, US-NY",
                            value: "{regions}",
                            oninput: move |e| regions.set(e.value()),
                        }
                    }

                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField { label: "Location (optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "123 Main St, Downtown, FL",
                                value: "{location}",
                                oninput: move |e| location.set(e.value()),
                            }
                        }
                        ComposerField { label: "Geohash (optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "dhwm9c4ws",
                                value: "{geohash}",
                                oninput: move |e| geohash.set(e.value()),
                            }
                        }
                    }

                    ComposerField { label: "Description (optional)".to_string(),
                        textarea {
                            class: "w-full h-20 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-y",
                            placeholder: "e.g., Downtown store pickup",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                }
            }
        }
    }
}
