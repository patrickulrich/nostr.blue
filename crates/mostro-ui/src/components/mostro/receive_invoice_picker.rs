//! Shared Receive Invoice & Lightning Address picker for Mostro flows.
//!
//! Used across:
//! - `PreTakeReviewModal` (optional payout when taking a Sell order)
//! - `MostroCreateOrder` (optional payout on Buy orders)
//! - `TradeActionPanel` (`AddInvoice`, `PaymentFailed` retry, and Bond Payout Claim)
//!
//! Features:
//! - Live inline `validate_receive_target` chip (60s expiry safety margin + daemon
//!   network/amount/window checks) for pasted and generated invoices alike.
//! - Saved default `lud16`, consistent Kind-0 profile `lud16` prefill, 1-click NWC
//!   `make_invoice` (checked msats overflow), Spark receive (`#[cfg(feature = "spark")]`),
//!   Cashu mint quote receive (`#[cfg(feature = "cashu")]`) blocking short-TTL quotes
//!   that violate `invoice_expiration_window`, QR scan, and manual paste.

#[cfg(feature = "cashu")]
use crate::components::icons::WalletIcon;
use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, CheckCircleIcon, UserIcon,
};
use crate::components::qr_scanner::QrScanner;
use crate::stores::mostro::i18n;
use crate::stores::{auth_store, mostro, nwc_store, profiles};
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use std::str::FromStr;

/// Live validation result for a receive target (BOLT-11, Lightning Address, or LNURL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiveTargetValidation {
    Empty,
    Valid { summary: String },
    Invalid { message: String },
}

fn format_expiry_compact(remaining_secs: u64) -> String {
    if remaining_secs >= 3600 {
        let hrs = remaining_secs / 3600;
        let mins = (remaining_secs % 3600) / 60;
        if mins > 0 {
            format!("{hrs}h {mins}m")
        } else {
            format!("{hrs}h")
        }
    } else if remaining_secs >= 60 {
        format!("{}m", remaining_secs / 60)
    } else {
        format!("{remaining_secs}s")
    }
}

fn currency_network_label(c: lightning_invoice::Currency) -> &'static str {
    match c {
        lightning_invoice::Currency::Bitcoin => "mainnet",
        lightning_invoice::Currency::BitcoinTestnet => "testnet",
        lightning_invoice::Currency::Regtest => "regtest",
        lightning_invoice::Currency::Simnet => "simnet",
        lightning_invoice::Currency::Signet => "signet",
    }
}

/// Pure, unit-testable validation for a Mostro receive target.
///
/// `expected_net_sats` is the ALREADY-NET payout amount expected by the buyer
/// (so `fee_rate` is passed as `None` into `validate_invoice_for_node_full`),
/// while enforcing a 60s expiry safety margin matching `utils::bolt11::validate_invoice`.
pub fn validate_receive_target(
    input: &str,
    expected_net_sats: Option<u64>,
    is_fixed_sats: bool,
    lnd_networks: &[String],
    invoice_expiration_window: Option<u64>,
    min_order_amount: Option<u64>,
    now_secs: u64,
) -> ReceiveTargetValidation {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return ReceiveTargetValidation::Empty;
    }
    let normalized = mostro::flow::normalize_payment_request(trimmed);
    let stripped = normalized.as_str();
    let lower = stripped.to_ascii_lowercase();

    let expected_for_val = if is_fixed_sats {
        expected_net_sats.filter(|&s| s > 0)
    } else {
        None
    };

    // Enforce the 60s safety margin matching `utils::bolt11::validate_invoice` on BOLT-11.
    let effective_min_window = invoice_expiration_window
        .map(|w| w.max(60))
        .or(Some(60));

    if let Err(err) = mostro::flow::validate_invoice_for_node_full(
        stripped,
        expected_for_val,
        None,
        lnd_networks,
        effective_min_window,
        min_order_amount,
        now_secs,
    ) {
        return ReceiveTargetValidation::Invalid { message: err };
    }

    if lower.starts_with("lnbc") || lower.starts_with("lntb") || lower.starts_with("lnsb") {
        match lightning_invoice::Bolt11Invoice::from_str(stripped) {
            Ok(inv) => {
                let amount_part = match inv.amount_milli_satoshis() {
                    Some(msats) if msats > 0 => {
                        let sats = msats.div_ceil(1000);
                        format!("{} sats", format_sats_with_separator(sats))
                    }
                    _ => "Amountless".to_string(),
                };
                let net_part = currency_network_label(inv.currency());
                let exp_part = match inv.expires_at() {
                    Some(exp) => {
                        let rem = exp.as_secs().saturating_sub(now_secs);
                        if rem <= 60 {
                            return ReceiveTargetValidation::Invalid {
                                message: "Invoice expires within 60s — generate a fresh invoice."
                                    .to_string(),
                            };
                        }
                        format!("expires in {}", format_expiry_compact(rem))
                    }
                    None => "no expiry".to_string(),
                };
                ReceiveTargetValidation::Valid {
                    summary: format!("{amount_part} · {net_part} · {exp_part}"),
                }
            }
            Err(e) => ReceiveTargetValidation::Invalid {
                message: format!("Invalid BOLT11 invoice: {e}"),
            },
        }
    } else if lower.starts_with("lnurl1") {
        ReceiveTargetValidation::Valid {
            summary: "LNURL receive endpoint".to_string(),
        }
    } else {
        ReceiveTargetValidation::Valid {
            summary: format!("Lightning Address · {stripped}"),
        }
    }
}

