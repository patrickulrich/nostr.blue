use super::*;
use crate::{
    services::places as service,
    stores::{nostr_client, places_store as store},
};
use nostr_sdk::prelude::{Filter, Kind, SingleLetterTag};
use nostrblue_services_api::btcmap::{Catalog, Client};
use std::sync::Arc;

#[component]
pub(super) fn PlacesLayer(
    handle: MapHandle,
    viewport: Signal<Option<MapViewport>>,
    mut adding: Signal<bool>,
) -> Element {
    let mut category = use_signal(String::new);
    let mut open = use_signal(|| false);
    let mut cells = use_signal(Vec::<String>::new);
    let guard = use_stale_guard();
    use_effect(move || {
        let Some(view) = viewport() else { return };
        *store::VIEWPORT.write() = Some((view.center.lat, view.center.lon, view.radius_km));
        let stamp = guard.bump();
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if guard.is_stale(stamp) {
                return;
            }
            let Some(mut coverage) =
                nostrblue_protocol::places::visible_geohash_cells(view.bounds, view.zoom as u8)
            else {
                return;
            };
            coverage.cells.sort();
            if *cells.peek() != coverage.cells {
                cells.set(coverage.cells)
            }
        });
    });
    let filter = |g: Vec<String>| {
        Filter::new()
            .kind(Kind::Custom(37515))
            .custom_tags(SingleLetterTag::from_char('g').unwrap(), g)
            .limit(1000)
    };
    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let missing: Vec<_> = cells()
            .into_iter()
            .filter(|c| !store::is_geohash_fetched(c))
            .collect();
        if missing.is_empty() {
            return;
        }
        spawn(async move {
            if let Ok(events) =
                nostr_client::fetch(filter(missing.clone()), nostr_client::FetchProfile::Ui).await
            {
                for p in events.iter().filter_map(service::parse_place) {
                    store::merge_place(p)
                }
                if events.len() < 1000 {
                    for c in missing {
                        store::mark_geohash_fetched(&c)
                    }
                }
            }
        });
    });
    let requested = cells();
    let since = crate::hooks::use_pinned_since(requested.clone());
    crate::hooks::use_relay_subscription_to(
        (!requested.is_empty()).then(|| filter(requested).since(since)),
        None,
        crate::stores::relay::nip65::get_read_relays(),
        |e| {
            if let Some(p) = service::parse_place(e) {
                store::merge_place(p)
            }
        },
    );
    use_effect(move || {
        let cat = category();
        let only_open = open();
        let pins = store::PLACES
            .read()
            .iter()
            .filter(|p| {
                !p.deleted
                    && (cat.is_empty() || p.amenity.as_ref() == Some(&cat))
                    && (!only_open || service::open_now(p) == Some(true))
            })
            .filter_map(|p| {
                Some(MapPoint {
                    id: service::place_naddr(&p.pubkey, &p.d_tag),
                    name: p.name.clone(),
                    point: Point::new(p.coordinates[1], p.coordinates[0])?,
                    highlight: p.btcmap_match.is_some(),
                })
            })
            .collect::<Vec<_>>();
        handle.set_points("places", &pins, "#9333ea");
    });
    use_drop(move || handle.remove_layer("places"));
    rsx! {
        select {
            class: BUTTON,
            aria_label: "Amenity",
            value: category,
            onchange: move |e| category.set(e.value()),
            option { value: "", "Any amenity" }
            for &(value, label) in service::AMENITY_CATEGORIES {
                option { value, "{label}" }
            }
        }
        label {
            input {
                r#type: "checkbox",
                checked: open,
                onchange: move |e| open.set(e.checked()),
            }
            " Open now"
        }
        button { class: BUTTON, onclick: move |_| adding.set(true), "+ Add place" }
        Link { class: "text-primary", to: Route::PlacesHome {}, "Browse places" }
    }
}

