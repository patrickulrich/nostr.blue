//! Reusable dual-mode amount input supporting lossless native integer entry,
//! 1-tap Native ↔ Fiat entry (for FX-priced BTC / BCH), and 25% / 50% / Max chips.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{format_int_commas, format_market_price_compact};

use super::active_fiat_currency_reactive;
use crate::components::icons::ArrowsExchangeIcon;
use crate::services::payments::btc_price;

/// Underlying native unit for [`WalletAmountInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmountAsset {
    BtcSats,
    BchSats,
    ScrupleGrains,
}

impl AmountAsset {
    pub const fn native_unit_label(self) -> &'static str {
        match self {
            Self::BtcSats | Self::BchSats => "sats",
            Self::ScrupleGrains => "grains",
        }
    }

    pub const fn supports_fiat(self) -> bool {
        matches!(self, Self::BtcSats | Self::BchSats)
    }
}

fn parse_native_u64(raw: &str) -> Option<u64> {
    let cleaned = raw.trim().replace([',', '_', ' '], "");
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<u64>().ok().filter(|&v| v > 0)
}

fn parse_fiat_to_sats(raw: &str, asset: AmountAsset, currency: &str) -> Option<u64> {
    let cleaned = raw.trim().replace([',', '$', '€', '£', '¥', ' '], "");
    if cleaned.is_empty() {
        return None;
    }
    let val = cleaned.parse::<f64>().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    match asset {
        AmountAsset::BtcSats => btc_price::fiat_to_sats(val, currency).filter(|&s| s > 0),
        AmountAsset::BchSats => btc_price::fiat_to_bch_sats(val, currency).filter(|&s| s > 0),
        AmountAsset::ScrupleGrains => None,
    }
}

fn native_to_fiat(amount: u64, asset: AmountAsset, currency: &str) -> Option<f64> {
    match asset {
        AmountAsset::BtcSats => btc_price::sats_to_fiat(amount, currency),
        AmountAsset::BchSats => btc_price::bch_sats_to_fiat(amount, currency),
        AmountAsset::ScrupleGrains => None,
    }
}

