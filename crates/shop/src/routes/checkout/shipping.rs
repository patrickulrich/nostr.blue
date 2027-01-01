//! Checkout Step 2: Encrypted Shopper Presets, Address Entry, Scoped Weight-Banded
//! Policies & Destination/Product-Authorized Flat Shipping Selection (`P1-23`, `P1-116`,
//! `P1-117`, `P1-143`, `P1-168`).

use super::state::{
    build_shipping_pricing_rates, eligible_flat_shipping_options_for_merchant,
    eligible_policies_for_merchant, is_shipped_physical_item, quote_error_label,
    quote_merchant_shipping_policy, resolve_merchant_shipping, CheckoutFormState,
    CheckoutFormStateStoreExt, CheckoutStep, MerchantShippingQuote,
};
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, LockIcon, PlusIcon, TrashIcon,
};
use crate::services::payments::asset::PaymentAsset;
use crate::stores::profiles;
use crate::stores::shop_store::{
    self, canonicalize_shipping_coord, CheckoutPreflightReport, SavedShippingAddress,
};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
use crate::utils::nip99::{CartItem, ShippingService};
use dioxus::prelude::*;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::nip99_commerce::{
    is_valid_iso_country_code, shipping_dimension_warnings, ISO_COUNTRIES,
};
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn format_asset_minor(asset: PaymentAsset, minor: u64) -> String {
    match asset {
        PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(minor)),
        PaymentAsset::BchSats => format_bch_auto(minor),
        PaymentAsset::ScrupleGrains => format_scruple_auto(minor),
    }
}

