//! Scruple L1 On-Chain Tab for `/scruplewallet`:
//! - Bech32m receive address (`xsl1p...`) with QR, Copy, `scruple:` URI (gated), & New Address
//! - Send L1 modal with live fee estimator, Send Max, & custom fee rate
//! - Pending unconfirmed outgoing txs with 1-click Ownership-Proven FSS-RBF Fee Bump modal
//! - UTXO Coin Control table with per-outpoint Freeze / Unfreeze
//! - Electrum endpoint & auto-load settings
//! - On-Chain Transaction History

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_scruple_auto};
use nostrblue_scruple::onchain::coin_selection::outpoint_key;
use nostrblue_scruple::onchain::state::L1FeeEstimate;
use nostrblue_scruple::{DEFAULT_ELECTRUM_URL, L1_DUST_FLOOR_GRAINS};

use super::{parse_scruple_input_to_grains, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{LockIcon, PlusIcon, SendIcon, ShieldIcon};
use crate::components::modal::{Modal, ModalSize};
use crate::components::qr_code::QrCodeSvg;
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn ScrupleOnChainTab() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let receive_addr = store.current_l1_address().read().clone();
    let utxos = store.l1_utxos().read().clone();
    let frozen_set = store.l1_frozen_outpoints().read().clone();
    let pending_txs = store.l1_pending_txs().read().clone();
    let history = store.l1_history().read().clone();
    let prefs = store.prefs().read().clone();

    // Send L1 modal state
    let mut show_send_modal = use_signal(|| false);
    let mut recipient_addr = use_signal(String::new);
    let mut amount_input = use_signal(String::new);
    let mut in_xsl = use_signal(|| true);
    let mut send_max = use_signal(|| false);
    let mut fee_rate_input = use_signal(String::new);
    let mut fee_preview = use_signal(|| None::<L1FeeEstimate>);
    let mut send_busy = use_signal(|| false);
    let mut send_error = use_signal(|| None::<String>);
    let mut send_txid = use_signal(|| None::<String>);

    // FSS-RBF modal state
    let mut rbf_target_txid = use_signal(|| None::<String>);
    let mut rbf_extra_fee = use_signal(|| "5000".to_string());
    let mut rbf_busy = use_signal(|| false);
    let mut rbf_error = use_signal(|| None::<String>);

    // Electrum endpoint editor
    let mut electrum_input = use_signal(|| prefs.electrum_url.clone());
    let mut feedback = use_signal(|| None::<String>);

    rsx! {
        div { class: "space-y-5",
            if let Some(ref fb) = *feedback.read() {
                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                    "{fb}"
                }
            }

            // Receive & Send Header Card
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div {
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Receive Scruple On-Chain (L1)"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Deterministic SQIsign HD address (scruple-hd-v1). Minimum output: {format_grains_exact(L1_DUST_FLOOR_GRAINS)}."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            send_error.set(None);
                            send_txid.set(None);
                            fee_preview.set(None);
                            show_send_modal.set(true);
                        },
                        SendIcon { class: "w-3.5 h-3.5".to_string() }
                        "Send On-Chain"
                    }
                }

                if let Some(ref addr) = receive_addr {
                    div { class: "flex flex-col sm:flex-row items-center gap-4 rounded-xl border border-border/80 bg-muted/20 p-4",
                        div { class: "w-36 h-36 p-1.5 bg-white rounded-xl border border-border shrink-0",
                            QrCodeSvg {
                                value: addr.clone(),
                                label: Some("Scruple L1 receive address QR".to_string()),
                                class: Some("w-full h-full".to_string()),
                            }
                        }
                        div { class: "flex-1 min-w-0 space-y-2.5 w-full",
                            div { class: "p-2.5 rounded-lg bg-background border border-border text-xs font-mono break-all text-foreground",
                                "{addr}"
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                CopyButton {
                                    value: addr.clone(),
                                    label: Some("Copy Address".to_string()),
                                    icon: true,
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-3 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        spawn(async move {
                                            match scruple::allocate_receive_address().await {
                                                Ok(new_addr) => feedback.set(Some(format!(
                                                    "Generated new receive address {}",
                                                    truncate_mid(&new_addr, 12, 8)
                                                ))),
                                                Err(e) => feedback.set(Some(format!("Address error: {e}"))),
                                            }
                                        });
                                    },
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "New Address"
                                }
                                {
                                    #[cfg(feature = "external_payment_uris")]
                                    {
                                        let href = format!("scruple:{addr}");
                                        rsx! {
                                            a {
                                                href: "{href}",
                                                class: "px-3 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                                                "Open URI"
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "external_payment_uris"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Pending Unconfirmed Outgoing Txs (FSS-RBF eligible)
            if !pending_txs.is_empty() {
                section { class: "rounded-2xl border border-amber-500/35 bg-card p-5 space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Pending Unconfirmed Sends ({pending_txs.len()})"
                        }
                        span { class: "text-[11px] text-amber-600 dark:text-amber-400 font-medium",
                            "Ownership-Proven FSS-RBF Ready"
                        }
                    }
                    div { class: "space-y-2",
                        for ptx in pending_txs.iter() {
                            {
                                let txid = ptx.txid.clone();
                                let txid_bump = txid.clone();
                                rsx! {
                                    div {
                                        key: "{txid}",
                                        class: "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-mono font-semibold text-foreground",
                                                "{truncate_mid(&txid, 14, 10)}"
                                            }
                                            p { class: "text-muted-foreground",
                                                "Current fee: {format_grains_exact(ptx.fee_grains)} · {ptx.inputs.len()} input(s)"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg bg-amber-500/15 hover:bg-amber-500/25 text-amber-800 dark:text-amber-200 font-semibold transition cursor-pointer",
                                            onclick: move |_| {
                                                rbf_error.set(None);
                                                rbf_target_txid.set(Some(txid_bump.clone()));
                                            },
                                            "Bump Fee (FSS-RBF)"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // UTXO Coin Control
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground",
                        "UTXO Coin Control ({utxos.len()})"
                    }
                    span { class: "text-[11px] text-muted-foreground",
                        "Freeze outputs to exclude them from sends"
                    }
                }
                if utxos.is_empty() {
                    p { class: "text-xs text-muted-foreground", "No on-chain UTXOs discovered yet." }
                } else {
                    div { class: "divide-y divide-border/60",
                        for utxo in utxos.iter() {
                            {
                                let op_key = outpoint_key(&utxo.outpoint);
                                let op_key_toggle = op_key.clone();
                                let is_frozen = frozen_set.iter().any(|k| k == &op_key);
                                rsx! {
                                    div {
                                        key: "{op_key}",
                                        class: "py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                                        div { class: "space-y-0.5 min-w-0",
                                            div { class: "flex items-center gap-2",
                                                span { class: "font-mono font-semibold text-foreground",
                                                    "{format_scruple_auto(utxo.amount_grains)}"
                                                }
                                                if is_frozen {
                                                    span { class: "px-1.5 py-0.5 rounded bg-sky-500/15 text-sky-700 dark:text-sky-300 text-[10px] font-medium",
                                                        "Frozen"
                                                    }
                                                } else if !utxo.mature {
                                                    span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-medium",
                                                        "Immature"
                                                    }
                                                } else if utxo.spent_in_mempool {
                                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium",
                                                        "Mempool Spend"
                                                    }
                                                } else {
                                                    span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-medium",
                                                        "Spendable"
                                                    }
                                                }
                                            }
                                            p { class: "text-[11px] font-mono text-muted-foreground",
                                                "Outpoint {op_key} · HD #{utxo.hd_index}"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                let k = op_key_toggle.clone();
                                                let next = !is_frozen;
                                                spawn(async move {
                                                    if let Err(e) = scruple::set_utxo_frozen(&k, next).await {
                                                        feedback.set(Some(format!("UTXO update failed: {e}")));
                                                    }
                                                });
                                            },
                                            LockIcon { class: "w-3 h-3".to_string() }
                                            if is_frozen { "Unfreeze" } else { "Freeze" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // On-Chain History
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                h2 { class: "text-sm font-semibold text-foreground", "On-Chain Transaction History" }
                if history.is_empty() {
                    p { class: "text-xs text-muted-foreground", "No on-chain transactions synced yet." }
                } else {
                    div { class: "divide-y divide-border/60",
                        for row in history.iter().take(30) {
                            {
                                let incoming = row.net_delta_grains >= 0;
                                let abs_grains = row.net_delta_grains.unsigned_abs();
                                let sign = if incoming { "+" } else { "-" };
                                let tone = if incoming {
                                    "text-emerald-600 dark:text-emerald-400"
                                } else {
                                    "text-foreground"
                                };
                                rsx! {
                                    div {
                                        key: "{row.txid}",
                                        class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-mono font-medium text-foreground",
                                                "{truncate_mid(&row.txid, 12, 10)}"
                                            }
                                            p { class: "text-[11px] text-muted-foreground",
                                                if row.confirmed {
                                                    "Confirmed (height #{row.height.unwrap_or(0)})"
                                                } else {
                                                    "Unconfirmed (mempool)"
                                                }
                                            }
                                        }
                                        div { class: "text-right shrink-0",
                                            span { class: "font-mono font-semibold {tone}",
                                                "{sign}{format_scruple_auto(abs_grains)}"
                                            }
                                            if let Some(fee) = row.fee_grains {
                                                p { class: "text-[10px] font-mono text-muted-foreground",
                                                    "fee {format_grains_exact(fee)}"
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

            // Electrum & Startup Settings
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex items-center gap-2",
                    ShieldIcon { class: "w-4 h-4 text-teal-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Electrum Server & Startup"
                    }
                }
                div { class: "flex flex-col sm:flex-row gap-2",
                    input {
                        r#type: "url",
                        class: "flex-1 px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                        placeholder: "{DEFAULT_ELECTRUM_URL}",
                        value: "{electrum_input.read()}",
                        oninput: move |evt| electrum_input.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer shrink-0",
                        onclick: move |_| {
                            let url = electrum_input.peek().clone();
                            spawn(async move {
                                match scruple::set_electrum_url(&url).await {
                                    Ok(()) => feedback.set(Some("Electrum endpoint saved & synced.".to_string())),
                                    Err(e) => feedback.set(Some(format!("Electrum error: {e}"))),
                                }
                            });
                        },
                        "Save Endpoint"
                    }
                }
                label { class: "flex items-center justify-between gap-3 pt-2 border-t border-border/60 cursor-pointer",
                    div {
                        span { class: "text-xs font-medium text-foreground block",
                            "Auto-load Scruple wallet on login"
                        }
                        span { class: "text-[11px] text-muted-foreground",
                            "Keep off for zero background traffic until you open /scruplewallet."
                        }
                    }
                    input {
                        r#type: "checkbox",
                        class: "rounded border-border",
                        checked: prefs.auto_load,
                        onchange: move |evt| {
                            let next = evt.checked();
                            scruple::update_scruple_prefs(move |p| p.auto_load = next);
                        },
                    }
                }
            }

            // ── Send L1 Modal ──
            if *show_send_modal.read() {
                Modal {
                    open: show_send_modal,
                    on_close: move |_| show_send_modal.set(false),
                    title: "Send Scruple On-Chain (L1)".to_string(),
                    size: ModalSize::Md,
                    class: "p-5 rounded-2xl space-y-4".to_string(),
                    if let Some(ref txid) = *send_txid.read() {
                        div { class: "space-y-3 text-center",
                            p { class: "text-xs font-semibold text-emerald-600 dark:text-emerald-400",
                                "Transaction signed (SQIsign) and broadcast!"
                            }
                            div { class: "p-2.5 rounded-lg bg-muted/50 border border-border text-xs font-mono break-all",
                                "{txid}"
                            }
                            CopyButton {
                                value: txid.clone(),
                                label: Some("Copy TxID".to_string()),
                                icon: true,
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            div { class: "space-y-1",
                                label { class: "text-xs font-medium text-foreground", "Recipient Address" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                    placeholder: "xsl1p… or xsl1z…",
                                    value: "{recipient_addr.read()}",
                                    oninput: move |evt| recipient_addr.set(evt.value()),
                                }
                            }
                            label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *send_max.read(),
                                    onchange: move |evt| send_max.set(evt.checked()),
                                }
                                span { "Sweep all mature, unfrozen L1 UTXOs (Send Max)" }
                            }
                            if !*send_max.read() {
                                div { class: "space-y-1",
                                    div { class: "flex items-center justify-between",
                                        label { class: "text-xs font-medium text-foreground", "Amount" }
                                        button {
                                            r#type: "button",
                                            class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                            onclick: move |_| {
                                                let next = !*in_xsl.peek();
                                                in_xsl.set(next);
                                            },
                                            if *in_xsl.read() { "Unit: XSL" } else { "Unit: grains" }
                                        }
                                    }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                                        placeholder: if *in_xsl.read() { "e.g. 0.5" } else { "e.g. 50000" },
                                        value: "{amount_input.read()}",
                                        oninput: move |evt| amount_input.set(evt.value()),
                                    }
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "text-xs font-medium text-foreground",
                                    "Custom Fee Rate in grains/byte (optional)"
                                }
                                input {
                                    r#type: "number",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                    placeholder: "Auto from Electrum",
                                    value: "{fee_rate_input.read()}",
                                    oninput: move |evt| fee_rate_input.set(evt.value()),
                                }
                            }
                            if let Some(ref est) = *fee_preview.read() {
                                div { class: "rounded-xl border border-border bg-muted/30 p-3 text-xs space-y-1",
                                    p { class: "font-medium text-foreground",
                                        "Estimated Fee: {format_grains_exact(est.fee_grains)} ({est.estimated_bytes} B @ {est.fee_rate_per_byte} gr/B)"
                                    }
                                    p { class: "text-muted-foreground",
                                        "Inputs: {est.input_count} · Sendable: {format_scruple_auto(est.sendable_amount_grains)}"
                                    }
                                }
                            }
                            if let Some(ref err) = *send_error.read() {
                                p { class: "text-xs text-destructive", "{err}" }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let is_max = *send_max.peek();
                                        let raw_amt = amount_input.peek().clone();
                                        let xsl = *in_xsl.peek();
                                        let fee_override = fee_rate_input.peek().trim().parse::<u64>().ok();
                                        let amt_opt = if is_max {
                                            None
                                        } else {
                                            match parse_scruple_input_to_grains(&raw_amt, xsl) {
                                                Ok(g) => Some(g),
                                                Err(e) => {
                                                    send_error.set(Some(e));
                                                    return;
                                                }
                                            }
                                        };
                                        send_error.set(None);
                                        spawn(async move {
                                            match scruple::estimate_l1_fee(amt_opt, fee_override).await {
                                                Ok(est) => fee_preview.set(Some(est)),
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                        });
                                    },
                                    "Estimate Fee"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *send_busy.read(),
                                    class: "flex-1 py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        let addr = recipient_addr.peek().trim().to_string();
                                        if addr.is_empty() {
                                            send_error.set(Some("Enter a recipient xsl1p… / xsl1z… address".into()));
                                            return;
                                        }
                                        let is_max = *send_max.peek();
                                        let raw_amt = amount_input.peek().clone();
                                        let xsl = *in_xsl.peek();
                                        let fee_override = fee_rate_input.peek().trim().parse::<u64>().ok();
                                        let grains = if is_max {
                                            0
                                        } else {
                                            match parse_scruple_input_to_grains(&raw_amt, xsl) {
                                                Ok(g) => g,
                                                Err(e) => {
                                                    send_error.set(Some(e));
                                                    return;
                                                }
                                            }
                                        };
                                        send_busy.set(true);
                                        send_error.set(None);
                                        spawn(async move {
                                            let res = if is_max {
                                                scruple::send_l1_max(&addr, fee_override).await
                                            } else {
                                                scruple::send_l1(&addr, grains, fee_override).await
                                            };
                                            match res {
                                                Ok(sent) => send_txid.set(Some(sent.txid)),
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                            send_busy.set(false);
                                        });
                                    },
                                    if *send_busy.read() { "Signing & Broadcasting…" } else { "Sign & Send L1" }
                                }
                            }
                        }
                    }
                }
            }

            // ── FSS-RBF Fee Bump Modal ──
            if let Some(ref target_tx) = *rbf_target_txid.read() {
                {
                    let target_for_submit = target_tx.clone();
                    let open_sig = use_signal(|| true);
                    rsx! {
                        Modal {
                            open: open_sig,
                            on_close: move |_| rbf_target_txid.set(None),
                            title: "Ownership-Proven FSS-RBF Fee Bump".to_string(),
                            size: ModalSize::Sm,
                            class: "p-5 rounded-2xl space-y-4".to_string(),
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Replace unconfirmed transaction {truncate_mid(target_tx, 10, 8)} by paying an additional fee from your change output while preserving all recipient outputs."
                            }
                            div { class: "space-y-1",
                                label { class: "text-xs font-medium text-foreground", "Additional Fee (grains)" }
                                input {
                                    r#type: "number",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                                    value: "{rbf_extra_fee.read()}",
                                    oninput: move |evt| rbf_extra_fee.set(evt.value()),
                                }
                            }
                            if let Some(ref err) = *rbf_error.read() {
                                p { class: "text-xs text-destructive", "{err}" }
                            }
                            button {
                                r#type: "button",
                                disabled: *rbf_busy.read(),
                                class: "w-full py-2.5 rounded-xl bg-amber-500 text-white text-xs font-semibold hover:bg-amber-600 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    let old_tx = target_for_submit.clone();
                                    let extra = match rbf_extra_fee.peek().trim().parse::<u64>() {
                                        Ok(v) if v > 0 => v,
                                        _ => {
                                            rbf_error.set(Some("Enter a positive additional fee in grains".into()));
                                            return;
                                        }
                                    };
                                    rbf_busy.set(true);
                                    rbf_error.set(None);
                                    spawn(async move {
                                        match scruple::bump_l1_tx_fee(&old_tx, extra).await {
                                            Ok(res) => {
                                                feedback.set(Some(format!(
                                                    "FSS-RBF replacement broadcast: {}",
                                                    truncate_mid(&res.txid, 12, 8)
                                                )));
                                                rbf_target_txid.set(None);
                                            }
                                            Err(e) => rbf_error.set(Some(e)),
                                        }
                                        rbf_busy.set(false);
                                    });
                                },
                                if *rbf_busy.read() { "Signing Replacement…" } else { "Broadcast Fee Bump" }
                            }
                        }
                    }
                }
            }
        }
    }
}