#[component]
pub fn ReceiveInvoicePicker(
    mut value: Signal<String>,
    /// Expected NET payout satoshis (used for 1-click NWC / Spark / Cashu invoice generation
    /// and live inline validation when `is_fixed_sats` is true).
    #[props(default)]
    expected_sats: Option<u64>,
    /// True when the satoshi amount is fixed (never pre-generate fixed BOLT-11 on
    /// market-priced orders before take-time quote lock).
    #[props(default = false)]
    is_fixed_sats: bool,
    /// When true, prefill empty input with the user's Kind-0 profile `lud16` if
    /// no saved Mostro default Lightning Address is configured.
    #[props(default = false)]
    auto_prefill_lud16: bool,
    /// Optional pinned daemon config for the trade being acted on (`H5`).
    /// When `None`, falls back to the globally active `MOSTRO_NODE_CONFIG`.
    #[props(default)]
    daemon_config: Option<mostro::MostroNodeConfig>,
    /// Enforce the daemon's `min_order_amount` on fixed invoices (`true` for
    /// trade payouts; `false` for slashed-bond payouts per `mostro/src/lightning/invoice.rs:279`).
    #[props(default = true)]
    enforce_min_order: bool,
    #[props(default = "Payout Invoice or Lightning Address".to_string())] label: String,
    #[props(default)] placeholder: Option<String>,
    #[props(default)] helper_text: Option<String>,
    #[props(default = false)] disabled: bool,
    #[props(default)] error: Option<String>,
    #[props(default)] on_change: Option<EventHandler<String>>,
) -> Element {
    let mut generating_nwc = use_signal(|| false);
    #[cfg(feature = "spark")]
    let mut generating_spark = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut generating_cashu = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut selected_mint = use_signal(String::new);
    #[cfg(feature = "cashu")]
    let mut cashu_quote_active = use_signal(|| false);
    let mut local_err = use_signal(|| Option::<String>::None);
    let mut prefilled_once = use_signal(|| false);

    let node_cfg = daemon_config.or_else(|| mostro::MOSTRO_NODE_CONFIG.read().clone());
    let safe_nwc_expiry = node_cfg
        .as_ref()
        .map(|c| c.safe_invoice_expiry_secs())
        .unwrap_or(7200);
    let lnd_networks: Vec<String> = node_cfg
        .as_ref()
        .map(|c| c.lnd_networks.clone())
        .unwrap_or_default();
    let min_invoice_window_secs = node_cfg
        .as_ref()
        .and_then(|c| c.invoice_expiration_window);
    let min_order_sats = if enforce_min_order {
        node_cfg.as_ref().and_then(|c| c.min_order_amount)
    } else {
        None
    };

    let saved_lud16 = crate::stores::ui::p2p_settings::default_ln_address();
    let profile_lud16 = auth_store::get_pubkey()
        .and_then(|pk| profiles::get_profile_tracked(&pk))
        .and_then(|p| p.lud16)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let distinct_profile_lud16 = profile_lud16
        .as_ref()
        .filter(|s| saved_lud16.as_deref() != Some(s.as_str()))
        .cloned();

    // Consistent Kind-0 `lud16` prefill when opted-in and no default is saved.
    {
        let fallback_lud16 = saved_lud16.clone().or_else(|| profile_lud16.clone());
        use_effect(use_reactive!(|(auto_prefill_lud16, fallback_lud16)| {
            if auto_prefill_lud16
                && !*prefilled_once.peek()
                && value.peek().trim().is_empty()
                && let Some(addr) = fallback_lud16
            {
                prefilled_once.set(true);
                value.set(addr.clone());
                if let Some(cb) = on_change {
                    cb.call(addr);
                }
            }
        }));
    }

    let current_val = value.read().clone();
    let default_placeholder = if is_fixed_sats {
        "lnbc... or you@domain.com".to_string()
    } else {
        "you@domain.com (or leave blank for exact quote)".to_string()
    };
    let placeholder_str = placeholder.unwrap_or(default_placeholder);

    let mut apply_value = move |next: String| {
        local_err.set(None);
        #[cfg(feature = "cashu")]
        cashu_quote_active.set(false);
        value.set(next.clone());
        if let Some(cb) = on_change {
            cb.call(next);
        }
    };

    #[cfg(feature = "cashu")]
    let cashu_mints = nostrblue_core::lifecycle::mostro_host_port()
        .map(|p| p.cashu_mints())
        .unwrap_or_default();
    #[cfg(feature = "cashu")]
    let active_mint: Option<String> = {
        let cur = selected_mint.read().clone();
        if !cur.is_empty() && cashu_mints.iter().any(|m| m == &cur) {
            Some(cur)
        } else {
            cashu_mints.first().cloned()
        }
    };

    let nwc_ready =
        is_fixed_sats && nwc_store::is_connected() && expected_sats.is_some_and(|s| s > 0);
    #[cfg(feature = "spark")]
    let (spark_lud16, spark_invoice_ready) = {
        let (ln_raw, ready) = nostrblue_core::lifecycle::mostro_host_port()
            .map(|p| p.spark_receive_state())
            .unwrap_or((None, false));
        let ln_addr = ln_raw.filter(|s| {
            !s.is_empty()
                && saved_lud16.as_deref() != Some(s.as_str())
                && profile_lud16.as_deref() != Some(s.as_str())
        });
        let can_inv = is_fixed_sats && ready && expected_sats.is_some_and(|s| s > 0);
        (ln_addr, can_inv)
    };

    // Live inline validation chip on both pasted and generated targets.
    let validation = validate_receive_target(
        &current_val,
        expected_sats,
        is_fixed_sats,
        &lnd_networks,
        min_invoice_window_secs,
        min_order_sats,
        crate::platform::timestamp::now_secs(),
    );
    let cltv_warning = if matches!(validation, ReceiveTargetValidation::Valid { .. }) {
        mostro::flow::bolt11_cltv_expiry_warning(&current_val)
    } else {
        None
    };
    let shown_error = error.or_else(|| local_err.read().clone());

    rsx! {
        div { class: "space-y-2",
            div { class: "flex items-center justify-between gap-2",
                label { class: "text-xs font-medium text-foreground", "{label}" }
                if let Some(sats) = expected_sats.filter(|&s| s > 0 && is_fixed_sats) {
                    span { class: "text-[11px] font-mono tabular-nums text-muted-foreground",
                        "{format_sats_with_separator(sats)} sats net"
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
                        let cleaned = mostro::flow::normalize_payment_request(&decoded);
                        apply_value(cleaned);
                    },
                    on_error: move |err: String| {
                        local_err.set(Some(err));
                    },
                }
            }

            // Live inline validation chip
            match &validation {
                ReceiveTargetValidation::Valid { summary } => rsx! {
                    div { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-emerald-500/12 border border-emerald-500/30 text-[11px] font-medium text-emerald-700 dark:text-emerald-300 tabular-nums",
                        CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "{summary}" }
                    }
                },
                ReceiveTargetValidation::Invalid { message } => rsx! {
                    div { class: "flex items-start gap-1.5 p-2 rounded-xl bg-destructive/10 border border-destructive/35 text-[11px] font-medium text-destructive",
                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                        span { "{message}" }
                    }
                },
                ReceiveTargetValidation::Empty => rsx! {},
            }

            if let Some(ref warn) = cltv_warning {
                div {
                    role: "alert",
                    class: "flex items-start gap-1.5 p-2 rounded-xl bg-amber-500/10 border border-amber-500/35 text-[11px] font-medium text-amber-800 dark:text-amber-300",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                    span { "{warn}" }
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

                if let Some(ref prof_ln) = distinct_profile_lud16 {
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
                        let sats_fmt = format_sats_with_separator(sats);
                        rsx! {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-full border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 transition cursor-pointer disabled:opacity-50",
                                disabled: disabled || *generating_nwc.read(),
                                onclick: move |_| {
                                    let Some(amount_msats) = sats.checked_mul(1000) else {
                                        local_err.set(Some("Amount is too large for an NWC invoice.".to_string()));
                                        return;
                                    };
                                    generating_nwc.set(true);
                                    local_err.set(None);
                                    #[cfg(feature = "cashu")]
                                    cashu_quote_active.set(false);
                                    spawn(async move {
                                        match nwc_store::make_invoice(
                                            amount_msats,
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
                                    {format!("{} ({sats_fmt} sats)", i18n::tr("mostro.generate_nwc"))}
                                }
                            }
                        }
                    }
                }

                {
                    #[cfg(feature = "spark")]
                    {
                        let sats = expected_sats.unwrap_or(0);
                        let sats_fmt = format_sats_with_separator(sats);
                        let spark_addr_btn = spark_lud16
                            .as_ref()
                            .filter(|addr| current_val.trim() != addr.as_str())
                            .cloned();
                        rsx! {
                            if let Some(addr) = spark_addr_btn {
                                {
                                    let addr_click = addr.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-full border border-orange-500/35 bg-orange-500/10 text-orange-700 dark:text-orange-300 hover:bg-orange-500/20 transition cursor-pointer",
                                            disabled,
                                            onclick: move |_| apply_value(addr_click.clone()),
                                            BoltIcon { class: "w-3 h-3 text-orange-500 shrink-0".to_string() }
                                            span { class: "max-w-[180px] truncate", "Spark: {addr}" }
                                        }
                                    }
                                }
                            }
                            if spark_invoice_ready {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-full border border-orange-500/40 bg-orange-500/10 text-orange-700 dark:text-orange-300 hover:bg-orange-500/20 transition cursor-pointer disabled:opacity-50",
                                    disabled: disabled || *generating_spark.read(),
                                    onclick: move |_| {
                                        generating_spark.set(true);
                                        local_err.set(None);
                                        #[cfg(feature = "cashu")]
                                        cashu_quote_active.set(false);
                                        spawn(async move {
                                            let res = match nostrblue_core::lifecycle::mostro_host_port() {
                                                Some(port) => {
                                                    port.spark_create_bolt11_invoice(
                                                        sats,
                                                        "Mostro P2P payout".to_string(),
                                                        safe_nwc_expiry as u32,
                                                    )
                                                    .await
                                                }
                                                None => Err("Spark wallet is not available.".to_string()),
                                            };
                                            match res
                                            {
                                                Ok(inv) => {
                                                    value.set(inv.clone());
                                                    if let Some(cb) = on_change {
                                                        cb.call(inv);
                                                    }
                                                }
                                                Err(e) => {
                                                    local_err.set(Some(format!("Spark invoice failed: {e}")));
                                                }
                                            }
                                            generating_spark.set(false);
                                        });
                                    },
                                    BoltIcon { class: "w-3 h-3 text-orange-500 shrink-0".to_string() }
                                    if *generating_spark.read() {
                                        "Generating Spark…"
                                    } else {
                                        "Spark Invoice ({sats_fmt} sats)"
                                    }
                                }
                            }
                        }
                    }
                    #[cfg(not(feature = "spark"))]
                    {
                        rsx! {}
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
                            let sats_fmt = format_sats_with_separator(sats);
                            let mint_for_btn = active_mint.clone().unwrap_or_default();
                            let min_window_req = min_invoice_window_secs.unwrap_or(3600);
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
                                            cashu_quote_active.set(false);
                                            spawn(async move {
                                                let quote_res = match nostrblue_core::lifecycle::mostro_host_port() {
                                                    Some(port) => {
                                                        port.cashu_create_mint_quote(
                                                            mint,
                                                            sats,
                                                            Some("Mostro P2P payout".to_string()),
                                                        )
                                                        .await
                                                    }
                                                    None => Err("Cashu wallet is not available.".to_string()),
                                                };
                                                match quote_res {
                                                    Ok(invoice) => {
                                                        let now = crate::platform::timestamp::now_secs();
                                                        let remaining_ttl = invoice
                                                            .parse::<lightning_invoice::Bolt11Invoice>()
                                                            .ok()
                                                            .and_then(|p| {
                                                                p.expires_at().map(|e| e.as_secs().saturating_sub(now))
                                                            });
                                                        if let Some(rem) = remaining_ttl
                                                            && rem < min_window_req
                                                        {
                                                            local_err.set(Some(format!(
                                                                "Mint quote expires too soon ({} min remaining vs {} min daemon requirement) — use a Lightning Address or NWC instead.",
                                                                rem / 60,
                                                                min_window_req / 60
                                                            )));
                                                        } else {
                                                            cashu_quote_active.set(true);
                                                            value.set(invoice.clone());
                                                            if let Some(cb) = on_change {
                                                                cb.call(invoice);
                                                            }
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
                                            "Cashu Receive ({sats_fmt} sats)"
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

            {
                #[cfg(feature = "cashu")]
                {
                    if *cashu_quote_active.read() {
                        rsx! {
                            p { class: "text-[11px] text-purple-700 dark:text-purple-300 font-medium",
                                "Claims automatically into your Cashu wallet on payout."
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

            if let Some(ref err) = shown_error {
                p { class: "text-xs text-destructive font-medium", "{err}" }
            }

            if let Some(ref help) = helper_text {
                p { class: "text-[11px] text-muted-foreground leading-relaxed", "{help}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
    use std::time::Duration;

    fn make_signed_invoice(
        currency: Currency,
        amount_msats: Option<u64>,
        created_at_secs: u64,
        expiry_secs: u64,
    ) -> String {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x42u8; 32]).unwrap();
        let mut builder = InvoiceBuilder::new(currency)
            .description("mostro test".to_string())
            .payment_hash(Sha256::hash(b"mostro-test-preimage"))
            .payment_secret(PaymentSecret([0x11u8; 32]))
            .duration_since_epoch(Duration::from_secs(created_at_secs))
            .expiry_time(Duration::from_secs(expiry_secs))
            .min_final_cltv_expiry_delta(144);
        if let Some(msats) = amount_msats {
            builder = builder.amount_milli_satoshis(msats);
        }
        builder
            .build_raw()
            .unwrap()
            .sign(|msg| Ok::<_, ()>(secp.sign_ecdsa_recoverable(msg, &sk)))
            .unwrap()
            .to_string()
    }

    #[test]
    fn validate_receive_target_handles_addresses_lnurl_and_bolt11_constraints() {
        let now = 1_750_000_000u64;
        assert_eq!(
            validate_receive_target("   ", Some(50_000), true, &[], Some(3600), None, now),
            ReceiveTargetValidation::Empty
        );
        assert!(matches!(
            validate_receive_target("satoshi@nostr.blue", Some(50_000), true, &[], Some(3600), None, now),
            ReceiveTargetValidation::Valid { .. }
        ));
        assert!(matches!(
            validate_receive_target("not-valid", Some(50_000), true, &[], Some(3600), None, now),
            ReceiveTargetValidation::Invalid { .. }
        ));

        // Valid mainnet BOLT-11 matching expected net sats with sufficient expiry
        let good = make_signed_invoice(Currency::Bitcoin, Some(50_000_000), now, 7200);
        match validate_receive_target(&good, Some(50_000), true, &[], Some(3600), Some(1000), now) {
            ReceiveTargetValidation::Valid { summary } => {
                assert!(summary.contains("50,000 sats"));
                assert!(summary.contains("mainnet"));
            }
            other => panic!("expected Valid, got {other:?}"),
        }

        // Rejects invoice expiring within 60s safety margin even when daemon window is None
        let expiring = make_signed_invoice(Currency::Bitcoin, Some(50_000_000), now, 45);
        assert!(matches!(
            validate_receive_target(&expiring, Some(50_000), true, &[], None, None, now),
            ReceiveTargetValidation::Invalid { .. }
        ));

        // Rejects wrong amount on fixed-sats order
        let wrong_amt = make_signed_invoice(Currency::Bitcoin, Some(60_000_000), now, 7200);
        assert!(matches!(
            validate_receive_target(&wrong_amt, Some(50_000), true, &[], Some(3600), None, now),
            ReceiveTargetValidation::Invalid { .. }
        ));

        // Rejects wrong network
        let testnet = make_signed_invoice(Currency::BitcoinTestnet, Some(50_000_000), now, 7200);
        assert!(matches!(
            validate_receive_target(&testnet, Some(50_000), true, &[], Some(3600), None, now),
            ReceiveTargetValidation::Invalid { .. }
        ));

        // Accepts simnet (`lnsb...`) when daemon advertises simnet
        let simnet = make_signed_invoice(Currency::Simnet, Some(50_000_000), now, 7200);
        match validate_receive_target(
            &simnet,
            Some(50_000),
            true,
            &["simnet".to_string()],
            Some(3600),
            None,
            now,
        ) {
            ReceiveTargetValidation::Valid { summary } => {
                assert!(summary.contains("simnet"));
            }
            other => panic!("expected Valid simnet target, got {other:?}"),
        }
    }
}
