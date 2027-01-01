use super::{ACTION, BUTTON, FIELD, Place};
use crate::{
    components::{
        EntityRatingSummary, EntityRatingsList, MediaUploader, Modal, PinSaveButton,
        PublishQueueIndicator, ResilientImage, ZapModal,
        icons::{
            ArrowLeftIcon, BitcoinIcon, CheckCircleIcon, MapPinIcon, SparklesIcon, XIcon,
        },
        map::{ExternalNavMenu, MiniMap},
        modal::{DialogTitle, ModalSize},
        places::editor::PlaceEditorModal,
    },
    routes::MapQuery,
    services::{places, places_directory as directory},
    stores::{
        auth_store, nostr_client, places_store, profiles,
        publish_queue::{self, types::QueueEventType},
        social::wot_store,
        trip_companion_store,
    },
    utils::{format::format_npub_short, nips::nip19::parse_pubkey, validation::is_valid_http_url},
};
use nostrblue_protocol::pinboards::{BoardDomainId, PinContentType, PinGeoHint};
use dioxus::prelude::*;
use nostrblue_ui::toast::{ToastOptions, consume_toast};
use nostr_sdk::prelude::{EventBuilder, Filter, Kind, SingleLetterTag, Tag};
use nostrblue_protocol::{
    attestations::AssertionRef,
    places::{OsmId, PlaceReview},
    ratings::RatingMark,
};
use nostrblue_services_api::btcmap::Details;
use std::time::Duration;

#[component]
pub fn OsmPlace(osm_type: String, osm_id: u64) -> Element {
    let Ok(osm) = format!("{osm_type}:{osm_id}").parse::<OsmId>() else {
        return rsx! {
            p { "Invalid OpenStreetMap ID" }
        };
    };
    rsx! {
        for osm in std::iter::once(osm) {
            OsmBusiness { key: "{osm}", osm }
        }
    }
}

