//! Weight-Banded Shipping Policy Table Composer (`/marketplace/shipping/policy`).
//!
//! Authors Open Markets v2 `kind 30406` weight-banded shipping tables with:
//! - Domestic & International destination rules (country + optional subdivision + optional postal prefix)
//! - Ascending weight bands `(max_weight_grams, price_minor)` + free-shipping subtotal thresholds
//! - Live interactive Quote Tester backed by `quote_shipping_policy` before publishing

use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::{CheckIcon, PlusIcon, TrashIcon};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::shop_store;
use crate::utils::nip99::ShippingPolicyTable;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    currency_fraction_digits, is_valid_iso_country_code, quote_shipping_policy, ISO_COUNTRIES,
    QuoteItemFulfillment, ShippingDestination, ShippingDestinationRule, ShippingQuoteItem,
    ShippingWeightBand, ShippingZoneTable,
};

const POLICY_CURRENCIES: &[(&str, &str)] = &[
    ("USD", "USD (cents)"),
    ("EUR", "EUR (cents)"),
    ("GBP", "GBP (pence)"),
    ("CAD", "CAD (cents)"),
    ("AUD", "AUD (cents)"),
    ("JPY", "JPY (yen)"),
    ("sats", "Sats (BTC)"),
    #[cfg(feature = "bch")]
    ("bch-sat", "BCH sats"),
    #[cfg(feature = "scruple")]
    ("grains", "Grains (Scruple)"),
];

fn default_policy() -> ShippingPolicyTable {
    ShippingPolicyTable {
        version: 2,
        title: Some("Standard Shipping Policy".to_string()),
        currency: "USD".to_string(),
        origin_country: "US".to_string(),
        weight_allowance_grams: 0,
        handling_minor: 0,
        domestic: Some(ShippingZoneTable {
            free_shipping_threshold_minor: Some(7_500),
            rules: vec![ShippingDestinationRule {
                country: "US".to_string(),
                subdivision: None,
                postal_prefix: None,
                bands: vec![
                    ShippingWeightBand {
                        max_weight_grams: 500,
                        price_minor: 599,
                    },
                    ShippingWeightBand {
                        max_weight_grams: 2_000,
                        price_minor: 1_199,
                    },
                ],
            }],
        }),
        international: Some(ShippingZoneTable {
            free_shipping_threshold_minor: None,
            rules: vec![ShippingDestinationRule {
                country: "CA".to_string(),
                subdivision: None,
                postal_prefix: None,
                bands: vec![ShippingWeightBand {
                    max_weight_grams: 1_000,
                    price_minor: 1_899,
                }],
            }],
        }),
    }
}

fn format_minor(minor: u64, currency: &str) -> String {
    let digits = currency_fraction_digits(currency);
    if digits == 0 {
        format!("{minor} {currency}")
    } else {
        let factor = 10u64.pow(digits as u32);
        let major = minor / factor;
        let rem = minor % factor;
        format!("{major}.{rem:0width$} {currency}", width = digits as usize)
    }
}