#[component]
pub fn ShippingStep(
    active_items: Vec<CartItem>,
    effective_asset: PaymentAsset,
    preflight: Option<CheckoutPreflightReport>,
) -> Element {
    let toast = consume_toast();
    let form = use_context::<Store<CheckoutFormState>>();
    let mut preset_label = use_signal(|| "Home".to_string());
    let mut saving_preset = use_signal(|| false);

    let presets = shop_store::SHOPPER_PRESETS.read().clone();
    let grouped = shop_store::group_cart_by_merchant(&active_items);
    let destination = form.read().destination();
    let rates = build_shipping_pricing_rates();

    // Auto-populate default saved preset reactively once SHOPPER_PRESETS hydrates (`P1-168`).
    use_effect(move || {
        let default_opt = shop_store::SHOPPER_PRESETS.read().default_address().cloned();
        let form_snap = form.peek();
        if form_snap.street1.trim().is_empty()
            && form_snap.selected_preset_id.is_none()
            && let Some(def) = default_opt
        {
            drop(form_snap);
            form.selected_preset_id().set(Some(def.id));
            form.recipient_name().set(def.recipient_name);
            form.street1().set(def.street1);
            form.street2().set(def.street2);
            form.city().set(def.city);
            form.state_region().set(def.state_region);
            form.postal_code().set(def.postal_code);
            form.country().set(def.country);
            form.phone().set(def.phone);
            form.email().set(def.email);
            form.delivery_notes().set(def.delivery_notes);
        }
    });

    // Fail-closed shipping validation across EVERY merchant in this batch (`P1-23`).
    // Track whether any merchant actually requires a street shipping address (`CM-PROD-14`:
    // Kind-30406 `service == "pickup"` and `NotRequired` do NOT require street address).
    let mut shipping_block_error: Option<String> = None;
    let mut any_merchant_requires_street_address = false;

    rsx! {
        div { class: "space-y-5",
            // ── Encrypted Shopper Presets Section ──
            section { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        LockIcon { class: "w-4 h-4 text-primary shrink-0" }
                        div {
                            h2 { class: "text-sm font-bold text-foreground", "Saved Shipping Addresses" }
                            p { class: "text-[11px] text-muted-foreground",
                                if presets.device_local_only {
                                    "Stored strictly on this device (encrypted local DB)."
                                } else {
                                    "Synced across your devices via NIP-44 self-encrypted preferences."
                                }
                            }
                        }
                    }
                    label { class: "inline-flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: presets.device_local_only,
                            onchange: move |evt| {
                                let local_only = evt.checked();
                                spawn(async move {
                                    let _ = shop_store::set_presets_device_local_only(local_only).await;
                                });
                            },
                        }
                        span { "Device-local only" }
                    }
                }

                if !presets.addresses.is_empty() {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                        for addr in presets.addresses.iter() {
                            {
                                let a = addr.clone();
                                let a_id = addr.id.clone();
                                let a_del = addr.id.clone();
                                let is_selected = form.selected_preset_id().read().as_deref() == Some(a_id.as_str());
                                rsx! {
                                    div {
                                        key: "preset-{a_id}",
                                        class: if is_selected {
                                            "rounded-xl border-2 border-primary bg-primary/8 p-3 text-xs space-y-1 transition"
                                        } else {
                                            "rounded-xl border border-border bg-background/70 hover:border-primary/40 p-3 text-xs space-y-1 transition"
                                        },
                                        div { class: "flex items-center justify-between gap-2",
                                            button {
                                                r#type: "button",
                                                class: "text-left font-semibold text-foreground flex-1 truncate cursor-pointer",
                                                onclick: move |_| {
                                                    form.selected_preset_id().set(Some(a.id.clone()));
                                                    form.recipient_name().set(a.recipient_name.clone());
                                                    form.street1().set(a.street1.clone());
                                                    form.street2().set(a.street2.clone());
                                                    form.city().set(a.city.clone());
                                                    form.state_region().set(a.state_region.clone());
                                                    form.postal_code().set(a.postal_code.clone());
                                                    form.country().set(a.country.clone());
                                                    form.phone().set(a.phone.clone());
                                                    form.email().set(a.email.clone());
                                                    form.delivery_notes().set(a.delivery_notes.clone());
                                                },
                                                "{addr.label}"
                                                if addr.is_default {
                                                    span { class: "ml-1.5 text-[10px] font-medium text-primary", "(Default)" }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Delete saved address",
                                                class: "p-1 text-muted-foreground hover:text-destructive cursor-pointer",
                                                onclick: move |_| {
                                                    let id = a_del.clone();
                                                    spawn(async move {
                                                        let _ = shop_store::remove_shipping_address(&id).await;
                                                    });
                                                },
                                                TrashIcon { class: "w-3.5 h-3.5" }
                                            }
                                        }
                                        p { class: "text-[11px] text-muted-foreground line-clamp-2 whitespace-pre-line",
                                            "{addr.format_multiline()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Structured Address Form ──
            section { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                h2 { class: "text-sm font-bold text-foreground", "Shipping Destination" }
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs",
                    div { class: "sm:col-span-2 space-y-1",
                        label { class: "font-medium text-muted-foreground", "Recipient Name *" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "Full name or pseudonym",
                            value: "{form.recipient_name()}",
                            oninput: move |e| form.recipient_name().set(e.value()),
                        }
                    }
                    div { class: "sm:col-span-2 space-y-1",
                        label { class: "font-medium text-muted-foreground", "Street Address *" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "123 Freedom Way",
                            value: "{form.street1()}",
                            oninput: move |e| form.street1().set(e.value()),
                        }
                    }
                    div { class: "sm:col-span-2 space-y-1",
                        label { class: "font-medium text-muted-foreground", "Apt / Suite (optional)" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "Unit 4B",
                            value: "{form.street2()}",
                            oninput: move |e| form.street2().set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "City *" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "Austin",
                            value: "{form.city()}",
                            oninput: move |e| form.city().set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "State / Region" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "TX or Texas",
                            value: "{form.state_region()}",
                            oninput: move |e| form.state_region().set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "Postal Code" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "78701",
                            value: "{form.postal_code()}",
                            oninput: move |e| form.postal_code().set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "Country *" }
                        {
                            let cur_country = form.country().read().trim().to_ascii_uppercase();
                            let has_custom = !cur_country.is_empty()
                                && !is_valid_iso_country_code(&cur_country);
                            rsx! {
                                select {
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground cursor-pointer",
                                    value: "{cur_country}",
                                    onchange: move |e| form.country().set(e.value().to_ascii_uppercase()),
                                    option { value: "", selected: cur_country.is_empty(), "Select country..." }
                                    if has_custom {
                                        option { value: "{cur_country}", selected: true, "{cur_country}" }
                                    }
                                    for (code, name) in ISO_COUNTRIES {
                                        option {
                                            key: "ship-ctry-{code}",
                                            value: "{code}",
                                            selected: cur_country == *code,
                                            "{name} ({code})"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "Phone (optional)" }
                        input {
                            r#type: "tel",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "+1 555-0100",
                            value: "{form.phone()}",
                            oninput: move |e| form.phone().set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "font-medium text-muted-foreground", "Email (optional)" }
                        input {
                            r#type: "email",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "buyer@example.com",
                            value: "{form.email()}",
                            oninput: move |e| form.email().set(e.value()),
                        }
                    }
                    div { class: "sm:col-span-2 space-y-1",
                        label { class: "font-medium text-muted-foreground", "Delivery Note (optional)" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                            placeholder: "Gate code, leave at porch, etc.",
                            value: "{form.delivery_notes()}",
                            oninput: move |e| form.delivery_notes().set(e.value()),
                        }
                    }
                }

                // Save current address as encrypted preset
                div { class: "pt-2 border-t border-border/60 flex flex-wrap items-center gap-2",
                    input {
                        r#type: "text",
                        class: "px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs w-36",
                        placeholder: "Preset label",
                        value: "{preset_label}",
                        oninput: move |e| preset_label.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        disabled: *saving_preset.read() || !form.read().has_minimum_address(),
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                        onclick: move |_| {
                            let snap = form.read().clone();
                            let lbl = {
                                let t = preset_label.read().trim().to_string();
                                if t.is_empty() { "Saved Address".to_string() } else { t }
                            };
                            let addr = SavedShippingAddress {
                                id: snap.selected_preset_id.unwrap_or_default(),
                                label: lbl,
                                recipient_name: snap.recipient_name,
                                street1: snap.street1,
                                street2: snap.street2,
                                city: snap.city,
                                state_region: snap.state_region,
                                postal_code: snap.postal_code,
                                country: snap.country,
                                phone: snap.phone,
                                email: snap.email,
                                delivery_notes: snap.delivery_notes,
                                is_default: true,
                            };
                            saving_preset.set(true);
                            let t = toast;
                            spawn(async move {
                                match shop_store::upsert_shipping_address(addr).await {
                                    Ok(()) => {
                                        t.success(
                                            "Saved encrypted address preset".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                    }
                                    Err(e) => {
                                        t.error(e, ToastOptions::new().duration(Duration::from_secs(3)));
                                    }
                                }
                                saving_preset.set(false);
                            });
                        },
                        PlusIcon { class: "w-3.5 h-3.5" }
                        if *saving_preset.read() { "Saving..." } else { "Save Address Preset" }
                    }
                }
            }

            // ── Per-Merchant Shipping Quotes (Exclusive Scoped Policy XOR Authorized Flat Option) ──
            for (merchant_pk, m_items) in grouped.iter() {
                {
                    let pk_lower = merchant_pk.to_ascii_lowercase();
                    let auth = preflight
                        .as_ref()
                        .and_then(|r| r.merchant_authorities.get(&pk_lower));
                    let name = auth
                        .and_then(|a| a.live_profile_name.clone())
                        .or_else(|| {
                            profiles::get_profile_tracked(merchant_pk)
                                .and_then(|p| p.display_name.or(p.name))
                                .filter(|s| !s.trim().is_empty())
                        })
                        .unwrap_or_else(|| format_npub_short(merchant_pk));

                    let shipped_items: Vec<&CartItem> = m_items
                        .iter()
                        .filter(|i| is_shipped_physical_item(i))
                        .collect();
                    let shipped_owned: Vec<CartItem> =
                        shipped_items.iter().map(|i| (*i).clone()).collect();
                    let shipped_naddrs: Vec<String> = shipped_items
                        .iter()
                        .map(|i| i.product.naddr.clone())
                        .collect();

                    let eligible_policies = auth
                        .map(|a| eligible_policies_for_merchant(&shipped_items, a))
                        .unwrap_or_default();
                    let eligible_flats = auth
                        .map(|a| eligible_flat_shipping_options_for_merchant(&shipped_items, a, &destination))
                        .unwrap_or_default();

                    let resolved = resolve_merchant_shipping(
                        m_items,
                        auth,
                        &destination,
                        &rates,
                        effective_asset,
                    );

                    // Consistent canonical `30406:` coordinate currently selected across all shipped items
                    let active_selected_coord: Option<String> = match &resolved {
                        MerchantShippingQuote::Policy { policy_coord, .. } => Some(policy_coord.clone()),
                        MerchantShippingQuote::Flat { option_coord, .. } => Some(option_coord.clone()),
                        _ => {
                            let coords: Vec<Option<String>> = shipped_items
                                .iter()
                                .map(|i| {
                                    i.selected_shipping
                                        .as_deref()
                                        .and_then(canonicalize_shipping_coord)
                                })
                                .collect();
                            match coords.first().cloned().flatten() {
                                Some(first)
                                    if coords.iter().all(|c| c.as_deref() == Some(first.as_str())) =>
                                {
                                    Some(first)
                                }
                                _ => None,
                            }
                        }
                    };

                    if resolved.requires_street_address() {
                        any_merchant_requires_street_address = true;
                    }
                    if (destination.country.len() == 2 || !resolved.requires_street_address())
                        && shipping_block_error.is_none()
                    {
                        match &resolved {
                            MerchantShippingQuote::Blocked { reason } => {
                                shipping_block_error = Some(format!("{name}: {reason}"));
                            }
                            MerchantShippingQuote::SelectionRequired { reason } => {
                                shipping_block_error = Some(format!("{name}: {reason}"));
                            }
                            _ => {}
                        }
                    }

                    let dim_warnings: Vec<&'static str> = m_items
                        .iter()
                        .flat_map(|i| {
                            shipping_dimension_warnings(i.product.weight_grams(), i.product.dimensions_cm())
                        })
                        .collect();

                    let total_choices = eligible_policies.len() + eligible_flats.len();
                    let col_map = auth
                        .map(|a| a.collection_shipping_map.clone())
                        .unwrap_or_default();

                    rsx! {
                        section {
                            key: "ship-m-{merchant_pk}",
                            class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3 text-xs",
                            div { class: "flex items-center justify-between gap-2",
                                h3 { class: "text-sm font-bold text-foreground", "Shipping from {name}" }
                                span { class: "text-muted-foreground", "{shipped_items.len()} shipped item(s)" }
                            }

                            if destination.country.len() != 2 && eligible_flats.is_empty() {
                                p { class: "text-muted-foreground",
                                    "Enter your 2-letter ISO destination country above to view eligible shipping methods and exact rates."
                                }
                            } else {
                                if destination.country.len() != 2 {
                                    p { class: "text-muted-foreground",
                                        "Select local pickup below (no street address required), or enter your 2-letter ISO country above for delivery rates."
                                    }
                                }
                                // Render scoped weight-banded policies (ONLY for items referencing them — `P1-143`)
                                if destination.country.len() == 2 && !eligible_policies.is_empty() {
                                    div { class: "space-y-1.5",
                                        for pol in eligible_policies.iter() {
                                            {
                                                let canon_coord = canonicalize_shipping_coord(&pol.coordinate)
                                                    .unwrap_or_else(|| pol.coordinate.clone());
                                                let is_sel = active_selected_coord.as_deref() == Some(canon_coord.as_str());
                                                let pk_click = merchant_pk.clone();
                                                let naddrs_click = shipped_naddrs.clone();
                                                let coord_click = canon_coord.clone();
                                                let quote_preview = pol
                                                    .policy_table
                                                    .as_ref()
                                                    .map(|t| quote_merchant_shipping_policy(t, &shipped_owned, &destination, &rates));
                                                rsx! {
                                                    button {
                                                        key: "pol-{canon_coord}",
                                                        r#type: "button",
                                                        class: if is_sel {
                                                            "w-full text-left rounded-xl border-2 border-primary bg-primary/8 px-3 py-2.5 space-y-1 cursor-pointer"
                                                        } else {
                                                            "w-full text-left rounded-xl border border-border bg-background hover:bg-accent px-3 py-2.5 space-y-1 cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            shop_store::set_merchant_cart_shipping(
                                                                &pk_click,
                                                                &naddrs_click,
                                                                Some(coord_click.clone()),
                                                            );
                                                        },
                                                        div { class: "flex items-center justify-between gap-2",
                                                            span { class: "font-semibold text-foreground inline-flex items-center gap-1.5",
                                                                if is_sel {
                                                                    CheckCircleIcon { class: "w-3.5 h-3.5 text-primary shrink-0" }
                                                                }
                                                                "{pol.title} (Weight-Calculated)"
                                                            }
                                                            if let Some(Ok(ref q)) = quote_preview {
                                                                span { class: "font-mono font-semibold text-primary tabular-nums",
                                                                    if q.free_shipping_applied {
                                                                        "FREE"
                                                                    } else {
                                                                        {shop_store::format_minor_amount_for_currency(q.amount_minor, &q.currency)}
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        match quote_preview {
                                                            Some(Ok(ref q)) => rsx! {
                                                                p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                                    "Package weight: {q.combined_weight_grams}g (tier ≤{q.band_max_weight_grams}g · {q.rule.country})"
                                                                    if q.handling_minor > 0 {
                                                                        {format!(" · Handling: {}", shop_store::format_minor_amount_for_currency(q.handling_minor, &q.currency))}
                                                                    }
                                                                    if effective_asset == PaymentAsset::BtcSats {
                                                                        if let Some(sats) = q.amount_sats {
                                                                            " · ≈ {sats} sats"
                                                                        }
                                                                    }
                                                                }
                                                            },
                                                            Some(Err(err)) => rsx! {
                                                                p { class: "text-[11px] text-destructive",
                                                                    "{quote_error_label(err)}"
                                                                }
                                                            },
                                                            None => rsx! {},
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Render destination- & product-authorized flat Kind-30406 options (`P1-23`, `P1-116`, `P1-117`)
                                if !eligible_flats.is_empty() {
                                    div { class: "space-y-1.5",
                                        for opt in eligible_flats.iter() {
                                            {
                                                let canon_coord = canonicalize_shipping_coord(&opt.coordinate)
                                                    .unwrap_or_else(|| opt.coordinate.clone());
                                                let is_sel = active_selected_coord.as_deref() == Some(canon_coord.as_str());
                                                let pk_click = merchant_pk.clone();
                                                let naddrs_click = shipped_naddrs.clone();
                                                let coord_click = canon_coord.clone();
                                                let flat_cost_res = shop_store::calculate_merchant_flat_shipping_minor(
                                                    opt,
                                                    &shipped_items,
                                                    effective_asset,
                                                    &col_map,
                                                );
                                                rsx! {
                                                    button {
                                                        key: "fopt-{canon_coord}",
                                                        r#type: "button",
                                                        class: if is_sel {
                                                            "w-full text-left rounded-xl border-2 border-primary bg-primary/8 px-3 py-2.5 flex items-center justify-between gap-2 cursor-pointer"
                                                        } else {
                                                            "w-full text-left rounded-xl border border-border bg-background hover:bg-accent px-3 py-2.5 flex items-center justify-between gap-2 cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            shop_store::set_merchant_cart_shipping(
                                                                &pk_click,
                                                                &naddrs_click,
                                                                Some(coord_click.clone()),
                                                            );
                                                        },
                                                        div { class: "min-w-0",
                                                            p { class: "font-semibold text-foreground inline-flex items-center gap-1.5",
                                                                if is_sel {
                                                                    CheckCircleIcon { class: "w-3.5 h-3.5 text-primary shrink-0" }
                                                                }
                                                                "{opt.title}"
                                                                if opt.service == ShippingService::Pickup {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                                        "Pickup · No address required"
                                                                    }
                                                                }
                                                            }
                                                            if let Some(dur) = opt.display_duration() {
                                                                p { class: "text-[11px] text-muted-foreground", "Est. {dur}" }
                                                            }
                                                            match &flat_cost_res {
                                                                Ok((_, extra)) if *extra > 0 => rsx! {
                                                                    p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                                        "Includes +{format_asset_minor(effective_asset, *extra)} item extra shipping"
                                                                    }
                                                                },
                                                                Err(e) => rsx! {
                                                                    p { class: "text-[11px] text-destructive", "{e}" }
                                                                },
                                                                _ => rsx! {},
                                                            }
                                                        }
                                                        span { class: "font-mono font-semibold text-primary tabular-nums shrink-0",
                                                            match &flat_cost_res {
                                                                Ok((base, extra)) => format_asset_minor(effective_asset, base.saturating_add(*extra)),
                                                                Err(_) => opt.display_price(),
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Resolved shipping outcome banner
                                match &resolved {
                                    MerchantShippingQuote::Policy { policy_title, shipping_minor_in_asset, .. } => rsx! {
                                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/8 px-3 py-2 flex items-center justify-between gap-2 text-emerald-700 dark:text-emerald-300",
                                            span { class: "inline-flex items-center gap-1.5 font-medium",
                                                CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0" }
                                                "Selected: {policy_title}"
                                            }
                                            span { class: "font-mono font-semibold tabular-nums",
                                                if *shipping_minor_in_asset == 0 {
                                                    "FREE"
                                                } else {
                                                    "{format_asset_minor(effective_asset, *shipping_minor_in_asset)}"
                                                }
                                            }
                                        }
                                    },
                                    MerchantShippingQuote::Flat { option_title, base_minor_in_asset, extra_minor_in_asset, total_minor_in_asset, .. } => rsx! {
                                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/8 px-3 py-2 flex items-center justify-between gap-2 text-emerald-700 dark:text-emerald-300",
                                            span { class: "inline-flex items-center gap-1.5 font-medium",
                                                CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0" }
                                                "Selected: {option_title}"
                                                if *extra_minor_in_asset > 0 {
                                                    span { class: "text-[11px] opacity-85",
                                                        "(base {format_asset_minor(effective_asset, *base_minor_in_asset)} + extra {format_asset_minor(effective_asset, *extra_minor_in_asset)})"
                                                    }
                                                }
                                            }
                                            span { class: "font-mono font-semibold tabular-nums",
                                                "{format_asset_minor(effective_asset, *total_minor_in_asset)}"
                                            }
                                        }
                                    },
                                    MerchantShippingQuote::SelectionRequired { reason } => rsx! {
                                        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-amber-800 dark:text-amber-200 flex items-center gap-2",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                                            span {
                                                if total_choices > 0 {
                                                    "{reason}"
                                                } else {
                                                    "Select a shipping method above before continuing."
                                                }
                                            }
                                        }
                                    },
                                    MerchantShippingQuote::Blocked { reason } => rsx! {
                                        div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3 text-destructive flex items-start gap-2",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5" }
                                            span { "{reason}" }
                                        }
                                    },
                                    MerchantShippingQuote::IncludedOrArranged => rsx! {
                                        p { class: "text-muted-foreground",
                                            "Standard shipping included or arranged directly with merchant."
                                        }
                                    },
                                    MerchantShippingQuote::NotRequired => rsx! {},
                                }
                            }

                            if !dim_warnings.is_empty() {
                                div { class: "rounded-xl border border-amber-500/30 bg-amber-500/8 px-3 py-2 text-[11px] text-amber-700 dark:text-amber-300",
                                    "{dim_warnings[0]}"
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref blk) = shipping_block_error {
                div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive",
                    "{blk}"
                }
            }

            div { class: "grid grid-cols-2 gap-3",
                button {
                    r#type: "button",
                    class: "py-3 rounded-2xl text-sm font-semibold border border-border bg-card hover:bg-accent transition cursor-pointer",
                    onclick: move |_| form.step().set(CheckoutStep::Review),
                    "Back"
                }
                button {
                    r#type: "button",
                    disabled: (any_merchant_requires_street_address && !form.read().has_minimum_address())
                        || shipping_block_error.is_some(),
                    class: "py-3 rounded-2xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| form.step().set(CheckoutStep::Payment),
                    "Continue to Payment"
                }
            }
        }
    }
}