#[component]
fn OsmBusiness(osm: OsmId) -> Element {
    let id = osm.clone();
    let osm_data = use_resource(move || {
        let id = id.clone();
        async move { directory::lookup(&id).await }
    });
    let id = osm.clone();
    let info = use_resource(move || {
        let id = id.clone();
        async move { merchant(&id).await }
    });
    let cached = places_store::btcmap_place_by_osm(&osm)
        .as_ref()
        .and_then(directory::merchant_place);
    let mut place = osm_data
        .read()
        .clone()
        .flatten()
        .or_else(|| directory::cached_poi(&osm));
    if let Some(cached) = cached {
        if let Some(existing) = &mut place {
            existing.fill(&cached)
        } else {
            place = Some(cached)
        }
    }
    if let Some(p) = info
        .read()
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(directory::from_details)
    {
        if let Some(existing) = &mut place {
            existing.btcmap_match.clone_from(&p.btcmap_match);
            existing.fill(&p)
        } else {
            place = Some(p)
        }
    }
    let osm_title = place
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Place".to_string());
    rsx! {
        div { class: "min-h-dynamic-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-3xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            to: crate::route_paths::places_home(),
                            title: "Back to Places",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        MapPinIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{osm_title}"
                        }
                    }
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
                    }
                }
            }
            div { class: "max-w-3xl mx-auto",
                if let Some(p) = place {
                    PlaceDetailView {
                        place: p,
                        creator_name: String::new(),
                        naddr: None,
                        details: info.read().clone().flatten(),
                    }
                } else if osm_data.read().is_none() || info.read().is_none() {
                    p { class: "p-6 text-sm text-muted-foreground", "Loading business…" }
                } else {
                    p { class: "p-6 text-sm text-muted-foreground", "Place unavailable. Check your connection and try again." }
                }
            }
        }
    }
}
async fn merchant(id: &OsmId) -> Option<Details> {
    let lang = crate::stores::ui::i18n::ACTIVE_LOCALE.read().code();
    let info = directory::client().ok()?.by_osm(id, lang).await.ok()?;
    (info
        .merchant
        .osm_id
        .as_deref()?
        .parse::<OsmId>()
        .ok()
        .as_ref()
        == Some(id))
    .then_some(info)
}
#[component]
pub fn PlaceDetailView(
    mut place: Place,
    creator_name: String,
    naddr: Option<String>,
    #[props(default)] details: Option<Details>,
) -> Element {
    let mut updated = use_signal(|| None::<Place>);
    if let Some(newer) = updated() {
        place = newer;
    }
    let osm = place.osm();
    let is_nostr = place.coordinate().is_some();
    let extra = use_resource(use_reactive(&osm, move |osm| async move {
        if is_nostr {
            merchant(&osm?).await
        } else {
            None
        }
    }));
    // Signed places can reference any OSM element. Load missing fields in
    // parallel with BTCMap without holding up the signed content.
    let linked = use_resource(use_reactive(&osm, move |osm| async move {
        if is_nostr {
            directory::lookup(&osm?).await
        } else {
            None
        }
    }));
    if let Some(Some(public)) = &*linked.read() {
        place.fill(public);
    }
    let details = details.or_else(|| extra.read().clone().flatten());
    if let Some(p) = details.as_ref().and_then(directory::from_details) {
        place.fill(&p)
    }
    let point = place.point();
    let address = place.street_address();
    let coord = place.coordinate();
    let mut dir = MapQuery::pin(point, place.name.clone());
    dir.0.dir = true;
    let mut editing = use_signal(|| false);
    let mut show_checkin = use_signal(|| false);
    let mut checkin_note = use_signal(String::new);
    let mut checkin_paid_btc = use_signal(|| place.btcmap_match.is_some());
    let mut checkin_busy = use_signal(|| false);
    let toast = consume_toast();
    let nav = navigator();
    let owner = auth_store::get_pubkey().is_some_and(|pk| pk == place.pubkey);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let pin_ref = places::place_pin_reference(&place);
    let pin_geo = PinGeoHint::new(point.lat, point.lon);
    let primary_photo = directory::photos(&place.photos)
        .next()
        .or(place.logo_url.as_deref())
        .map(str::trim)
        .filter(|s| crate::utils::validation::is_public_media_url(s))
        .map(str::to_string);
    let rating_target = coord
        .clone()
        .or_else(|| osm.as_ref().map(ToString::to_string));
    let city_slug = place
        .address
        .as_ref()
        .and_then(|a| a.city.as_deref())
        .map(|c| {
            c.trim()
                .to_ascii_lowercase()
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());
    let profile = details
        .as_ref()
        .and_then(|d| parse_pubkey(d.nostr.as_deref()?))
        .map(|k| k.to_hex());
    let merchant_id = place.btcmap_match.as_ref().map(|m| m.id);
    let open = places::open_now(&place);
    let language = crate::stores::ui::i18n::ACTIVE_LOCALE.read().code();
    let translated_hours = details
        .as_ref()
        .and_then(|d| d.localized_opening_hours.as_ref())
        .and_then(|hours| hours.get(language));
    rsx! {
        article { class: "p-4 space-y-5 break-words",
            header { class: "space-y-1",
                div { class: "flex items-start justify-between gap-2",
                    h1 { class: "text-2xl font-bold min-w-0", "{place.name}" }
                    if let Some(c) = &coord {
                        crate::components::content_menu::ContentMenu {
                            content_type: crate::components::content_menu::ContentMenuType::Place,
                            author_pubkey: place.pubkey.clone(),
                            naddr: naddr
                                .clone()
                                .unwrap_or_else(|| places::place_naddr(&place.pubkey, &place.d_tag)),
                            event_id: (!place.id.is_empty()).then(|| place.id.clone()),
                            title: Some(place.name.clone()),
                            assertion_ref: Some(AssertionRef::Address(c.clone())),
                        }
                    }
                }
                div { class: "flex flex-wrap gap-2 text-sm text-muted-foreground",
                    if let Some(cat) = place.amenity.as_deref() {
                        span { "{places::amenity_display_name(cat)}" }
                    }
                    if let Some(cuisine) = &place.cuisine {
                        span { "· {cuisine}" }
                    }
                    if let Some(access) = &place.wheelchair {
                        span { "· Wheelchair access {access}" }
                    }
                    if let Some(true) = open {
                        span { class: "text-green-600", "Open now" }
                    } else if let Some(false) = open {
                        span { "Closed" }
                    }
                }
                if !address.is_empty() {
                    p { "{address}" }
                }
                if let Some(_c) = &coord {
                    div { class: "flex flex-wrap items-center gap-3",
                        Link {
                            class: "text-sm text-primary hover:underline",
                            to: crate::route_paths::profile(&place.pubkey),
                            "Published by {creator_name}"
                        }
                    }
                }
                if let Some(ref rt) = rating_target {
                    div { class: "pt-1",
                        EntityRatingSummary {
                            mark: RatingMark::Places,
                            target: rt.clone(),
                            target_title: Some(place.name.clone()),
                            target_event_id: (!place.id.is_empty()).then(|| place.id.clone()),
                            target_kind: Some(37515),
                            target_author_pubkey: (!place.pubkey.is_empty()).then(|| place.pubkey.clone()),
                        }
                    }
                }
            }
            if !crate::platform::http::is_full_proxy_active() {
                div { class: "flex gap-2 overflow-x-auto empty:hidden",
                    for (idx, src) in directory::photos(&place.photos)
                        .chain(place.logo_url.as_deref())
                        .filter_map(|s| place_media_image_url(s, false))
                        .enumerate()
                    {
                        ResilientImage {
                            key: "place-photo-{idx}-{src}",
                            url: src.to_string(),
                            alt: place.name.clone(),
                            class: "rounded-xl h-48 object-cover".to_string(),
                            container_class: "shrink-0 rounded-xl".to_string(),
                            reserve_aspect: false,
                            loading: "lazy".to_string(),
                        }
                    }
                    if let Some(id) = merchant_id {
                        for _ in std::iter::once(()) {
                            Storefront { key: "{id}", id }
                        }
                    }
                }
            }
            if let Some(desc) = &place.description {
                p { class: "whitespace-pre-wrap", "{desc}" }
            }
            if let Some(hours) = &place.opening_hours {
                details {
                    summary { class: "cursor-pointer font-medium", "Opening hours" }
                    if let Some(localized) = translated_hours {
                        p { class: "text-sm font-medium", "{localized}" }
                    }
                    for line in hours.split(';') {
                        p { class: "text-sm mt-1", "{line}" }
                    }
                    if let Some(tz) = &place.timezone {
                        small { "{tz}" }
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-3 text-primary text-sm",
                if let Some(site) = place.website.as_ref().filter(|s| is_valid_http_url(s)) {
                    a {
                        href: site.clone(),
                        target: "_blank",
                        rel: "noopener noreferrer",
                        "Website ↗"
                    }
                }
                if let Some(email) = details.as_ref().and_then(|d| d.email.as_ref())
                    .filter(|s| s.contains('@') && !s.contains(char::is_whitespace))
                {
                    a { href: format!("mailto:{}", urlencoding::encode(email)), "{email}" }
                }
                if let Some(tel) = &place.phone {
                    {
                        let cleaned: String = tel
                            .chars()
                            .filter(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '(' | ')' | ' '))
                            .collect();
                        let dial: String = tel
                            .chars()
                            .filter(|c| c.is_ascii_digit() || *c == '+')
                            .collect();
                        if !dial.is_empty() {
                            rsx! { a { href: "tel:{dial}", "{cleaned}" } }
                        } else {
                            rsx! { span { "{tel}" } }
                        }
                    }
                }
                if let Some(pk) = &profile {
                    Link {
                        to: crate::route_paths::profile(pk),
                        "Merchant profile"
                    }
                }
                if let Some(lud) = &place.lud16 {
                    if let Some(pk) = profile.clone().or_else(|| is_nostr.then(|| place.pubkey.clone())) {
                        Zap {
                            pk,
                            name: place.name.clone(),
                            lud: Some(lud.clone()),
                        }
                    }
                    span { "{lud}" }
                }
            }
            if let Some(m) = &place.btcmap_match {
                div { class: "flex flex-wrap items-center gap-2 rounded-xl bg-orange-500/10 p-3 text-sm",
                    strong { "₿ Bitcoin" }
                    for payment in m.payments() {
                        span { class: "bg-background px-2 py-1 rounded-lg", "{payment}" }
                    }
                    if let Some(date) = m.verified_at {
                        span { "Verified {date}" }
                    }
                    if let Some(provider) = details.as_ref().and_then(|d| d.payment_provider.as_ref()) {
                        span { "{provider}" }
                    }
                    if let Some(url) = details
                        .as_ref()
                        .and_then(|d| d.required_app_url.as_ref())
                        .filter(|u| is_valid_http_url(u))
                    {
                        a {
                            href: url.clone(),
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "Required app ↗"
                        }
                    }
                }
            }
            if !place.payment_methods.is_empty() && place.btcmap_match.is_none() {
                div { class: "flex flex-wrap items-center gap-2 rounded-xl border border-border/80 bg-muted/40 p-3 text-xs",
                    span { class: "font-semibold text-foreground", "Accepted Payments:" }
                    for pm in place.payment_methods.iter() {
                        span {
                            key: "pm-{pm}",
                            class: "px-2 py-0.5 rounded-full bg-background border border-border/70 capitalize text-foreground",
                            "{pm}"
                        }
                    }
                }
            }
            {
                #[cfg(feature = "marketplace")]
                {
                    let storefront_target = place.storefront_coord.as_ref().and_then(|c| {
                        nostr::nips::nip01::Coordinate::parse(c)
                            .ok()
                            .and_then(|coord| nostr::nips::nip19::ToBech32::to_bech32(&coord).ok())
                            .map(|naddr| crate::route_paths::shop_collection(&naddr))
                    }).or_else(|| {
                        let merchant_hex = profile.as_ref().or_else(|| is_nostr.then_some(&place.pubkey))?;
                        let npub = nostr::key::PublicKey::from_hex(merchant_hex)
                            .ok()
                            .and_then(|k| nostr::nips::nip19::ToBech32::to_bech32(&k).ok())
                            .unwrap_or_else(|| merchant_hex.clone());
                        Some(crate::route_paths::shop_storefront(&npub))
                    });
                    if place.storefront_coord.is_some() || profile.is_some() {
                        if let Some(route) = storefront_target {
                            rsx! {
                                div { class: "flex items-center justify-between gap-3 rounded-2xl border border-primary/25 bg-primary/5 p-3.5",
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        crate::components::icons::ShoppingBagIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                                        div { class: "min-w-0",
                                            p { class: "text-sm font-semibold text-foreground truncate",
                                                "Sovereign Merchant Storefront"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Browse products & menu items published by this business on Nostr."
                                            }
                                        }
                                    }
                                    Link {
                                        to: route,
                                        class: "inline-flex items-center gap-1 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition shrink-0",
                                        "Visit Store →"
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "marketplace"))]
                {
                    rsx! {}
                }
            }
            if let Some(id) = merchant_id {
                for _ in std::iter::once(()) {
                    LocalCommunity { key: "{id}", id }
                }
            }
            for _ in std::iter::once(()) {
                MiniMap {
                    key: "{point.lat}/{point.lon}",
                    point,
                    label: place.name.clone(),
                }
            }
            div { class: "flex gap-2 flex-wrap items-center",
                Link { class: ACTION, to: crate::route_paths::maps_with_query(&(dir)), "Directions" }
                if let Some(reference) = pin_ref {
                    PinSaveButton {
                        content_type: PinContentType::Location,
                        reference,
                        title: Some(place.name.clone()),
                        image: primary_photo.clone(),
                        geo: pin_geo,
                        domain_preset: Some(BoardDomainId::TripBoard),
                        label: Some("Add to Trip Board".to_string()),
                        saved_label: Some("In Trip Board".to_string()),
                    }
                }
                if has_signer {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 rounded-full bg-secondary hover:bg-accent px-3.5 py-1.5 text-xs font-semibold text-foreground transition cursor-pointer",
                        onclick: move |_| show_checkin.set(true),
                        CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                        "Check In"
                    }
                }
                if let Some(ref slug) = city_slug {
                    Link {
                        to: crate::route_paths::topic_feed(slug),
                        class: "inline-flex items-center gap-1 rounded-full border border-border hover:bg-accent px-3 py-1.5 text-xs font-medium text-foreground transition",
                        SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                        "Neighborhood #{slug}"
                    }
                }
                ExternalNavMenu {
                    point,
                    label: place.name.clone(),
                    address: (!address.is_empty()).then_some(address),
                    naddr,
                }
                if owner || !is_nostr {
                    button { class: BUTTON, onclick: move |_| editing.set(true),
                        if owner {
                            "Edit place"
                        } else {
                            "Claim / Publish"
                        }
                    }
                }
            }
            div { class: "text-xs text-muted-foreground",
                "{point.lat:.6}, {point.lon:.6}"
                if let Some(id) = place.osm() {
                    a {
                        class: "ml-2",
                        href: format!("https://www.openstreetmap.org/{}", id.to_string()[4..].replace(':', "/")),
                        target: "_blank",
                        rel: "noopener noreferrer",
                        "© OpenStreetMap contributors ↗"
                    }
                }
            }
            super::guides::SavePlace { place: place.clone() }
            for _ in std::iter::once(()) {
                UpcomingEventsAtPlace {
                    key: "events-{place.id}",
                    place_coord: is_nostr.then(|| format!("37515:{}:{}", place.pubkey, place.d_tag)),
                    geohash_5: point.hash(5),
                    geohash_8: point.hash(8),
                }
            }
            for _ in std::iter::once(()) {
                Reviews { key: "reviews-{place.id}", place: place.clone() }
            }
            if let Some(ref rt) = rating_target {
                section { class: "space-y-3 border-t border-border pt-4",
                    h2 { class: "font-bold text-lg", "Star Ratings" }
                    for _ in std::iter::once(()) {
                        EntityRatingsList {
                            key: "ratings-list-{rt}",
                            mark: RatingMark::Places,
                            target: rt.clone(),
                        }
                    }
                }
            }
            if let Some(id) = merchant_id {
                for _ in std::iter::once(()) {
                    CommunityNotes { key: "{id}", id }
                }
                crate::components::places::contributions::Contributions { id }
            }
            for _ in std::iter::once(()) {
                Tips { key: "tips-{place.id}", place: place.clone() }
            }
            if show_checkin() {
                Modal {
                    open: true,
                    size: ModalSize::Md,
                    class: "bg-background p-5 mx-4".to_string(),
                    on_close: move |_| show_checkin.set(false),
                    div { class: "space-y-4",
                        div { class: "flex items-center justify-between",
                            DialogTitle { class: "text-base font-bold flex items-center gap-2",
                                CheckCircleIcon { class: "w-5 h-5 text-emerald-500".to_string() }
                                "Check In at {place.name}"
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_checkin.set(false),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Publishes a check-in note to Nostr and logs the stop privately in your encrypted Travel Passport."
                        }
                        textarea {
                            class: "{FIELD} w-full resize-none",
                            rows: "3",
                            placeholder: "How's the vibe, coffee, or service? (optional)",
                            value: "{checkin_note}",
                            oninput: move |e| checkin_note.set(e.value()),
                        }
                        label { class: "flex items-center gap-2.5 p-3 rounded-xl border border-orange-500/25 bg-orange-500/5 cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *checkin_paid_btc.read(),
                                onchange: move |e| checkin_paid_btc.set(e.checked()),
                            }
                            BitcoinIcon { class: "w-4 h-4 text-orange-500 shrink-0".to_string() }
                            div {
                                span { class: "text-xs font-semibold text-foreground block",
                                    "I Paid With Bitcoin Here"
                                }
                                span { class: "text-[11px] text-muted-foreground",
                                    "Adds #spent-sats to support the local Bitcoin circular economy."
                                }
                            }
                        }
                        div { class: "flex justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                                disabled: *checkin_busy.read(),
                                onclick: move |_| show_checkin.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                disabled: *checkin_busy.read(),
                                onclick: {
                                    let coord_opt = coord.clone();
                                    let osm_str = osm.as_ref().map(ToString::to_string);
                                    let pname = place.name.clone();
                                    let pcity = place.address.as_ref().and_then(|a| a.city.clone());
                                    move |_| {
                                        if *checkin_busy.read() {
                                            return;
                                        }
                                        let note_val = checkin_note.read().clone();
                                        let paid = *checkin_paid_btc.read();
                                        let coord_inner = coord_opt.clone();
                                        let osm_inner = osm_str.clone();
                                        let name_inner = pname.clone();
                                        let city_inner = pcity.clone();
                                        checkin_busy.set(true);
                                        spawn(async move {
                                            let res = trip_companion_store::publish_place_checkin(
                                                coord_inner.as_deref(),
                                                osm_inner.as_deref(),
                                                point,
                                                &name_inner,
                                                city_inner,
                                                &note_val,
                                                paid,
                                            )
                                            .await;
                                            checkin_busy.set(false);
                                            match res {
                                                Ok(_) => {
                                                    checkin_note.set(String::new());
                                                    show_checkin.set(false);
                                                    toast.success(
                                                        "Checked in!".to_string(),
                                                        ToastOptions::new()
                                                            .description("Logged to Nostr & your private Travel Passport.")
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                                Err(e) => {
                                                    toast.error(
                                                        "Check-in failed".to_string(),
                                                        ToastOptions::new()
                                                            .description(e)
                                                            .duration(Duration::from_secs(3))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                        });
                                    }
                                },
                                if *checkin_busy.read() { "Posting…" } else { "Publish Check-In" }
                            }
                        }
                    }
                }
            }
            if editing() {
                PlaceEditorModal {
                    lat: point.lat,
                    lng: point.lon,
                    initial: place.clone(),
                    on_close: move |_| editing.set(false),
                    on_created: move |p: Place| {
                        editing.set(false);
                        if owner {
                            updated.set(Some(p))
                        } else {
                            nav.push(super::place_route(&p));
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn UpcomingEventsAtPlace(
    place_coord: Option<String>,
    geohash_5: Option<String>,
    geohash_8: Option<String>,
) -> Element {
    let mut events = use_signal(Vec::<crate::stores::calendar_store::UnifiedEvent>::new);
    let mut loaded = use_signal(|| false);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();
    let client_init = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&place_coord, &geohash_5, &client_init),
        move |(coord_opt, gh_opt, initialized): (Option<String>, Option<String>, bool)| {
            if !initialized {
                return;
            }
            let stamp = guard.bump();
            loaded.set(false);
            spawn(async move {
                let res = crate::stores::calendar_store::fetch_events_for_place(
                    coord_opt.as_deref(),
                    gh_opt.as_deref(),
                )
                .await;
                if guard.is_stale(stamp) {
                    return;
                }
                if let Ok(found) = res {
                    events.set(found);
                }
                loaded.set(true);
            });
        },
    ));
    let list = events.read();
    rsx! {
        div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                h3 { class: "text-sm font-semibold text-foreground", "Upcoming Events Here" }
                Link {
                    to: crate::route_paths::calendar_event_new(None, (geohash_8.clone()).as_deref(), None, None, None),
                    class: "text-xs font-medium text-primary hover:underline",
                    "+ Host Event Here"
                }
            }
            if !*loaded.read() {
                div { class: "h-12 rounded-lg bg-muted animate-pulse" }
            } else if list.is_empty() {
                p { class: "text-xs text-muted-foreground",
                    "No upcoming Nostr events listed at this venue yet."
                }
            } else {
                div { class: "space-y-1.5",
                    for ev in list.iter().take(5) {
                        crate::components::calendar::EventCardCompact {
                            key: "pl-ev-{ev.coordinate()}",
                            event: ev.clone(),
                        }
                    }
                }
            }
        }
    }
}

fn place_media_image_url(url: &str, full_proxy_active: bool) -> Option<&str> {
    if full_proxy_active {
        return None;
    }
    let trimmed = url.trim();
    crate::utils::validation::is_public_media_url(trimmed).then_some(trimmed)
}

#[component]
fn Storefront(id: u64) -> Element {
    let full_proxy_active = crate::platform::http::is_full_proxy_active();
    let images = use_resource(move || async move {
        if crate::platform::http::is_full_proxy_active() {
            return None;
        }
        directory::client().ok()?.images(id).await.ok()
    });
    if full_proxy_active {
        return rsx! {};
    }
    rsx! {
        if let Some(Some(urls)) = &*images.read() {
            for (idx, url) in urls
                .iter()
                .filter_map(|u| place_media_image_url(u, full_proxy_active))
                .enumerate()
            {
                ResilientImage {
                    key: "storefront-{idx}-{url}",
                    url: url.to_string(),
                    alt: "Storefront".to_string(),
                    class: "h-48 rounded-xl object-cover".to_string(),
                    container_class: "shrink-0 rounded-xl".to_string(),
                    reserve_aspect: false,
                    loading: "lazy".to_string(),
                }
            }
        }
    }
}
#[component]
fn CommunityNotes(id: u64) -> Element {
    let notes =
        use_resource(move || async move { directory::client().ok()?.comments(id).await.ok() });
    rsx! {
        if let Some(Some(rows)) = &*notes.read() && !rows.is_empty() {
            section { class: "space-y-2",
                h2 { class: "font-semibold", "BTCMap community notes" }
                for note in rows {
                    p { class: "bg-muted p-3 rounded-xl text-sm whitespace-pre-wrap",
                        "{note}"
                    }
                }
            }
        }
    }
}

#[component]
fn Zap(pk: String, name: String, lud: Option<String>) -> Element {
    let mut show = use_signal(|| false);
    let key = pk.clone();
    use_effect(move || profiles::queue_profile_request(key.clone()));
    let profile = profiles::get_profile_tracked(&pk);
    rsx! {
        button { class: "text-primary text-sm", onclick: move |_| show.set(true), "⚡ Zap" }
        if show() {
            ZapModal {
                recipient_pubkey: pk,
                recipient_name: name,
                lud16: lud.or_else(|| profile.as_ref()?.lud16.clone()),
                lud06: profile.and_then(|m| m.lud06),
                event_id: None,
                on_close: move |_| show.set(false),
            }
        }
    }
}
#[component]
fn Reviews(place: Place) -> Element {
    let target = place.clone();
    let data = use_resource(move || {
        let target = target.clone();
        async move {
            Ok::<_, String>(
                directory::reviews(std::slice::from_ref(&target))
                    .await?
                    .remove(&target.id)
                    .unwrap_or_default(),
            )
        }
    });
    let mut lens = use_signal(|| "All Nostr");
    let mut writing = use_signal(|| false);
    let mut sent = use_signal(|| None::<(nostr_sdk::prelude::PublicKey, PlaceReview)>);
    let _version = wot_store::WOT_VERSION.read();
    let mut rows = data
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .cloned()
        .unwrap_or_default();
    if let Some((pk, r)) = sent() {
        rows.insert(pk, r);
    }
    let own = rows
        .iter()
        .find(|(pk, _)| Some(pk.to_hex()) == auth_store::get_pubkey())
        .map(|(_, r)| r.clone());
    rows.retain(|pk, _| match lens() {
        "Following" => nostr_client::is_following_cached(&pk.to_hex()),
        "Web of Trust" => wot_store::is_known_or_trusted(&pk.to_hex()),
        _ => true,
    });
    let score = rows.values().map(|r| r.rating * 5.).sum::<f64>() / rows.len().max(1) as f64;
    rsx! {
        section { class: "space-y-3 border-t border-border pt-4",
            div { class: "flex gap-3 items-center",
                h2 { class: "font-bold text-lg", "Reviews" }
                if !rows.is_empty() {
                    span { class: "font-semibold text-amber-600", "★ {score:.1} ({rows.len()})" }
                }
                button {
                    class: "{BUTTON} ml-auto",
                    onclick: move |_| writing.toggle(),
                    if writing() {
                        "Cancel"
                    } else if own.is_some() {
                        "Edit review"
                    } else {
                        "Write review"
                    }
                }
            }
            div { class: "flex gap-2 flex-wrap",
                for option in ["Following", "Web of Trust", "All Nostr"] {
                    button {
                        class: if lens() == option { ACTION } else { BUTTON },
                        onclick: move |_| lens.set(option),
                        "{option}"
                    }
                }
            }
            if writing() {
                ReviewForm {
                    place,
                    initial: own,
                    on_sent: move |event| {
                        sent.set(Some(event));
                        writing.set(false)
                    },
                }
            }
            if matches!(&*data.read(), Some(Err(_))) {
                p { "Reviews unavailable" }
            } else if data.read().is_none() {
                p { "Loading reviews…" }
            } else if rows.is_empty() {
                p { class: "text-sm text-muted-foreground", "No reviews in this group yet." }
            }
            for (pk, review) in rows {
                {
                    let key = pk.to_hex();
                    let label = profiles::get_profile_tracked(&key)
                        .as_ref()
                        .and_then(profiles::display_name_or_name)
                        .unwrap_or_else(|| format_npub_short(&key));
                    rsx! {
                        div { key: "{key}", class: "space-y-2 py-3 border-b border-border",
                            div { class: "flex items-center gap-3",
                                span { class: "text-amber-600", {format!("★ {:.1}", review.rating * 5.)} }
                                Link {
                                    class: "font-medium",
                                    to: crate::route_paths::profile(&key),
                                    "{label}"
                                }
                                Zap { pk: key, name: label, lud: None }
                            }
                            div { class: "flex gap-2 flex-wrap text-xs",
                                for (aspect, value) in review.aspects {
                                    span { {format!("{aspect} {:.1}", value * 5.)} }
                                }
                            }
                            p { class: "whitespace-pre-wrap", "{review.text}" }
                            if !crate::platform::http::is_full_proxy_active() {
                                div { class: "flex gap-2 overflow-x-auto scrollbar-hide pb-0.5",
                                    for (idx, src) in directory::photos(&review.photos)
                                        .filter_map(|s| place_media_image_url(s, false))
                                        .enumerate()
                                    {
                                        ResilientImage {
                                            key: "review-photo-{idx}-{src}",
                                            url: src.to_string(),
                                            alt: "Review photo".to_string(),
                                            class: "rounded-xl h-32".to_string(),
                                            container_class: "shrink-0 rounded-xl".to_string(),
                                            reserve_aspect: false,
                                            loading: "lazy".to_string(),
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
}
#[component]
fn ReviewForm(
    place: Place,
    initial: Option<PlaceReview>,
    on_sent: EventHandler<(nostr_sdk::prelude::PublicKey, PlaceReview)>,
) -> Element {
    let mut review = use_signal(|| {
        let mut r = initial.unwrap_or_else(|| PlaceReview {
            coordinate: None,
            osm: None,
            rating: 0.,
            aspects: Default::default(),
            text: String::new(),
            photos: vec![],
        });
        r.coordinate = place.coordinate();
        r.osm = place.osm();
        r
    });
    let point = place.point();
    let mut busy = use_signal(|| false);
    let mut error = use_signal(String::new);
    rsx! {
        div { class: "rounded-xl bg-muted p-3 space-y-2",
            for aspect in ["Overall", "quality", "service", "value", "atmosphere"] {
                {
                    let selected = if aspect == "Overall" {
                        review.read().rating
                    } else {
                        review.read().aspects.get(aspect).copied().unwrap_or_default()
                    };
                    rsx! {
                        div { class: "flex items-center gap-1",
                            span { class: "w-24 capitalize text-sm", "{aspect}" }
                            for i in 1..=5 {
                                button {
                                    class: if f64::from(i) <= (selected * 5. + 1e-6) { "text-amber-500 text-2xl" } else { "text-muted-foreground text-2xl" },
                                    aria_label: "{aspect} {i} stars",
                                    onclick: move |_| {
                                        let mut r = review.write();
                                        let v = f64::from(i) / 5.;
                                        if aspect == "Overall" {
                                            r.rating = v
                                        } else if selected == v {
                                            r.aspects.remove(aspect);
                                        } else {
                                            r.aspects.insert(aspect.into(), v);
                                        }
                                    },
                                    "★"
                                }
                            }
                        }
                    }
                }
            }
            textarea {
                class: "{FIELD} w-full",
                placeholder: "What was your experience?",
                value: review.read().text.clone(),
                oninput: move |e| review.write().text = e.value(),
            }
            MediaUploader {
                button_label: "Add photo".to_string(),
                accept: "image/*",
                on_upload: move |url: String| review.write().photos.push(vec![format!("url {url}")]),
            }
            for i in 0..review.read().photos.len() {
                button {
                    class: BUTTON,
                    onclick: move |_| {
                        review.write().photos.remove(i);
                    },
                    "Remove photo {i+1}"
                }
            }
            if !error().is_empty() {
                p { class: "text-destructive", "{error}" }
            }
            button {
                class: ACTION,
                disabled: busy() || review.read().rating == 0.,
                onclick: move |_| async move {
                    let r = review();
                    let Some(builder) = r.builder(Some(point)) else { return };
                    busy.set(true);
                    let result = publish_queue::enqueue_builder(
                            builder,
                            QueueEventType::Other("place review".into()),
                        )
                        .await;
                    busy.set(false);
                    match result {
                        Ok(e) => on_sent.call((e.pubkey, r)),
                        Err(e) => error.set(e),
                    }
                },
                "Publish review"
            }
        }
    }
}
#[component]
fn Tips(place: Place) -> Element {
    let mut text = use_signal(String::new);
    let mut reply = use_signal(|| None::<nostr_sdk::prelude::Event>);
    let mut error = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let coord = place.coordinate();
    let osm = place.osm().map(|id| id.to_string());
    let filters = [('A', coord.clone()), ('I', osm.clone())]
        .into_iter()
        .filter_map(|(k, v)| {
            Some(
                Filter::new()
                    .kind(Kind::Custom(1111))
                    .custom_tag(SingleLetterTag::from_char(k).ok()?, v?)
                    .limit(100),
            )
        })
        .collect::<Vec<_>>();
    let mut notes =
        use_resource(move || nostr_client::fetch(filters.clone(), nostr_client::FetchProfile::Ui));
    let (root, child, kind, anchor) = if let Some(c) = coord {
        ("A", "a", "37515", c)
    } else {
        ("I", "i", "osm", osm.unwrap_or_default())
    };
    rsx! {
        section { class: "space-y-3",
            h2 { class: "font-semibold", "Tips and questions" }
            if let Some(Ok(items)) = &*notes.read() {
                for note in items {
                    div { key: "{note.id}", class: "rounded-xl p-3 bg-muted",
                        Link {
                            class: "text-primary text-sm",
                            to: crate::route_paths::profile(&(note.pubkey.to_hex())),
                            "{format_npub_short(&note.pubkey.to_hex())}"
                        }
                        p { class: "whitespace-pre-wrap", "{note.content}" }
                        button {
                            class: "text-xs text-primary",
                            onclick: {
                                let note = note.clone();
                                move |_| reply.set(Some(note.clone()))
                            },
                            "Reply"
                        }
                    }
                }
            }
            if let Some(note) = reply() {
                div { class: "rounded-xl bg-muted p-2 text-sm",
                    button {
                        class: "text-primary",
                        onclick: move |_| reply.set(None),
                        "Cancel reply"
                    }
                    p { class: "line-clamp-2", "{note.content}" }
                }
            }
            textarea {
                class: "{FIELD} w-full",
                placeholder: "Ask a question or share a tip",
                value: "{text}",
                oninput: move |e| text.set(e.value()),
            }
            if !error().is_empty() {
                p { class: "text-destructive", "{error}" }
            }
            button {
                class: BUTTON,
                disabled: busy() || text().trim().is_empty(),
                onclick: move |_| {
                    let tags = if let Some(parent) = reply() {
                        // A reply to a pre-claim OSM tip stays in the original thread.
                        let mut tags = parent
                            .tags
                            .iter()
                            .filter(|t| {
                                matches!(
                                    t.as_slice().first().map(String::as_str),
                                    Some("A" | "K" | "I" | "P")
                                )
                            })
                            .cloned()
                            .collect::<Vec<_>>();
                        tags.extend([
                            Tag::custom(
                                "e",
                                [parent.id.to_hex(), String::new(), parent.pubkey.to_hex()],
                            ),
                            Tag::custom("k", ["1111"]),
                            Tag::public_key(parent.pubkey),
                        ]);
                        tags
                    } else {
                        let mut tags = vec![
                            Tag::custom(root, [anchor.as_str()]),
                            Tag::custom("K", [kind]),
                            Tag::custom(child, [anchor.as_str()]),
                            Tag::custom("k", [kind]),
                        ];
                        if root == "A" {
                            tags.push(Tag::custom("P", [place.pubkey.as_str()]));
                            tags.push(Tag::custom("p", [place.pubkey.as_str()]));
                        }
                        tags
                    };
                    let builder = EventBuilder::new(Kind::Custom(1111), text()).tags(tags);
                    error.set(String::new());
                    busy.set(true);
                    async move {
                        let result = publish_queue::enqueue_builder(
                                builder,
                                QueueEventType::Other("place tip".into()),
                            )
                            .await;
                        busy.set(false);
                        match result {
                            Ok(_) => {
                                text.set(String::new());
                                reply.set(None);
                                notes.restart()
                            }
                            Err(e) => error.set(e),
                        }
                    }
                },
                if reply().is_some() {
                    "Post reply"
                } else {
                    "Post tip"
                }
            }
        }
    }
}

#[component]
fn LocalCommunity(id: u64) -> Element {
    let areas =
        use_resource(
            move || async move { directory::client().ok()?.place_communities(id).await.ok() },
        );
    rsx! {
        if let Some(Some(rows)) = &*areas.read() {
            for row in rows {
                {
                    let name = row.tags.get("name").and_then(|v| v.as_str()).unwrap_or(&row.alias);
                    let contact = row
                        .tags
                        .get("contact:nostr")
                        .and_then(|v| v.as_str())
                        .and_then(parse_pubkey);
                    rsx! {
                        div { class: "rounded-xl bg-muted p-3 text-sm",
                            p { class: "text-muted-foreground", "Local Bitcoin community" }
                            a {
                                class: "font-medium",
                                href: format!("https://btcmap.org/community/{}", urlencoding::encode(&row.alias)),
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{name} ↗"
                            }
                            if let Some(pk) = contact {
                                Link {
                                    class: "ml-2 text-primary",
                                    to: crate::route_paths::profile(&(pk.to_hex())),
                                    "Nostr profile"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::place_media_image_url;

    #[test]
    fn place_media_image_url_enforces_proxy_wall_and_public_https() {
        assert_eq!(
            place_media_image_url("https://api.btcmap.org/v4/places/1/images/2", false),
            Some("https://api.btcmap.org/v4/places/1/images/2")
        );
        assert_eq!(
            place_media_image_url("https://api.btcmap.org/v4/places/1/images/2", true),
            None
        );
        for rejected in [
            "http://api.btcmap.org/v4/places/1/images/2",
            "file:///etc/passwd",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
            "blob:https://api.btcmap.org/abc",
            "https://127.0.0.1/img.jpg",
            "https://localhost/img.jpg",
            "https://10.0.0.1/img.jpg",
            "https://user:pw@api.btcmap.org/img.jpg",
        ] {
            assert_eq!(
                place_media_image_url(rejected, false),
                None,
                "{rejected} must be rejected"
            );
        }
    }
}