#[component]
pub fn ShopShippingPolicy() -> Element {
    let mut title = use_signal(|| "Storefront Shipping Policy".to_string());
    let mut description = use_signal(String::new);
    let mut currency = use_signal(|| "USD".to_string());
    let mut origin_country = use_signal(|| "US".to_string());

    let mut domestic_free_minor = use_signal(|| "7500".to_string());
    let mut domestic_rules = use_signal(|| {
        default_policy()
            .domestic
            .map(|z| z.rules)
            .unwrap_or_default()
    });
    let mut intl_free_minor = use_signal(String::new);
    let mut intl_rules = use_signal(|| {
        default_policy()
            .international
            .map(|z| z.rules)
            .unwrap_or_default()
    });

    // Live Quote Tester inputs
    let mut test_country = use_signal(|| "US".to_string());
    let mut test_subdivision = use_signal(String::new);
    let mut test_postal = use_signal(String::new);
    let mut test_weight_g = use_signal(|| "450".to_string());
    let mut test_subtotal_minor = use_signal(|| "3500".to_string());

    let mut hydrated = use_signal(|| false);
    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);

    // Load merchant's existing weight-banded shipping policy if present
    use_effect(move || {
        if *hydrated.peek() {
            return;
        }
        spawn(async move {
            let _ = shop_store::fetch_my_shipping_options().await;
            let opts = shop_store::MY_SHIPPING_OPTIONS.peek().clone();
            if let Some(existing) = opts.into_iter().find(|o| o.policy_table.is_some())
                && let Some(policy) = existing.policy_table
            {
                title.set(existing.title);
                description.set(existing.description.unwrap_or_default());
                currency.set(policy.currency);
                origin_country.set(policy.origin_country);
                if let Some(dom) = policy.domestic {
                    domestic_free_minor.set(
                        dom.free_shipping_threshold_minor
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    );
                    domestic_rules.set(dom.rules);
                } else {
                    domestic_rules.set(Vec::new());
                }
                if let Some(intl) = policy.international {
                    intl_free_minor.set(
                        intl.free_shipping_threshold_minor
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    );
                    intl_rules.set(intl.rules);
                } else {
                    intl_rules.set(Vec::new());
                }
            }
            hydrated.set(true);
        });
    });

    let build_policy = move || -> ShippingPolicyTable {
        let dom_rules = domestic_rules.read().clone();
        let dom_free = domestic_free_minor.read().trim().parse::<u64>().ok();
        let i_rules = intl_rules.read().clone();
        let i_free = intl_free_minor.read().trim().parse::<u64>().ok();
        ShippingPolicyTable {
            version: 2,
            title: {
                let t = title.read().trim().to_string();
                (!t.is_empty()).then_some(t)
            },
            currency: currency.read().clone(),
            origin_country: origin_country.read().trim().to_ascii_uppercase(),
            weight_allowance_grams: 0,
            handling_minor: 0,
            domestic: (!dom_rules.is_empty()).then_some(ShippingZoneTable {
                free_shipping_threshold_minor: dom_free,
                rules: dom_rules,
            }),
            international: (!i_rules.is_empty()).then_some(ShippingZoneTable {
                free_shipping_threshold_minor: i_free,
                rules: i_rules,
            }),
        }
    };

    let content_hash = use_memo(move || {
        let policy_json = serde_json::to_string(&build_policy()).unwrap_or_default();
        calculate_multi_hash(&[&title.read(), &description.read(), &policy_json])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let current_policy = build_policy();
    let policy_validation = current_policy.normalized();

    // Live interactive quote test
    let test_quote = {
        let weight = test_weight_g.read().trim().parse::<u64>().ok();
        let subtotal = test_subtotal_minor
            .read()
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let dest = ShippingDestination {
            country: test_country.read().trim().to_ascii_uppercase(),
            subdivision: {
                let s = test_subdivision.read().trim().to_string();
                (!s.is_empty()).then_some(s)
            },
            postal_code: {
                let p = test_postal.read().trim().to_string();
                (!p.is_empty()).then_some(p)
            },
        };
        let item = ShippingQuoteItem {
            is_digital: false,
            fulfillment: QuoteItemFulfillment::Shipping,
            quantity: 1,
            weight_grams: weight,
            shipping_weight_allowance_grams: None,
            shipping_handling: None,
            currency: currency.read().clone(),
            subtotal_minor: subtotal,
        };
        quote_shipping_policy(
            &current_policy,
            &[item],
            &dest,
            &super::checkout::state::build_shipping_pricing_rates(),
        )
    };

    let can_submit = !*publishing.read()
        && !*success.read()
        && !title.read().trim().is_empty()
        && policy_validation.is_ok();

    let handle_submit = use_callback(move |_: ()| {
        if *publishing.peek() || *success.peek() {
            return;
        }
        let policy = build_policy();
        let t = title.read().clone();
        let d = description.read().clone();
        publishing.set(true);
        error.set(None);
        spawn(async move {
            match shop_store::publish_shipping_policy_table(&t, &d, &policy).await {
                Ok(_) => {
                    unsaved.mark_saved(*content_hash.peek());
                    success.set(true);
                }
                Err(e) => error.set(Some(e)),
            }
            publishing.set(false);
        });
    });

    let cur_currency = currency.read().clone();

    rsx! {
        document::Title { "Shipping Policy Table · Marketplace · nostr.blue" }
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: "Weight-Banded Shipping Policy".to_string(),
            subtitle: Some("Open Markets v2 Kind 30406 · Automatic weight & zone checkout quoting".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::shop_merchant().into()),
            submit_label: "Publish Policy Table".to_string(),
            submitting_label: "Publishing…".to_string(),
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
                            h2 { class: "text-lg font-bold text-foreground", "Shipping Policy Table Published!" }
                            p { class: "text-sm text-muted-foreground",
                                "Checkout now quotes shipping rates automatically by item weight and buyer destination."
                            }
                        }
                        Link {
                            to: crate::route_paths::shop_merchant(),
                            class: "inline-flex px-6 py-2.5 rounded-full text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                            "Back to Seller Studio"
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Policy Overview".to_string()),
                    description: Some("Amounts are in minor units (e.g. 599 = $5.99 USD, or whole sats when currency is sats).".to_string()),

                    ComposerField { label: "Policy Title".to_string(), required: true,
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField {
                            label: "Origin Country (ISO-2)".to_string(),
                            required: true,
                            helper: Some("Country you ship from (used to separate domestic vs international zones).".to_string()),
                            {
                                let cur_origin = origin_country.read().trim().to_ascii_uppercase();
                                let has_custom = !cur_origin.is_empty()
                                    && !is_valid_iso_country_code(&cur_origin);
                                rsx! {
                                    select {
                                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40 cursor-pointer",
                                        value: "{cur_origin}",
                                        onchange: move |e| origin_country.set(e.value().to_ascii_uppercase()),
                                        if has_custom {
                                            option { value: "{cur_origin}", selected: true, "{cur_origin}" }
                                        }
                                        for (code, name) in ISO_COUNTRIES {
                                            option {
                                                key: "orig-{code}",
                                                value: "{code}",
                                                selected: cur_origin == *code,
                                                "{name} ({code})"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        ComposerField { label: "Policy Currency".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{currency}",
                                onchange: move |e| currency.set(e.value()),
                                for (code, label) in POLICY_CURRENCIES {
                                    option {
                                        key: "{code}",
                                        value: "{code}",
                                        selected: currency.read().eq_ignore_ascii_case(code),
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }

                    ComposerField { label: "Shipping Notes (optional)".to_string(),
                        textarea {
                            class: "w-full h-16 px-3.5 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-y",
                            placeholder: "Dispatch lead times, carriers, customs notes...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }

                    if let Err(ref msg) = policy_validation {
                        div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs text-amber-700 dark:text-amber-300",
                            "Validation: {msg}"
                        }
                    }
                }

                // Domestic Zone Card
                ZoneRulesEditor {
                    zone_title: "Domestic Shipping Rules",
                    zone_subtitle: "Matched when the buyer's country equals your origin country.",
                    free_threshold_minor: domestic_free_minor,
                    rules: domestic_rules,
                    default_country: origin_country.read().clone(),
                    currency: cur_currency.clone(),
                }

                // International Zone Card
                ZoneRulesEditor {
                    zone_title: "International Shipping Rules",
                    zone_subtitle: "Matched for destination countries outside your origin country.",
                    free_threshold_minor: intl_free_minor,
                    rules: intl_rules,
                    default_country: "CA".to_string(),
                    currency: cur_currency.clone(),
                }

                // Live Interactive Quote Tester
                ComposerCard {
                    title: Some("Live Quote Tester".to_string()),
                    description: Some("Simulate a buyer cart before publishing to verify bands and free-shipping thresholds.".to_string()),

                    div { class: "grid grid-cols-2 sm:grid-cols-5 gap-2.5 text-xs",
                        ComposerField { label: "Country".to_string(),
                            {
                                let cur_test = test_country.read().trim().to_ascii_uppercase();
                                let has_custom = !cur_test.is_empty()
                                    && !is_valid_iso_country_code(&cur_test);
                                rsx! {
                                    select {
                                        class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background text-foreground cursor-pointer",
                                        value: "{cur_test}",
                                        onchange: move |e| test_country.set(e.value().to_ascii_uppercase()),
                                        if has_custom {
                                            option { value: "{cur_test}", selected: true, "{cur_test}" }
                                        }
                                        for (code, name) in ISO_COUNTRIES {
                                            option {
                                                key: "test-ctry-{code}",
                                                value: "{code}",
                                                selected: cur_test == *code,
                                                "{name} ({code})"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        ComposerField { label: "State / Region".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background",
                                placeholder: "Optional",
                                value: "{test_subdivision}",
                                oninput: move |e| test_subdivision.set(e.value()),
                            }
                        }
                        ComposerField { label: "Postal Prefix".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background font-mono",
                                placeholder: "Optional",
                                value: "{test_postal}",
                                oninput: move |e| test_postal.set(e.value()),
                            }
                        }
                        ComposerField { label: "Weight (g)".to_string(),
                            input {
                                r#type: "number",
                                min: "1",
                                class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background font-mono",
                                value: "{test_weight_g}",
                                oninput: move |e| test_weight_g.set(e.value()),
                            }
                        }
                        ComposerField { label: "Subtotal (minor)".to_string(),
                            input {
                                r#type: "number",
                                min: "0",
                                class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background font-mono",
                                value: "{test_subtotal_minor}",
                                oninput: move |e| test_subtotal_minor.set(e.value()),
                            }
                        }
                    }

                    match test_quote {
                        Ok(q) => rsx! {
                            div { class: "p-3.5 rounded-xl border border-emerald-500/30 bg-emerald-500/8 text-xs space-y-1",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "font-bold text-foreground",
                                        if q.free_shipping_applied {
                                            "Free Shipping Applied (0)"
                                        } else {
                                            "Quoted Rate: {format_minor(q.amount_minor, &q.currency)}"
                                        }
                                    }
                                    if let Some(sats) = q.amount_sats {
                                        span { class: "font-semibold text-primary tabular-nums",
                                            "~{sats} sats"
                                        }
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Matched rule: {q.rule.country} · Weight {q.combined_weight_grams}g ≤ {q.band_max_weight_grams}g tier"
                                }
                            }
                        },
                        Err(err) => rsx! {
                            div { class: "p-3 rounded-xl border border-border bg-muted/40 text-xs text-muted-foreground",
                                "Quote outcome: {err:?}"
                            }
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn ZoneRulesEditor(
    zone_title: &'static str,
    zone_subtitle: &'static str,
    mut free_threshold_minor: Signal<String>,
    mut rules: Signal<Vec<ShippingDestinationRule>>,
    default_country: String,
    currency: String,
) -> Element {
    let list = rules.read().clone();
    let add_country = if default_country.len() == 2 {
        default_country
    } else {
        "US".to_string()
    };

    rsx! {
        ComposerCard {
            title: Some(zone_title.to_string()),
            description: Some(zone_subtitle.to_string()),

            div { class: "flex flex-wrap items-end justify-between gap-3",
                div { class: "w-56",
                    ComposerField { label: "Free Shipping Threshold (minor, optional)".to_string(),
                        input {
                            r#type: "number",
                            min: "0",
                            placeholder: "e.g., 7500 for $75.00",
                            class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{free_threshold_minor}",
                            oninput: move |e| free_threshold_minor.set(e.value()),
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer",
                    onclick: move |_| {
                        rules.write().push(ShippingDestinationRule {
                            country: add_country.clone(),
                            subdivision: None,
                            postal_prefix: None,
                            bands: vec![ShippingWeightBand {
                                max_weight_grams: 500,
                                price_minor: 799,
                            }],
                        });
                    },
                    PlusIcon { class: "w-3.5 h-3.5" }
                    "Add Country Rule"
                }
            }

            if list.is_empty() {
                p { class: "text-xs text-muted-foreground italic",
                    "No rules in this zone. Click \"Add Country Rule\" to enable shipping here."
                }
            } else {
                div { class: "space-y-3",
                    for (r_idx, rule) in list.iter().enumerate() {
                        div {
                            key: "rule-{zone_title}-{r_idx}",
                            class: "p-3.5 rounded-2xl border border-border/80 bg-muted/20 space-y-3 text-xs",
                            div { class: "grid grid-cols-12 gap-2 items-end",
                                div { class: "col-span-3 space-y-1",
                                    label { class: "text-[11px] font-semibold text-muted-foreground", "Country (ISO-2)" }
                                    {
                                        let cur_rule_country = rule.country.trim().to_ascii_uppercase();
                                        let has_custom = !cur_rule_country.is_empty()
                                            && !is_valid_iso_country_code(&cur_rule_country);
                                        rsx! {
                                            select {
                                                class: "w-full px-2 py-1.5 rounded-lg border border-border bg-background text-foreground cursor-pointer",
                                                value: "{cur_rule_country}",
                                                onchange: move |e| {
                                                    if let Some(slot) = rules.write().get_mut(r_idx) {
                                                        slot.country = e.value().to_ascii_uppercase();
                                                    }
                                                },
                                                if has_custom {
                                                    option { value: "{cur_rule_country}", selected: true, "{cur_rule_country}" }
                                                }
                                                for (code, name) in ISO_COUNTRIES {
                                                    option {
                                                        key: "rule-ctry-{zone_title}-{r_idx}-{code}",
                                                        value: "{code}",
                                                        selected: cur_rule_country == *code,
                                                        "{code} — {name}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "col-span-4 space-y-1",
                                    label { class: "text-[11px] font-semibold text-muted-foreground", "Subdivision (opt)" }
                                    input {
                                        r#type: "text",
                                        placeholder: "e.g., USAK, USHI (or AK, HI)",
                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background",
                                        value: "{rule.subdivision.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            if let Some(slot) = rules.write().get_mut(r_idx) {
                                                let v = e.value();
                                                slot.subdivision = (!v.trim().is_empty()).then_some(v);
                                            }
                                        },
                                    }
                                }
                                div { class: "col-span-4 space-y-1",
                                    label { class: "text-[11px] font-semibold text-muted-foreground", "Postal Prefix (opt)" }
                                    input {
                                        r#type: "text",
                                        placeholder: "e.g., 995",
                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono",
                                        value: "{rule.postal_prefix.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            if let Some(slot) = rules.write().get_mut(r_idx) {
                                                let v = e.value();
                                                slot.postal_prefix = (!v.trim().is_empty()).then_some(v);
                                            }
                                        },
                                    }
                                }
                                div { class: "col-span-1 flex justify-end",
                                    button {
                                        r#type: "button",
                                        title: "Remove rule",
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 cursor-pointer",
                                        onclick: move |_| {
                                            rules.write().remove(r_idx);
                                        },
                                        TrashIcon { class: "w-4 h-4" }
                                    }
                                }
                            }

                            // Weight Bands
                            div { class: "space-y-1.5 pl-2 border-l-2 border-primary/30",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-[11px] font-semibold text-foreground",
                                        "Weight Bands (max grams → price in {currency} minor units)"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] font-semibold text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            if let Some(slot) = rules.write().get_mut(r_idx) {
                                                let next_w = slot
                                                    .bands
                                                    .iter()
                                                    .map(|b| b.max_weight_grams)
                                                    .max()
                                                    .unwrap_or(0)
                                                    .saturating_add(1_000);
                                                slot.bands.push(ShippingWeightBand {
                                                    max_weight_grams: next_w,
                                                    price_minor: 1_499,
                                                });
                                            }
                                        },
                                        "+ Add Weight Band"
                                    }
                                }
                                for (b_idx, band) in rule.bands.iter().enumerate() {
                                    div {
                                        key: "band-{r_idx}-{b_idx}",
                                        class: "grid grid-cols-12 gap-2 items-center",
                                        div { class: "col-span-5 flex items-center gap-1.5",
                                            span { class: "text-muted-foreground shrink-0", "≤" }
                                            input {
                                                r#type: "number",
                                                min: "1",
                                                class: "w-full px-2 py-1 rounded-lg border border-border bg-background font-mono",
                                                value: "{band.max_weight_grams}",
                                                oninput: move |e| {
                                                    if let Ok(v) = e.value().parse::<u64>()
                                                        && let Some(r) = rules.write().get_mut(r_idx)
                                                        && let Some(b) = r.bands.get_mut(b_idx)
                                                    {
                                                        b.max_weight_grams = v;
                                                    }
                                                },
                                            }
                                            span { class: "text-muted-foreground shrink-0", "g" }
                                        }
                                        div { class: "col-span-5 flex items-center gap-1.5",
                                            input {
                                                r#type: "number",
                                                min: "0",
                                                class: "w-full px-2 py-1 rounded-lg border border-border bg-background font-mono",
                                                value: "{band.price_minor}",
                                                oninput: move |e| {
                                                    if let Ok(v) = e.value().parse::<u64>()
                                                        && let Some(r) = rules.write().get_mut(r_idx)
                                                        && let Some(b) = r.bands.get_mut(b_idx)
                                                    {
                                                        b.price_minor = v;
                                                    }
                                                },
                                            }
                                            span { class: "text-[11px] text-muted-foreground shrink-0 tabular-nums",
                                                "{format_minor(band.price_minor, &currency)}"
                                            }
                                        }
                                        div { class: "col-span-2 flex justify-end",
                                            if rule.bands.len() > 1 {
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive cursor-pointer",
                                                    onclick: move |_| {
                                                        if let Some(r) = rules.write().get_mut(r_idx)
                                                            && b_idx < r.bands.len()
                                                        {
                                                            r.bands.remove(b_idx);
                                                        }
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
                }
            }
        }
    }
}