#[component]
pub fn WalletAmountInput(
    asset: AmountAsset,
    /// Controlled satoshi/grain amount signal updated losslessly as the user types.
    mut amount_native: Signal<Option<u64>>,
    #[props(default)]
    max_native: Option<u64>,
    #[props(default = "Amount".to_string())]
    label: String,
    #[props(default = false)]
    disabled: bool,
    #[props(default)]
    min_hint: Option<u64>,
    #[props(default)]
    max_hint: Option<u64>,
) -> Element {
    let currency = active_fiat_currency_reactive();
    let fx_available = asset.supports_fiat()
        && match asset {
            AmountAsset::BtcSats => btc_price::get_btc_price(&currency).is_some(),
            AmountAsset::BchSats => btc_price::get_bch_price(&currency).is_some(),
            AmountAsset::ScrupleGrains => false,
        };

    let mut fiat_mode = use_signal(|| false);
    let mut text = use_signal(|| {
        (*amount_native.peek())
            .map(|v| v.to_string())
            .unwrap_or_default()
    });
    let mut last_synced_native = use_signal(|| *amount_native.peek());

    // Sync external prefill changes (e.g. from QR or percentage presets) into the text field.
    let current_native = *amount_native.read();
    if *last_synced_native.peek() != current_native {
        last_synced_native.set(current_native);
        if *fiat_mode.peek() && fx_available {
            if let Some(sats) = current_native
                && let Some(fiat) = native_to_fiat(sats, asset, &currency)
            {
                text.set(format!("{fiat:.2}"));
            } else if current_native.is_none() {
                text.set(String::new());
            }
        } else {
            text.set(current_native.map(|v| v.to_string()).unwrap_or_default());
        }
    }

    let in_fiat = *fiat_mode.read() && fx_available;
    let secondary_preview = current_native.and_then(|native| {
        if in_fiat {
            Some(format!(
                "≈ {} {}",
                format_int_commas(native),
                asset.native_unit_label()
            ))
        } else {
            native_to_fiat(native, asset, &currency)
                .map(|val| format!("≈ {}", format_market_price_compact(val, &currency)))
        }
    });

    let currency_for_input = currency.clone();
    let currency_for_toggle = currency.clone();
    let currency_for_chips = currency.clone();

    let unit_badge = if in_fiat {
        currency.clone()
    } else {
        asset.native_unit_label().to_string()
    };

    rsx! {
        div { class: "space-y-2",
            div { class: "flex items-center justify-between gap-2",
                label { class: "text-xs font-medium text-muted-foreground", "{label}" }
                if fx_available {
                    button {
                        r#type: "button",
                        disabled,
                        class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let next_fiat = !*fiat_mode.peek();
                            fiat_mode.set(next_fiat);
                            let cur = *amount_native.peek();
                            if next_fiat {
                                if let Some(sats) = cur
                                    && let Some(fiat) = native_to_fiat(sats, asset, &currency_for_toggle)
                                {
                                    text.set(format!("{fiat:.2}"));
                                }
                            } else {
                                text.set(cur.map(|v| v.to_string()).unwrap_or_default());
                            }
                        },
                        ArrowsExchangeIcon { class: "w-3 h-3".to_string() }
                        if in_fiat {
                            "Switch to {asset.native_unit_label()}"
                        } else {
                            "Enter in {currency}"
                        }
                    }
                }
            }

            div { class: "relative flex items-center",
                input {
                    r#type: "text",
                    inputmode: if in_fiat { "decimal" } else { "numeric" },
                    aria_label: "{label} ({unit_badge})",
                    disabled,
                    placeholder: if in_fiat { "0.00" } else { "0" },
                    value: "{text}",
                    class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 pe-20 text-base font-mono font-semibold tabular-nums text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40 disabled:opacity-60",
                    oninput: move |evt| {
                        let raw = evt.value();
                        text.set(raw.clone());
                        let parsed = if *fiat_mode.peek() && fx_available {
                            parse_fiat_to_sats(&raw, asset, &currency_for_input)
                        } else {
                            parse_native_u64(&raw)
                        };
                        last_synced_native.set(parsed);
                        amount_native.set(parsed);
                    },
                }
                span { class: "pointer-events-none absolute end-3 text-xs font-mono font-semibold text-muted-foreground",
                    "{unit_badge}"
                }
            }

            div { class: "flex flex-wrap items-center justify-between gap-2 text-xs",
                div { class: "text-muted-foreground tabular-nums",
                    if let Some(ref preview) = secondary_preview {
                        span { "{preview}" }
                    } else if let (Some(lo), Some(hi)) = (min_hint, max_hint) {
                        span {
                            "Allowed: {format_int_commas(lo)} – {format_int_commas(hi)} {asset.native_unit_label()}"
                        }
                    } else if let Some(lo) = min_hint {
                        span { "Minimum: {format_int_commas(lo)} {asset.native_unit_label()}" }
                    } else if let Some(hi) = max_hint {
                        span { "Maximum: {format_int_commas(hi)} {asset.native_unit_label()}" }
                    }
                }

                if let Some(max_val) = max_native
                    && max_val > 0
                    && !disabled
                {
                    div { class: "flex items-center gap-1.5",
                        for (chip_label, pct) in [("25%", 25u64), ("50%", 50u64), ("Max", 100u64)] {
                            {
                                let target = if pct == 100 {
                                    max_val
                                } else {
                                    ((max_val as u128 * pct as u128) / 100) as u64
                                }
                                .max(1);
                                let cur_chip = currency_for_chips.clone();
                                rsx! {
                                    button {
                                        key: "{chip_label}",
                                        r#type: "button",
                                        class: "px-2 py-0.5 rounded-full border border-border bg-card hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            last_synced_native.set(Some(target));
                                            amount_native.set(Some(target));
                                            if *fiat_mode.peek() && fx_available {
                                                if let Some(fiat) = native_to_fiat(target, asset, &cur_chip) {
                                                    text.set(format!("{fiat:.2}"));
                                                } else {
                                                    text.set(target.to_string());
                                                }
                                            } else {
                                                text.set(target.to_string());
                                            }
                                        },
                                        "{chip_label}"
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
