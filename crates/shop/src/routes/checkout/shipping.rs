//! Checkout Step 2: Encrypted Shopper Presets, Address Entry & Weight-Banded Shipping Quotes.

use super::state::{
    build_shipping_pricing_rates, quote_merchant_shipping_policy, CheckoutFormState,
    CheckoutFormStateStoreExt, CheckoutStep,
};
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, LockIcon, PlusIcon, TrashIcon,
};
use crate::stores::shop_store::{self, CheckoutPreflightReport, SavedShippingAddress};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nip99::CartItem;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    currency_fraction_digits, shipping_dimension_warnings, ShippingQuoteError,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn quote_error_label(err: ShippingQuoteError) -> &'static str {
    match err {
        ShippingQuoteError::UnsupportedDestination => {
            "This seller's shipping policy does not currently ship to the entered destination."
        }
        ShippingQuoteError::MissingWeight => {
            "An item in this cart is missing a product weight required for table-rate quoting."
        }
        ShippingQuoteError::Overweight => {
            "Combined package weight exceeds this seller's maximum shipping weight tier."
        }
        ShippingQuoteError::CurrencyMismatch => {
            "Item currency does not match the seller's v1 shipping table currency."
        }
        ShippingQuoteError::RateRequired => {
            "Live FX exchange rate unavailable to convert shipping quote."
        }
        ShippingQuoteError::InvalidItems | ShippingQuoteError::InvalidPolicy => {
            "Shipping policy configuration could not be quoted cleanly."
        }
        ShippingQuoteError::NotRequired => "No physical shipping required.",
    }
}