#[component]
pub(super) fn BitcoinLayer(handle: MapHandle, base: String) -> Element {
    let mut catalog = use_signal(|| Arc::new(Catalog::default()));
    let mut status = use_signal(|| "Loading merchants…".to_string());
    let mut filters = use_signal(Vec::<String>::new);
    use_future(move || {
        let base = base.clone();
        async move {
            let Ok(client) = Client::new(&base) else {
                status.set("Check BTCMap URL in Settings".into());
                return;
            };
            let key = format!("{}/places", client.base());
            let mut data = cache::read::<Catalog>(key.clone()).await;
            if data.is_none()
                && base.trim().is_empty()
                && let Ok(snapshot) = client.snapshot().await
            {
                let snapshot = Arc::new(snapshot);
                catalog.set(snapshot.clone());
                let _ = cache::write(key.clone(), snapshot.clone()).await;
                data = Some(Arc::unwrap_or_clone(snapshot));
            } else if let Some(cached) = &data {
                catalog.set(Arc::new(cached.clone()));
            }
            let mut data = data.unwrap_or_default();
            if client.sync(&mut data).await.is_err() {
                status.set(
                    if data.merchants.is_empty() {
                        "Bitcoin pins unavailable"
                    } else {
                        "Showing cached merchants"
                    }
                    .into(),
                );
                return;
            }
            let data = Arc::new(data);
            catalog.set(data.clone());
            let enriched = data.enriched;
            status.set(if cache::write(key, data).await.is_err() {
                "Offline storage unavailable".into()
            } else if !enriched {
                "Some payment details are unavailable".into()
            } else {
                String::new()
            });
        }
    });
    use_effect(move || store::cross_ref_places_with_btcmap(catalog.read().merchants.values()));
    use_effect(move || {
        let now = crate::platform::timestamp::now_secs() as i64;
        let selected = filters();
        let pins = catalog
            .read()
            .merchants
            .values()
            .filter(|m| {
                selected.iter().all(|s| match s.as_str() {
                    "Recently verified" => m.verified_at.is_some_and(|d| {
                        (0..365 * 86400).contains(
                            &(now - d.and_time(chrono::NaiveTime::MIN).and_utc().timestamp()),
                        )
                    }),
                    _ => m.payments().any(|v| v == s),
                })
            })
            .filter_map(|m| {
                Some(MapPoint {
                    id: m.id.to_string(),
                    name: m.name.clone().unwrap_or_else(|| "Bitcoin merchant".into()),
                    point: Point::new(m.lat, m.lon)?,
                    highlight: m.boosted_until.is_some_and(|d| d.timestamp() > now),
                })
            })
            .collect::<Vec<_>>();
        handle.set_points("btcmap", &pins, "#ea580c");
    });
    use_drop(move || handle.remove_layer("btcmap"));
    rsx! {
        div { class: "grid gap-1 pl-4 text-xs",
            if !status().is_empty() {
                span { role: "status", "{status}" }
            }
            for method in ["Lightning", "NFC", "On-chain", "Cashu", "Recently verified"] {
                label {
                    input {
                        r#type: "checkbox",
                        checked: filters.read().iter().any(|s| s == method),
                        onchange: move |e| {
                            if e.checked() {
                                filters.write().push(method.into())
                            } else {
                                filters.write().retain(|s| s != method)
                            }
                        },
                    }
                    " {method}"
                }
            }
        }
    }
}

#[component]
pub(super) fn MerchantInfo(id: u64, point: Point) -> Element {
    let detail = use_resource(move || async move {
        let lang = crate::stores::ui::i18n::ACTIVE_LOCALE.read().code();
        let client = Client::new(&settings_store::SETTINGS.peek().maps.btcmap_url)?;
        client.details(id, lang).await
    });
    let areas = use_resource(move || async move {
        let client = Client::new(&settings_store::SETTINGS.peek().maps.btcmap_url)?;
        client.communities(point).await
    });
    rsx! {
        div { class: "text-sm space-y-2",
            match &*detail.read() {
                Some(Ok(info)) => rsx! {
                    if let Some(name) = &info.merchant.name {
                        strong { "{name}" }
                    }
                    for line in [&info.address, &info.opening_hours, &info.description, &info.payment_provider]
                        .into_iter()
                        .flatten()
                    {
                        p { "{line}" }
                    }
                    div { class: "flex flex-wrap gap-1",
                        for method in info.merchant.payments() {
                            span { class: "bg-orange-100 text-orange-900 rounded-full px-2 py-1 text-xs",
                                "{method}"
                            }
                        }
                    }
                    if let Some(date) = info.merchant.verified_at {
                        p { "Verified {date}" }
                    }
                    if let Some(date) = info
                        .merchant
                        .boosted_until
                        .filter(|d| d.timestamp() > crate::platform::timestamp::now_secs() as i64)
                    {
                        p { "Boosted through {date.date_naive()}" }
                    }
                    if let Some(contact) = &info.nostr {
                        Link {
                            class: "text-primary",
                            to: Route::Profile {
                                pubkey: contact.trim_start_matches("nostr:").to_string(),
                            },
                            "Merchant profile"
                        }
                    }
                    if let Some(url) = info.required_app_url.as_ref().filter(|s| s.starts_with("https://")) {
                        a { href: url.clone(), target: "_blank", rel: "noopener noreferrer",
                            "Required payment app ↗"
                        }
                    }
                },
                Some(Err(_)) => rsx! {
                    p { "Merchant details unavailable" }
                },
                None => rsx! {
                    p { "Loading merchant…" }
                },
            }
            if let Some(Ok(communities)) = &*areas.read() {
                for area in communities.iter().take(3) {
                    div { class: "rounded-lg bg-secondary p-2",
                        p { class: "text-xs", "Local Bitcoin community" }
                        if area.website_url.starts_with("https://") {
                            a {
                                href: area.website_url.clone(),
                                rel: "noopener noreferrer",
                                target: "_blank",
                                "{area.name} ↗"
                            }
                        } else {
                            strong { "{area.name}" }
                        }
                        for event in area.upcoming_events.iter().take(3) {
                            p { "{event.name} · {event.starts_at.date_naive()}" }
                        }
                    }
                }
            }
        }
    }
}
