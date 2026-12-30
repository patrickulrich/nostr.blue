//! Dedicated Event Market v2 Composer (`/marketplace/events/new`).
//!
//! Creates a paired NIP-52 time-based event (`kind 31923`) and an Open Markets v2
//! Event Market Roster (`kind 30409`) with structured per-vendor handoff modes
//! (`merchant_present` vs `organizer_handoff`), booth labels, optional organizer
//! fee terms, GPS geohashing, and Blossom banner upload.

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerMediaItem, ComposerMediaTray, ComposerShell,
    ComposerTagChips, ComposerWidth,
};
use crate::components::icons::{MapPinIcon, PlusIcon, TrashIcon};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{auth_store, shop_store};
use crate::stores::shop_store::EventMarketFormData;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::prelude::{FromBech32, PublicKey};
use nostrblue_protocol::nip99_commerce::{
    is_valid_fee_lightning_address, EventMarketOrganizerFee, EventPickupHandoffMode,
};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
struct VendorDraftRow {
    pubkey_hex: String,
    handoff_mode: EventPickupHandoffMode,
    booth_label: String,
}

#[component]
pub fn ShopEventNew() -> Element {
    let navigator = use_navigator();
    let mut title = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut location = use_signal(String::new);
    let mut geohash = use_signal(String::new);
    let mut locating = use_signal(|| false);
    let mut pickup_instructions = use_signal(|| "Present your order pickup claim code at the vendor booth.".to_string());
    let mut days_from_now = use_signal(|| "7".to_string());
    let mut duration_hours = use_signal(|| "6".to_string());
    let banner_items = use_signal(Vec::<ComposerMediaItem>::new);
    let topics = use_signal(|| vec!["event-market".to_string()]);

    // v2 Vendor Roster Builder
    let mut vendor_input = use_signal(String::new);
    let mut vendor_error = use_signal(|| Option::<String>::None);
    let mut vendors = use_signal(Vec::<VendorDraftRow>::new);

    // Optional Organizer Fee (Open Markets v2: bps, min_fee_sats floor, Lightning address, optional expiry)
    let mut has_fee = use_signal(|| false);
    let mut fee_bps = use_signal(String::new);
    let mut fee_min_sats = use_signal(String::new);
    let mut fee_lightning_address = use_signal(String::new);
    let mut fee_expiry_days = use_signal(String::new);

    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    let my_pubkey_lower = auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase());

    let fee_validation_error: Option<String> = if *has_fee.read() {
        let raw_bps = fee_bps.read();
        let bps_str = raw_bps.trim();
        let parsed_bps = if bps_str.is_empty() {
            Ok(0u32)
        } else {
            bps_str.parse::<u32>()
        };
        let raw_min = fee_min_sats.read();
        let min_str = raw_min.trim();
        let parsed_min = if min_str.is_empty() {
            Ok(0u64)
        } else {
            min_str.parse::<u64>()
        };
        let raw_exp = fee_expiry_days.read();
        let exp_str = raw_exp.trim();
        let parsed_exp = if exp_str.is_empty() {
            Ok(None)
        } else {
            exp_str.parse::<u64>().map(Some)
        };
        let addr_raw = fee_lightning_address.read();
        let addr = addr_raw.trim();

        match (parsed_bps, parsed_min, parsed_exp) {
            (Err(_), _, _) => Some("Fee basis points must be an integer between 0 and 10,000.".into()),
            (Ok(b), _, _) if b > 10_000 => Some("Fee basis points cannot exceed 10,000 (100%).".into()),
            (_, Err(_), _) => Some("Minimum fee floor must be a non-negative integer in sats.".into()),
            (_, _, Err(_)) | (_, _, Ok(Some(0))) => {
                Some("Fee expiry must be a positive number of days (or leave blank).".into())
            }
            (Ok(b), Ok(m), Ok(_)) if (b > 0 || m > 0) && !is_valid_fee_lightning_address(addr) => {
                Some("Active organizer fee requires a valid Lightning address (e.g., host@example.com).".into())
            }
            _ => None,
        }
    } else {
        None
    };

    let form_hash = use_memo(move || {
        let b = banner_items
            .read()
            .first()
            .map(|i| i.url.clone())
            .unwrap_or_default();
        let vs = vendors
            .read()
            .iter()
            .map(|v| format!("{}:{}:{}", v.pubkey_hex, v.handoff_mode.as_str(), v.booth_label))
            .collect::<Vec<_>>()
            .join("|");
        let fee_flag = if *has_fee.read() { "1" } else { "0" };
        calculate_multi_hash(&[
            &title.read(),
            &summary.read(),
            &description.read(),
            &location.read(),
            &geohash.read(),
            &pickup_instructions.read(),
            &days_from_now.read(),
            &duration_hours.read(),
            &b,
            &vs,
            fee_flag,
            &fee_bps.read(),
            &fee_min_sats.read(),
            &fee_lightning_address.read(),
            &fee_expiry_days.read(),
        ])
    });
    let unsaved = use_unsaved_changes(form_hash);

    let can_submit = !*publishing.read()
        && !title.read().trim().is_empty()
        && fee_validation_error.is_none();

    let handle_submit = use_callback(move |_: ()| {
        if *publishing.peek() {
            return;
        }
        let days = days_from_now.read().trim().parse::<u64>().unwrap_or(7);
        let hours = duration_hours
            .read()
            .trim()
            .parse::<u64>()
            .unwrap_or(6)
            .max(1);
        let now_ts = crate::platform::timestamp::now_secs();
        let start_ts = now_ts.saturating_add(days.saturating_mul(86_400));
        let end_ts = start_ts.saturating_add(hours.saturating_mul(3600));

        let self_pk_lower = auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase());
        let mut merchant_pubkeys = Vec::new();
        let mut merchant_handoff_modes = HashMap::new();
        let mut merchant_booth_labels = HashMap::new();
        for row in vendors.read().iter() {
            let pk_lower = row.pubkey_hex.trim().to_ascii_lowercase();
            // Open Markets v2 disallows self-selling organizer_handoff
            let safe_mode = if self_pk_lower.as_deref() == Some(pk_lower.as_str())
                && row.handoff_mode == EventPickupHandoffMode::OrganizerHandoff
            {
                EventPickupHandoffMode::MerchantPresent
            } else {
                row.handoff_mode
            };
            merchant_pubkeys.push(pk_lower.clone());
            merchant_handoff_modes.insert(pk_lower.clone(), safe_mode);
            if !row.booth_label.trim().is_empty() {
                merchant_booth_labels.insert(pk_lower, row.booth_label.trim().to_string());
            }
        }

        let organizer_fee = if *has_fee.read() {
            let raw_bps = fee_bps.read();
            let bps_str = raw_bps.trim();
            let bps = if bps_str.is_empty() {
                0u32
            } else {
                match bps_str.parse::<u32>() {
                    Ok(v) if v <= 10_000 => v,
                    _ => {
                        error.set(Some(
                            "Fee basis points must be an integer between 0 and 10,000.".into(),
                        ));
                        return;
                    }
                }
            };
            let raw_min = fee_min_sats.read();
            let min_str = raw_min.trim();
            let min_sats = if min_str.is_empty() {
                0u64
            } else {
                match min_str.parse::<u64>() {
                    Ok(v) => v,
                    Err(_) => {
                        error.set(Some(
                            "Minimum fee floor must be a non-negative integer in sats.".into(),
                        ));
                        return;
                    }
                }
            };
            let raw_exp = fee_expiry_days.read();
            let exp_str = raw_exp.trim();
            let expires_at = if exp_str.is_empty() {
                None
            } else {
                match exp_str.parse::<u64>() {
                    Ok(d) if d > 0 => Some(now_ts.saturating_add(d.saturating_mul(86_400))),
                    _ => {
                        error.set(Some(
                            "Fee expiry must be a positive number of days (or leave blank).".into(),
                        ));
                        return;
                    }
                }
            };
            let addr = fee_lightning_address.read().trim().to_ascii_lowercase();
            let candidate = EventMarketOrganizerFee {
                state: "active".to_string(),
                fee_bps: Some(bps),
                min_fee_sats: Some(min_sats),
                lightning_address: (!addr.is_empty()).then_some(addr),
                expires_at,
            };
            match candidate.validate() {
                Ok(valid) => Some(valid),
                Err(msg) => {
                    error.set(Some(msg));
                    return;
                }
            }
        } else {
            None
        };

        let banner = banner_items.read().first().map(|m| m.url.clone());
        let gh = {
            let g = geohash.read().trim().to_ascii_lowercase();
            (!g.is_empty()).then_some(g)
        };

        let payload = EventMarketFormData {
            title: title.read().clone(),
            summary: summary.read().clone(),
            description: description.read().clone(),
            banner,
            location: location.read().clone(),
            geohash: gh,
            pickup_instructions: pickup_instructions.read().clone(),
            start_timestamp: start_ts,
            end_timestamp: end_ts,
            merchant_pubkeys,
            merchant_handoff_modes,
            merchant_booth_labels,
            organizer_fee,
            topics: topics.read().clone(),
        };

        publishing.set(true);
        error.set(None);
        spawn(async move {
            match shop_store::publish_event_market(payload).await {
                Ok(naddr) => {
                    unsaved.mark_saved(*form_hash.peek());
                    if !naddr.is_empty() {
                        navigator.push(crate::route_paths::shop_event_detail(&(naddr)));
                    } else {
                        navigator.push(crate::route_paths::shop_events());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            publishing.set(false);
        });
    });

    rsx! {
        document::Title { "Host Event Market · Marketplace · nostr.blue" }
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: "Host an Event Market".to_string(),
            subtitle: Some("Open Markets v2 (Kind 30409 + NIP-52 Calendar 31923)".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::shop_events().into()),
            submit_label: "Publish Event Market".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *publishing.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Event Overview".to_string()),

                ComposerField { label: "Event Name".to_string(), required: true,
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "e.g., Austin Bitcoin Farmers Market",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }

                ComposerField { label: "Short Summary".to_string(),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "Local artisans, coffee, hardware wallets, and live demos",
                        value: "{summary}",
                        oninput: move |e| summary.set(e.value()),
                    }
                }

                ComposerField { label: "Description & Schedule Notes".to_string(),
                    textarea {
                        class: "w-full h-24 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-y",
                        placeholder: "Parking details, booth map, check-in hours...",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }

                ComposerField { label: "Cover Banner (optional)".to_string(),
                    ComposerMediaTray {
                        items: banner_items,
                        accept: "image/*",
                        allow_multiple: false,
                        button_label: "Upload event banner".to_string(),
                    }
                }
            }

            ComposerCard {
                title: Some("Schedule, Venue & Pickup".to_string()),

                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                    ComposerField { label: "Starts in (days from now)".to_string(),
                        input {
                            r#type: "number",
                            min: "0",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                            value: "{days_from_now}",
                            oninput: move |e| days_from_now.set(e.value()),
                        }
                    }
                    ComposerField { label: "Duration (hours)".to_string(),
                        input {
                            r#type: "number",
                            min: "1",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                            value: "{duration_hours}",
                            oninput: move |e| duration_hours.set(e.value()),
                        }
                    }
                }

                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                    ComposerField { label: "Venue / City".to_string(),
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                            placeholder: "e.g., East Austin Commons, Austin TX",
                            value: "{location}",
                            oninput: move |e| location.set(e.value()),
                        }
                    }
                    ComposerField { label: "Geohash for Maps / Near Me".to_string(),
                        div { class: "flex gap-1.5",
                            input {
                                r#type: "text",
                                class: "flex-1 px-3 py-2.5 bg-background border border-border rounded-xl text-sm font-mono",
                                placeholder: "e.g., 9v6k",
                                value: "{geohash}",
                                oninput: move |e| geohash.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: *locating.read(),
                                class: "px-3 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium inline-flex items-center gap-1 cursor-pointer shrink-0",
                                onclick: move |_| {
                                    locating.set(true);
                                    spawn(async move {
                                        if let Ok((lat, lon)) = crate::platform::geolocation::get_current_position().await {
                                            if let Ok(gh) = geohash::encode(geohash::Coord { x: lon, y: lat }, 5) {
                                                geohash.set(gh);
                                            }
                                            if location.peek().trim().is_empty()
                                                && let Ok(Some(city)) = nostrblue_services_api::geocoding::reverse_geocode_city(lat, lon).await
                                            {
                                                let lbl = city.city.filter(|c| !c.trim().is_empty()).unwrap_or(city.display_name);
                                                location.set(lbl);
                                            }
                                        }
                                        locating.set(false);
                                    });
                                },
                                MapPinIcon { class: "w-3.5 h-3.5" }
                                if *locating.read() { "..." } else { "GPS" }
                            }
                        }
                    }
                }

                ComposerField { label: "Buyer Pickup Instructions".to_string(),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                        value: "{pickup_instructions}",
                        oninput: move |e| pickup_instructions.set(e.value()),
                    }
                }

                ComposerField { label: "Topics".to_string(),
                    ComposerTagChips {
                        tags: topics,
                        placeholder: "event-market, bitcoin, farmers-market…".to_string(),
                    }
                }
            }

            // Event Markets v2 Vendor Roster Builder
            ComposerCard {
                title: Some("Vendor Roster (v2)".to_string()),
                description: Some("Add participating merchants (you are automatically included). Configure each vendor's pickup handoff mode and booth label. After publishing, grant v2 kind-3841 authorizations from the event detail screen.".to_string()),

                div { class: "flex gap-2",
                    input {
                        r#type: "text",
                        class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                        placeholder: "Paste merchant npub1... or 64-char hex pubkey",
                        value: "{vendor_input}",
                        oninput: move |e| {
                            vendor_input.set(e.value());
                            vendor_error.set(None);
                        },
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3.5 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 cursor-pointer shrink-0",
                        onclick: move |_| {
                            let raw = vendor_input.read().trim().to_string();
                            if raw.is_empty() {
                                return;
                            }
                            match PublicKey::from_bech32(&raw).or_else(|_| PublicKey::from_hex(&raw)) {
                                Ok(pk) => {
                                    let hex = pk.to_hex().to_ascii_lowercase();
                                    if !vendors.peek().iter().any(|v| v.pubkey_hex == hex) {
                                        vendors.write().push(VendorDraftRow {
                                            pubkey_hex: hex,
                                            handoff_mode: EventPickupHandoffMode::MerchantPresent,
                                            booth_label: String::new(),
                                        });
                                    }
                                    vendor_input.set(String::new());
                                    vendor_error.set(None);
                                }
                                Err(_) => {
                                    vendor_error.set(Some("Invalid npub or hex public key.".to_string()));
                                }
                            }
                        },
                        PlusIcon { class: "w-3.5 h-3.5" }
                        "Add Vendor"
                    }
                }

                if let Some(ref verr) = *vendor_error.read() {
                    p { class: "text-xs text-destructive", "{verr}" }
                }

                if !vendors.read().is_empty() {
                    div { class: "space-y-2 pt-1",
                        for (idx, row) in vendors.read().iter().enumerate() {
                            {
                                let is_self_row = my_pubkey_lower
                                    .as_deref()
                                    .is_some_and(|me| me == row.pubkey_hex);
                                rsx! {
                                    div {
                                        key: "vr-{row.pubkey_hex}",
                                        class: "grid grid-cols-12 gap-2 items-center p-2.5 rounded-xl bg-muted/30 border border-border/70 text-xs",
                                        div { class: "col-span-4 min-w-0",
                                            span { class: "block font-mono font-medium text-foreground truncate",
                                                "{format_npub_short(&row.pubkey_hex)}"
                                            }
                                            if is_self_row {
                                                span { class: "text-[10px] text-muted-foreground", "Organizer (booth only)" }
                                            }
                                        }
                                        select {
                                            class: "col-span-4 px-2 py-1.5 rounded-lg border border-border bg-background text-xs",
                                            value: if is_self_row { "merchant_present" } else { row.handoff_mode.as_str() },
                                            onchange: move |e| {
                                                if let Some(slot) = vendors.write().get_mut(idx) {
                                                    slot.handoff_mode = if is_self_row {
                                                        EventPickupHandoffMode::MerchantPresent
                                                    } else {
                                                        EventPickupHandoffMode::from_str_lossy(&e.value())
                                                    };
                                                }
                                            },
                                            option { value: "merchant_present", "Vendor Booth" }
                                            if !is_self_row {
                                                option { value: "organizer_handoff", "Organizer Handoff" }
                                            }
                                        }
                                        input {
                                            r#type: "text",
                                            class: "col-span-3 px-2 py-1.5 rounded-lg border border-border bg-background text-xs",
                                            placeholder: "Booth / Table",
                                            value: "{row.booth_label}",
                                            oninput: move |e| {
                                                if let Some(slot) = vendors.write().get_mut(idx) {
                                                    slot.booth_label = e.value();
                                                }
                                            },
                                        }
                                        button {
                                            r#type: "button",
                                            class: "col-span-1 p-1 text-muted-foreground hover:text-destructive cursor-pointer flex justify-center",
                                            onclick: move |_| {
                                                vendors.write().remove(idx);
                                            },
                                            TrashIcon { class: "w-3.5 h-3.5" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Optional Organizer Fee Disclosure (Open Markets v2)
            ComposerCard {
                title: Some("Organizer Fee Terms (Optional)".to_string()),
                label { class: "flex items-center gap-2 text-xs font-medium text-foreground cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "rounded border-border",
                        checked: *has_fee.read(),
                        onchange: move |evt| has_fee.set(evt.checked()),
                    }
                    span { "Declare organizer fee terms on the roster" }
                }
                if *has_fee.read() {
                    div { class: "space-y-3 pt-2 text-xs",
                        p { class: "text-[11px] text-muted-foreground",
                            "Formula: max(ceil(subtotal × bps / 10,000), min sats). Setting both to 0 publishes disabled fee terms."
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            ComposerField { label: "Fee Rate (basis points, 100 = 1%)".to_string(),
                                input {
                                    r#type: "number",
                                    min: "0",
                                    max: "10000",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono",
                                    placeholder: "e.g., 250",
                                    value: "{fee_bps}",
                                    oninput: move |e| fee_bps.set(e.value()),
                                }
                            }
                            ComposerField { label: "Minimum Fee Floor (sats)".to_string(),
                                input {
                                    r#type: "number",
                                    min: "0",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono",
                                    placeholder: "e.g., 500",
                                    value: "{fee_min_sats}",
                                    oninput: move |e| fee_min_sats.set(e.value()),
                                }
                            }
                            ComposerField { label: "Organizer Lightning Address".to_string(),
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono",
                                    placeholder: "host@example.com",
                                    value: "{fee_lightning_address}",
                                    oninput: move |e| fee_lightning_address.set(e.value()),
                                }
                            }
                            ComposerField { label: "Fee Expiry (days from now, optional)".to_string(),
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono",
                                    placeholder: "Optional (no expiry)",
                                    value: "{fee_expiry_days}",
                                    oninput: move |e| fee_expiry_days.set(e.value()),
                                }
                            }
                        }
                        if let Some(ref ferr) = fee_validation_error {
                            p { class: "text-xs text-destructive font-medium", "{ferr}" }
                        }
                    }
                }
            }
        }
    }
}