#[component]
pub fn ShippingStep(
    active_items: Vec<CartItem>,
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

    // Auto-populate default saved preset on first entry if form is blank.
    use_effect(move || {
        let form_snap = form.peek();
        if form_snap.street1.trim().is_empty()
            && form_snap.selected_preset_id.is_none()
            && let Some(def) = shop_store::SHOPPER_PRESETS.peek().default_address().cloned()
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

    // Check if any merchant's shipping policy table has a blocking quote error
    let mut policy_block_error: Option<String> = None;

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
                        label { class: "font-medium text-muted-foreground", "Country (2-letter ISO) *" }
                        input {
                            r#type: "text",
                            maxlength: "2",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm uppercase font-mono",
                            placeholder: "US",
                            value: "{form.country()}",
                            oninput: move |e| form.country().set(e.value().to_ascii_uppercase()),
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

            // ── Per-Merchant Shipping Quotes (Weight-Banded Policy or Flat Options) ──
            for (merchant_pk, m_items) in grouped.iter() {
                {
                    let name = profiles::get_profile_tracked(merchant_pk)
                        .and_then(|p| p.display_name.or(p.name))
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format_npub_short(merchant_pk));
                    let auth = preflight
                        .as_ref()
                        .and_then(|r| r.merchant_authorities.get(&merchant_pk.to_ascii_lowercase()));
                    let policy_opt = auth.and_then(|a| a.shipping_policy.as_ref());
                    let flat_opts = auth
                        .map(|a| a.flat_shipping_options.clone())
                        .unwrap_or_default();

                    let dim_warnings: Vec<&'static str> = m_items
                        .iter()
                        .flat_map(|i| {
                            shipping_dimension_warnings(i.product.weight_grams(), i.product.dimensions_cm())
                        })
                        .collect();

                    let quote_res = policy_opt
                        .and_then(|o| o.policy_table.as_ref())
                        .map(|table| {
                            (
                                table,
                                quote_merchant_shipping_policy(table, m_items, &destination, &rates),
                            )
                        });
                    if let Some((_, Err(err))) = &quote_res
                        && !matches!(err, ShippingQuoteError::NotRequired)
                        && destination.country.len() == 2
                        && policy_block_error.is_none()
                    {
                        policy_block_error = Some(format!("{name}: {}", quote_error_label(*err)));
                    }

                    rsx! {
                        section {
                            key: "ship-m-{merchant_pk}",
                            class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3 text-xs",
                            div { class: "flex items-center justify-between gap-2",
                                h3 { class: "text-sm font-bold text-foreground", "Shipping from {name}" }
                                span { class: "text-muted-foreground", "{m_items.len()} item(s)" }
                            }

                            if let Some((table, res)) = quote_res {
                                match res {
                                    Ok(q) => {
                                        let divisor = 10f64.powi(currency_fraction_digits(&q.currency) as i32);
                                        rsx! {
                                            div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/8 p-3 space-y-1.5",
                                                div { class: "flex items-center justify-between gap-2 font-semibold text-foreground",
                                                    span { class: "inline-flex items-center gap-1.5",
                                                        CheckCircleIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
                                                        "Weight-Calculated Shipping ({q.rule.country})"
                                                    }
                                                    span { class: "font-mono tabular-nums text-emerald-700 dark:text-emerald-300",
                                                        if q.free_shipping_applied {
                                                            "FREE"
                                                        } else {
                                                            {format!("{:.2} {}", q.amount_minor as f64 / divisor, q.currency)}
                                                        }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                    "Package weight: {q.combined_weight_grams}g (tier ≤{q.band_max_weight_grams}g)"
                                                    if q.handling_minor > 0 {
                                                        {format!(" · Handling: {:.2} {}", q.handling_minor as f64 / divisor, q.currency)}
                                                    }
                                                    if let Some(sats) = q.amount_sats {
                                                        " · ≈ {sats} sats"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Err(err) if destination.country.len() == 2 => rsx! {
                                        div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3 text-destructive flex items-start gap-2",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5" }
                                            span { "{quote_error_label(err)}" }
                                        }
                                    },
                                    Err(_) => rsx! {
                                        p { class: "text-muted-foreground",
                                            "Enter your 2-letter destination country (e.g. {table.origin_country}) to calculate exact shipping."
                                        }
                                    },
                                }
                            } else if !flat_opts.is_empty() {
                                div { class: "space-y-1.5",
                                    for opt in flat_opts.iter() {
                                        {
                                            let opt_naddr = opt.naddr.clone();
                                            let first_naddr = m_items.first().map(|i| i.product.naddr.clone()).unwrap_or_default();
                                            let selected = m_items
                                                .first()
                                                .and_then(|i| i.selected_shipping.as_deref())
                                                == Some(opt_naddr.as_str());
                                            rsx! {
                                                button {
                                                    key: "fopt-{opt.coordinate}",
                                                    r#type: "button",
                                                    class: if selected {
                                                        "w-full text-left rounded-xl border-2 border-primary bg-primary/8 px-3 py-2.5 flex items-center justify-between gap-2 cursor-pointer"
                                                    } else {
                                                        "w-full text-left rounded-xl border border-border bg-background hover:bg-accent px-3 py-2.5 flex items-center justify-between gap-2 cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        shop_store::set_cart_item_shipping(&first_naddr, Some(opt_naddr.clone()));
                                                    },
                                                    div {
                                                        p { class: "font-semibold text-foreground", "{opt.title}" }
                                                        if let Some(dur) = opt.display_duration() {
                                                            p { class: "text-[11px] text-muted-foreground", "Est. {dur}" }
                                                        }
                                                    }
                                                    span { class: "font-mono font-semibold text-primary tabular-nums",
                                                        "{opt.display_price()}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                p { class: "text-muted-foreground",
                                    "Standard shipping included or arranged directly with merchant."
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

            if let Some(ref blk) = policy_block_error {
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
                    disabled: !form.read().has_minimum_address() || policy_block_error.is_some(),
                    class: "py-3 rounded-2xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| form.step().set(CheckoutStep::Payment),
                    "Continue to Payment"
                }
            }
        }
    }
}
