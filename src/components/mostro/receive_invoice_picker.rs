//! Shared Receive Invoice & Lightning Address picker for Mostro flows.
//!
//! Used across:
//! - `PreTakeReviewModal` (optional payout when taking a Sell order)
//! - `MostroCreateOrder` (optional payout on Buy orders)
//! - `TradeActionPanel` (`AddInvoice`, `PaymentFailed` retry, and Bond Payout Claim)
//!
//! Supports saved default `lud16`, Nostr profile `lud16`, 1-click NWC
//! `make_invoice` (respecting daemon `safe_invoice_expiry_secs`), Cashu mint
//! quote receive (`#[cfg(feature = "cashu")]`) with explicit mint selector,
//! QR scan, and manual paste.

use crate::components::icons::{AlertTriangleIcon, BoltIcon, UserIcon, WalletIcon};
use crate::components::qr_scanner::QrScanner;
use crate::stores::{auth_store, mostro, nwc_store, profiles};
use dioxus::prelude::*;

#[component]
pub fn ReceiveInvoicePicker(
    mut value: Signal<String>,
    /// Expected payout satoshis (used for 1-click NWC / Cashu invoice generation).
    #[props(default)] expected_sats: Option<u64>,
    /// True when the satoshi amount is fixed (never pre-generate fixed BOLT-11 on
    /// market-priced orders before take-time quote lock).
    #[props(default = false)] is_fixed_sats: bool,
    #[props(default = "Payout Invoice or Lightning Address".to_string())] label: String,
    #[props(default)] placeholder: Option<String>,
    #[props(default)] helper_text: Option<String>,
    #[props(default = false)] disabled: bool,
    #[props(default)] error: Option<String>,
    #[props(default)] on_change: Option<EventHandler<String>>,
) -> Element {
    let mut generating_nwc = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut generating_cashu = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut selected_mint = use_signal(String::new);
    let mut local_err = use_signal(|| Option::<String>::None);
    let mut expiry_advisory = use_signal(|| Option::<String>::None);

    let node_cfg = mostro::MOSTRO_NODE_CONFIG.read().clone();
    let safe_nwc_expiry = node_cfg
        .as_ref()
        .map(|c| c.safe_invoice_expiry_secs())
        .unwrap_or(7200);
    #[cfg(feature = "cashu")]
    let min_invoice_window_secs = node_cfg
        .as_ref()
        .and_then(|c| c.invoice_expiration_window)
        .unwrap_or(3600);

    let saved_lud16 = crate::stores::ui::p2p_settings::default_ln_address();
    let profile_lud16 = auth_store::get_pubkey()
        .and_then(|pk| profiles::get_profile_tracked(&pk))
        .and_then(|p| p.lud16)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && saved_lud16.as_deref() != Some(s.as_str()));

    let current_val = value.read().clone();
    let default_placeholder = if is_fixed_sats {
        "lnbc... or you@domain.com".to_string()
    } else {
        "you@domain.com (or leave blank for exact quote)".to_string()
    };
    let placeholder_str = placeholder.unwrap_or(default_placeholder);

    let mut apply_value = move |next: String| {
        local_err.set(None);
        expiry_advisory.set(None);
        value.set(next.clone());
        if let Some(cb) = on_change {
            cb.call(next);
        }
    };

    #[cfg(feature = "cashu")]
    let cashu_mints = crate::stores::cashu::get_mints();
    #[cfg(feature = "cashu")]
    let active_mint: Option<String> = {
        let cur = selected_mint.read().clone();
        if !cur.is_empty() && cashu_mints.iter().any(|m| m == &cur) {
            Some(cur)
        } else {
            cashu_mints.first().cloned()
        }
    };

    let nwc_ready = is_fixed_sats && nwc_store::is_connected() && expected_sats.is_some_and(|s| s > 0);
    let shown_error = error.or_else(|| local_err.read().clone());

    rsx! {
        div { class: "space-y-2",
            div { class: "flex items-center justify-between gap-2",
                label { class: "text-xs font-medium text-foreground", "{label}" }
                if let Some(sats) = expected_sats.filter(|&s| s > 0 && is_fixed_sats) {
                    span { class: "text-[11px] font-mono tabular-nums text-muted-foreground",
                        "{crate::utils::format::format_sats_with_separator(sats)} sats"
                    }
                }
            }

            div { class: "flex items-center gap-2",
                input {
                    class: "flex-1 px-3 py-2 border border-border rounded-xl bg-background text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                    r#type: "text",
                    placeholder: "{placeholder_str}",
                    value: "{current_val}",
                    disabled,
                    oninput: move |e| apply_value(e.value()),
                }
                QrScanner {
                    label: "Scan".to_string(),
                    on_scan: move |decoded: String| {
                        let cleaned = decoded
                            .trim()
                            .strip_prefix("lightning:")
                            .or_else(|| decoded.trim().strip_prefix("LIGHTNING:"))
                            .unwrap_or(decoded.trim())
                            .to_string();
                        apply_value(cleaned);
                    },
                    on_error: Some(EventHandler::new(move |err: String| {
                        local_err.set(Some(err));
                    })),
                }
            }

            // Quick-fill wallet & address pills
            div { class: "flex flex-wrap items-center gap-1.5",
                if let Some(ref saved) = saved_lud16 {
                    if current_val.trim() != saved.as_str() {
                        {
                            let addr = saved.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-full border border-border bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer",
                                    disabled,
                                    onclick: move |_| apply_value(addr.clone()),
                                    BoltIcon { class: "w-3 h-3 text-amber-500 shrink-0".to_string() }
                                    span { class: "max-w-[180px] truncate", "{saved}" }
                                }
                            }
                        }
                    }
                }

                if let Some(ref prof_ln) = profile_lud16 {
                    if current_val.trim() != prof_ln.as_str() {
                        {
                            let addr = prof_ln.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-full border border-border bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer",
                                    disabled,
                                    onclick: move |_| apply_value(addr.clone()),
                                    UserIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                                    span { class: "max-w-[180px] truncate", "Profile: {prof_ln}" }
                                }
                            }
                        }
                    }
                }

                if nwc_ready {
                    {
                        let sats = expected_sats.unwrap_or(0);
                        rsx! {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-full border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 transition cursor-pointer disabled:opacity-50",
                                disabled: disabled || *generating_nwc.read(),
                                onclick: move |_| {
                                    generating_nwc.set(true);
                                    local_err.set(None);
                                    expiry_advisory.set(None);
                                    spawn(async move {
                                        match nwc_store::make_invoice(
                                            sats * 1000,
                                            Some("Mostro P2P payout".to_string()),
                                            Some(safe_nwc_expiry),
                                        )
                                        .await
                                        {
                                            Ok(resp) => {
                                                value.set(resp.invoice.clone());
                                                if let Some(cb) = on_change {
                                                    cb.call(resp.invoice);
                                                }
                                            }
                                            Err(e) => {
                                                local_err.set(Some(format!("NWC invoice failed: {e}")));
                                            }
                                        }
                                        generating_nwc.set(false);
                                    });
                                },
                                BoltIcon { class: "w-3 h-3 shrink-0".to_string() }
                                if *generating_nwc.read() {
                                    "Generating NWC…"
                                } else {
                                    "NWC Invoice ({sats} sats)"
                                }
                            }
                        }
                    }
                }

                {
                    #[cfg(feature = "cashu")]
                    {
                        let can_cashu = is_fixed_sats
                            && active_mint.is_some()
                            && expected_sats.is_some_and(|s| s > 0);
                        if can_cashu {
                            let sats = expected_sats.unwrap_or(0);
                            let mint_for_btn = active_mint.clone().unwrap_or_default();
                            rsx! {
                                div { class: "inline-flex items-center gap-1.5 flex-wrap",
                                    if cashu_mints.len() > 1 {
                                        select {
                                            class: "px-2 py-1 text-[11px] rounded-full border border-border bg-background text-foreground max-w-[150px]",
                                            aria_label: "Select Cashu mint for receive",
                                            value: "{mint_for_btn}",
                                            onchange: move |e| selected_mint.set(e.value()),
                                            for m in cashu_mints.iter() {
                                                {
                                                    let short = m
                                                        .trim_start_matches("https://")
                                                        .trim_end_matches('/');
                                                    rsx! {
                                                        option { key: "{m}", value: "{m}", "{short}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-full border border-purple-500/35 bg-purple-500/10 text-purple-700 dark:text-purple-300 hover:bg-purple-500/20 transition cursor-pointer disabled:opacity-50",
                                        disabled: disabled || *generating_cashu.read(),
                                        onclick: move |_| {
                                            let mint = mint_for_btn.clone();
                                            generating_cashu.set(true);
                                            local_err.set(None);
                                            expiry_advisory.set(None);
                                            spawn(async move {
                                                match crate::stores::cashu::create_mint_quote(
                                                    mint,
                                                    sats,
                                                    Some("Mostro P2P payout".to_string()),
                                                )
                                                .await
                                                {
                                                    Ok(quote) => {
                                                        if let Ok(parsed) = quote
                                                            .invoice
                                                            .parse::<lightning_invoice::Bolt11Invoice>()
                                                        {
                                                            let ttl = parsed.expiry_time().as_secs();
                                                            if ttl > 0 && ttl < min_invoice_window_secs {
                                                                expiry_advisory.set(Some(format!(
                                                                    "Heads up: this Cashu mint quote expires in {} min, shorter than this daemon's {} min window. It may be rejected or need replacement if the trade takes longer.",
                                                                    ttl / 60,
                                                                    min_invoice_window_secs / 60
                                                                )));
                                                            }
                                                        }
                                                        value.set(quote.invoice.clone());
                                                        if let Some(cb) = on_change {
                                                            cb.call(quote.invoice);
                                                        }
                                                    }
                                                    Err(e) => local_err.set(Some(e)),
                                                }
                                                generating_cashu.set(false);
                                            });
                                        },
                                        WalletIcon { class: "w-3 h-3 shrink-0".to_string() }
                                        if *generating_cashu.read() {
                                            "Generating Cashu…"
                                        } else {
                                            "Cashu Receive ({sats} sats)"
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        rsx! {}
                    }
                }
            }

            if let Some(ref adv) = *expiry_advisory.read() {
                div { class: "flex items-start gap-2 p-2.5 rounded-xl border border-amber-500/35 bg-amber-500/10 text-[11px] text-amber-800 dark:text-amber-300",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                    span { "{adv}" }
                }
            }

            if let Some(ref err) = shown_error {
                p { class: "text-xs text-destructive", "{err}" }
            }

            if let Some(ref help) = helper_text {
                p { class: "text-[11px] text-muted-foreground leading-relaxed", "{help}" }
            }
        }
    }
}
