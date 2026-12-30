//! Reusable multi-unit currency selector pills and decimal-aware amount input
//! for Cashu eCash modals.
//!
//! All formatting and parsing delegates to pure-Rust lossless integer helpers
//! in `nostrblue_protocol::cashu_types` (zero `f64` accounting).

use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_unit_meta, cashu_unit_sort_key, format_cashu_amount_short, format_cashu_input_value,
    format_cashu_unit_label, is_auth_unit, normalize_cashu_unit, parse_cashu_amount_input,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::CompactSortExt;

use crate::components::wallet_shared::format_btc_fiat_reactive;
use crate::services::payments::btc_price;

/// Segmented currency-unit selector pills (`SAT · USD · EUR …`).
///
/// Renders nothing when fewer than 2 spendable units exist so single-unit
/// satoshi mints remain completely clutter-free.
#[component]
pub fn CashuUnitPills(
    units: ReadSignal<Vec<String>>,
    mut selected: Signal<String>,
    #[props(default)] balances: ReadSignal<Vec<(String, u64)>>,
    #[props(default)] label: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default)] on_change: Option<EventHandler<String>>,
) -> Element {
    let normalized_units = use_memo(move || {
        let mut list: Vec<String> = units
            .read()
            .iter()
            .map(|u| normalize_cashu_unit(u))
            .filter(|u| !is_auth_unit(u))
            .collect();
        list.sort_compact_by(|a, b| {
            cashu_unit_sort_key(a)
                .cmp(&cashu_unit_sort_key(b))
                .then_with(|| a.cmp(b))
        });
        list.dedup();
        list
    });

    let unit_list = normalized_units.read();
    if unit_list.len() <= 1 {
        return rsx! {};
    }

    let active_unit = normalize_cashu_unit(&selected.read());
    let balances_snapshot = balances.read();

    rsx! {
        div { class: "space-y-1.5",
            if let Some(ref lbl) = label {
                label { class: "block text-xs font-semibold text-muted-foreground", "{lbl}" }
            }
            div {
                class: "flex flex-wrap gap-1.5",
                role: "radiogroup",
                aria_label: "Currency unit",
                for u in unit_list.iter() {
                    {
                        let u_owned = u.clone();
                        let u_click = u.clone();
                        let is_selected = active_unit == *u;
                        let unit_label = format_cashu_unit_label(u);
                        let bal_badge = balances_snapshot
                            .iter()
                            .find(|(bu, _)| normalize_cashu_unit(bu) == *u)
                            .and_then(|(_, amt)| {
                                (*amt > 0).then(|| format_cashu_amount_short(*amt, u))
                            });
                        let btn_class = if is_selected {
                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-primary bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
                        } else {
                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-muted/50 text-foreground hover:bg-accent text-xs font-medium transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
                        };
                        rsx! {
                            button {
                                key: "{u_owned}",
                                r#type: "button",
                                role: "radio",
                                aria_checked: if is_selected { "true" } else { "false" },
                                disabled: disabled,
                                class: "{btn_class}",
                                onclick: move |_| {
                                    if normalize_cashu_unit(&selected.peek()) != u_click {
                                        selected.set(u_click.clone());
                                        if let Some(cb) = on_change {
                                            cb.call(u_click.clone());
                                        }
                                    }
                                },
                                span { "{unit_label}" }
                                if let Some(ref b) = bal_badge {
                                    span {
                                        class: if is_selected {
                                            "text-[11px] opacity-85 font-mono tabular-nums"
                                        } else {
                                            "text-[11px] text-muted-foreground font-mono tabular-nums"
                                        },
                                        "· {b}"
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

/// Decimal-aware Cashu amount input with symbol prefix, unit suffix, optional
/// quick-fill percentage chips (`25%` / `50%` / `Max`), and live spot/validation hints.
#[component]
pub fn CashuUnitAmountInput(
    unit: ReadSignal<String>,
    mut amount: Signal<String>,
    #[props(default)] label: Option<String>,
    #[props(default)] available_balance: Option<u64>,
    #[props(default)] placeholder: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default = true)] show_conversion_hint: bool,
    #[props(default)] on_input: Option<EventHandler<String>>,
) -> Element {
    let norm_unit = normalize_cashu_unit(&unit.read());
    let meta = cashu_unit_meta(&norm_unit);
    let unit_badge = format_cashu_unit_label(&norm_unit);
    let label_text = label.unwrap_or_else(|| format!("Amount ({unit_badge})"));
    let input_mode = if meta.decimals > 0 {
        "decimal"
    } else {
        "numeric"
    };
    let placeholder_text = placeholder.unwrap_or_else(|| {
        if meta.decimals > 0 {
            "0.00".to_string()
        } else {
            "0".to_string()
        }
    });
    let current_value = amount.read().clone();
    let trimmed = current_value.trim();

    let (hint_text, hint_is_error): (Option<String>, bool) = if trimmed.is_empty() {
        (None, false)
    } else {
        match parse_cashu_amount_input(trimmed, &norm_unit) {
            Ok(minor) => {
                if !show_conversion_hint {
                    (None, false)
                } else if norm_unit == "sat" {
                    (
                        format_btc_fiat_reactive(minor).map(|fiat| format!("≈ {fiat}")),
                        false,
                    )
                } else if norm_unit == "msat" {
                    if minor >= 1000 {
                        (
                            Some(format!("≈ {}.{:03} sats", minor / 1000, minor % 1000)),
                            false,
                        )
                    } else {
                        (None, false)
                    }
                } else if meta.decimals == 2 {
                    let est_sats = btc_price::fiat_to_sats(
                        (minor as f64) / 100.0,
                        &norm_unit.to_ascii_uppercase(),
                    );
                    (
                        est_sats.map(|s| format!("≈ {} (spot est.)", format_sats_exact(s))),
                        false,
                    )
                } else {
                    (None, false)
                }
            }
            Err(err) => (Some(err), true),
        }
    };

    let unit_for_25 = norm_unit.clone();
    let unit_for_50 = norm_unit.clone();
    let unit_for_max = norm_unit.clone();

    rsx! {
        div { class: "space-y-1.5",
            div { class: "flex items-center justify-between gap-2",
                label { class: "block text-sm font-semibold text-foreground", "{label_text}" }
                if let Some(bal) = available_balance.filter(|&b| b > 0 && !disabled) {
                    div { class: "flex items-center gap-1",
                        button {
                            r#type: "button",
                            class: "px-2 py-0.5 rounded-md border border-border bg-muted/50 hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let target = (bal / 4).max(1);
                                let v = format_cashu_input_value(target, &unit_for_25);
                                amount.set(v.clone());
                                if let Some(cb) = on_input {
                                    cb.call(v);
                                }
                            },
                            "25%"
                        }
                        button {
                            r#type: "button",
                            class: "px-2 py-0.5 rounded-md border border-border bg-muted/50 hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let target = (bal / 2).max(1);
                                let v = format_cashu_input_value(target, &unit_for_50);
                                amount.set(v.clone());
                                if let Some(cb) = on_input {
                                    cb.call(v);
                                }
                            },
                            "50%"
                        }
                        button {
                            r#type: "button",
                            class: "px-2 py-0.5 rounded-md border border-border bg-muted/50 hover:bg-accent text-[11px] font-semibold text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let v = format_cashu_input_value(bal, &unit_for_max);
                                amount.set(v.clone());
                                if let Some(cb) = on_input {
                                    cb.call(v);
                                }
                            },
                            "Max"
                        }
                    }
                }
            }
            div { class: "relative flex items-center",
                if !meta.symbol.is_empty() {
                    span { class: "absolute left-3.5 text-lg font-semibold text-muted-foreground pointer-events-none select-none",
                        "{meta.symbol}"
                    }
                }
                input {
                    class: if !meta.symbol.is_empty() {
                        "w-full pl-9 pr-20 py-3 bg-background border border-border rounded-lg text-lg font-mono tabular-nums text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40 disabled:opacity-60"
                    } else {
                        "w-full px-4 pr-20 py-3 bg-background border border-border rounded-lg text-lg font-mono tabular-nums text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40 disabled:opacity-60"
                    },
                    r#type: "text",
                    inputmode: "{input_mode}",
                    autocomplete: "off",
                    placeholder: "{placeholder_text}",
                    disabled: disabled,
                    value: "{current_value}",
                    oninput: move |evt| {
                        let val = evt.value();
                        amount.set(val.clone());
                        if let Some(cb) = on_input {
                            cb.call(val);
                        }
                    },
                }
                span { class: "absolute right-3 px-2 py-0.5 rounded-md bg-muted text-xs font-semibold text-muted-foreground pointer-events-none select-none",
                    "{unit_badge}"
                }
            }
            if let Some(ref hint) = hint_text {
                p {
                    class: if hint_is_error {
                        "text-xs text-destructive"
                    } else {
                        "text-xs text-muted-foreground tabular-nums"
                    },
                    "{hint}"
                }
            }
        }
    }
}
