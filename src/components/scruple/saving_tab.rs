//! Saving Tab (Self-Custodial Scruple L1 On-Chain HD Wallet) for `/scruplewallet`:
//! - Receive: Bech32m `xsl1p...` QR + dynamic `scruple:<addr>?amount=&memo=` URI builder + explorer link
//! - Send: Single or Batch (up to 64 outputs), live Eco/Normal/Priority/Custom fees, `fast_fluff`,
//!   and 2-step Confirm Send `Modal` with 4-char-grouped full address & `is_high_fee` warning
//! - Pending Spends: Hoisted unconditional FSS-RBF Fee-Bump `Modal` & Clear Stale Pending `ConfirmModal`
//! - Coins (UTXO Manager): Coinbase `x/24` maturity, Freeze/Unfreeze, and inline UTXO label editor

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_xsl_number};
use nostrblue_protocol::scruple_uri::{
    explorer_address_url, explorer_tx_url, format_l1_payment_uri, parse_scruple_input,
    ParsedScrupleInput,
};
use nostrblue_scruple::onchain::{is_high_fee, outpoint_key, L1FeeEstimate};
use nostrblue_scruple::{L1_DUST_FLOOR_GRAINS, MAINNET_COINBASE_MATURITY};
use nostrblue_ui::{ConfirmModal, Modal, ModalBody, ModalFooter, ModalSize};

use super::{
    format_address_grouped, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
    ScruplePrefillAction,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, ArrowUpIcon, CheckCircleIcon, DownloadIcon, ExternalLinkIcon, LockIcon,
    PlusIcon, QrCodeIcon, RefreshIcon, SendIcon, TrashIcon,
};
use crate::components::QrCodeSvg;
use crate::stores::scruple::{self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SavingSubTab {
    Receive,
    Send,
    Coins,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeeTierChoice {
    Eco,
    Normal,
    Priority,
    Custom,
}

#[derive(Clone, Debug)]
struct PendingConfirmSend {
    recipients: Vec<(String, u64)>,
    fee_rate: Option<u64>,
    fast_fluff: bool,
    send_max: bool,
    estimated_fee: Option<u64>,
}

#[component]
pub fn ScrupleSavingTab(
    prefill: Signal<Option<ScruplePrefillAction>>,
    on_open_qr_scanner: EventHandler<()>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_xsl = unit == ScrupleDisplayUnit::Xsl;
    let current_addr = store.current_l1_address().read().clone().unwrap_or_default();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let chain_height = *store.l1_chain_height().read();
    let fee_presets = *store.l1_fee_presets().read();
    let utxos = store.l1_utxos().read().clone();
    let frozen_ops = store.l1_frozen_outpoints().read().clone();
    let utxo_labels = store.l1_utxo_labels().read().clone();
    let pending_txs = store.l1_pending_txs().read().clone();

    let mut sub_tab = use_signal(|| SavingSubTab::Receive);

    // Receive URI builder state
    let mut rx_req_amount = use_signal(String::new);
    let mut rx_req_memo = use_signal(String::new);
    let mut alloc_busy = use_signal(|| false);

    // Send state (single + batch)
    let mut batch_mode = use_signal(|| false);
    let mut to_addr = use_signal(String::new);
    let mut amount_input = use_signal(String::new);
    let mut batch_rows = use_signal(|| vec![(String::new(), String::new())]);
    let mut fee_tier = use_signal(|| FeeTierChoice::Normal);
    let mut custom_fee_rate = use_signal(String::new);
    let mut fast_fluff = use_signal(|| false);
    let mut fee_est = use_signal(|| Option::<L1FeeEstimate>::None);
    let mut send_busy = use_signal(|| false);
    let mut send_feedback = use_signal(|| Option::<Result<String, String>>::None);

    // 2-step Confirm Send Modal (unconditionally hoisted)
    let mut confirm_open = use_signal(|| false);
    let mut confirm_payload = use_signal(|| Option::<PendingConfirmSend>::None);

    // Hoisted unconditional FSS-RBF Fee-Bump Modal (P0-4 invariant!)
    let mut rbf_modal_open = use_signal(|| false);
    let mut rbf_txid = use_signal(String::new);
    let mut rbf_add_fee = use_signal(|| "5000".to_string());
    let mut rbf_busy = use_signal(|| false);
    let mut rbf_error = use_signal(|| Option::<String>::None);

    // Clear Stale Pending ConfirmModal state
    let mut clear_pending_txid = use_signal(|| Option::<String>::None);

    // Inline UTXO label editor state
    let mut editing_utxo_op = use_signal(|| Option::<String>::None);
    let mut editing_utxo_text = use_signal(String::new);

    // Consume cross-tab `PayL1Request` prefill from QR scanner or banners.
    use_effect(move || {
        let action = prefill.read().clone();
        if let Some(ScruplePrefillAction::PayL1Request {
            address,
            amount_grains,
            memo: _,
        }) = action
        {
            sub_tab.set(SavingSubTab::Send);
            batch_mode.set(false);
            to_addr.set(address);
            if let Some(g) = amount_grains {
                let cur_unit = SCRUPLE_WALLET.resolve().prefs().peek().display_unit;
                let formatted = match cur_unit {
                    ScrupleDisplayUnit::Xsl => format_xsl_number(g).replace(',', ""),
                    ScrupleDisplayUnit::Grains => g.to_string(),
                };
                amount_input.set(formatted);
            }
            send_feedback.set(None);
            prefill.set(None);
        }
    });

    let selected_fee_rate = match *fee_tier.read() {
        FeeTierChoice::Eco => Some(fee_presets.min),
        FeeTierChoice::Normal => Some(fee_presets.normal),
        FeeTierChoice::Priority => Some(fee_presets.priority),
        FeeTierChoice::Custom => custom_fee_rate
            .read()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&r| r > 0),
    };

    let rx_uri = {
        let amt_opt = parse_scruple_input_to_grains(&rx_req_amount.read(), in_xsl).ok();
        let memo_raw = rx_req_memo.read().clone();
        let memo_opt = (!memo_raw.trim().is_empty()).then_some(memo_raw.as_str());
        if current_addr.is_empty() {
            String::new()
        } else {
            format_l1_payment_uri(&current_addr, amt_opt, memo_opt)
                .unwrap_or_else(|_| current_addr.clone())
        }
    };

    rsx! {
        div { class: "space-y-4",
            // Sub-tab switcher
            div { class: "inline-flex items-center p-1 rounded-xl bg-muted/60 border border-border/70 gap-1",
                for (tab, label, badge) in [
                    (SavingSubTab::Receive, "Receive", 0usize),
                    (SavingSubTab::Send, "Send", 0usize),
                    (SavingSubTab::Coins, "Coins", utxos.len()),
                ] {
                    {
                        let active = *sub_tab.read() == tab;
                        rsx! {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if active {
                                    "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                                },
                                onclick: move |_| sub_tab.set(tab),
                                span { "{label}" }
                                if badge > 0 {
                                    span { class: "px-1.5 py-0.2 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold tabular-nums",
                                        "{badge}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Pending Outgoing L1 Transactions (always visible when active) ──
            if !pending_txs.is_empty() {
                section { class: "rounded-2xl border border-amber-500/35 bg-amber-500/[0.06] p-4 space-y-2.5",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-amber-700 dark:text-amber-300",
                        "Pending Outgoing L1 Transactions ({pending_txs.len()})"
                    }
                    div { class: "space-y-2",
                        for ptx in pending_txs.iter() {
                            {
                                let txid = ptx.txid.clone();
                                let txid_rbf = txid.clone();
                                let txid_clear = txid.clone();
                                let tx_url = explorer_tx_url(&txid);
                                let input_sum: u64 = ptx
                                    .inputs
                                    .iter()
                                    .fold(0u64, |acc, i| acc.saturating_add(i.amount_grains));
                                rsx! {
                                    div {
                                        key: "{txid}",
                                        class: "rounded-xl border border-border bg-card p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{format_scruple_unit(input_sum, unit)}"
                                                }
                                                span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                    "Fee {format_grains_exact(ptx.fee_grains)}"
                                                }
                                                if ptx.fast_fluff {
                                                    span { class: "px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-medium",
                                                        "Instant 0-conf"
                                                    }
                                                }
                                            }
                                            a {
                                                href: "{tx_url}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "inline-flex items-center gap-1 font-mono text-[11px] text-primary hover:underline",
                                                "{truncate_mid(&txid, 12, 10)}"
                                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5",
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 cursor-pointer",
                                                onclick: move |_| {
                                                    rbf_txid.set(txid_rbf.clone());
                                                    rbf_error.set(None);
                                                    rbf_modal_open.set(true);
                                                },
                                                ArrowUpIcon { class: "w-3 h-3".to_string() }
                                                "Speed Up (RBF)"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                                onclick: move |_| clear_pending_txid.set(Some(txid_clear.clone())),
                                                "Clear Stale"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            match *sub_tab.read() {
                SavingSubTab::Receive => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                DownloadIcon { class: "w-4 h-4 text-teal-500".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Receive to Saving (Self-Custodial L1)"
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: *alloc_busy.read(),
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    alloc_busy.set(true);
                                    spawn(async move {
                                        let _ = scruple::allocate_receive_address().await;
                                        alloc_busy.set(false);
                                    });
                                },
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Fresh Address"
                            }
                        }

                        if !current_addr.is_empty() {
                            div { class: "flex flex-col sm:flex-row items-center sm:items-start gap-5",
                                div { class: "p-3 rounded-2xl bg-white border border-border shrink-0",
                                    QrCodeSvg {
                                        value: rx_uri.clone(),
                                        label: Some("Scruple L1 Receive QR".to_string()),
                                        class: Some("w-44 h-44".to_string()),
                                    }
                                }
                                div { class: "flex-1 min-w-0 w-full space-y-3",
                                    div { class: "p-3 rounded-xl bg-muted/40 border border-border font-mono text-xs break-all select-all",
                                        "{current_addr}"
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                        input {
                                            r#type: "text",
                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                            placeholder: if in_xsl { "Optional request XSL (e.g. 2.5)" } else { "Optional request grains" },
                                            value: "{rx_req_amount.read()}",
                                            oninput: move |evt| rx_req_amount.set(evt.value()),
                                        }
                                        input {
                                            r#type: "text",
                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            placeholder: "Optional payment memo",
                                            value: "{rx_req_memo.read()}",
                                            oninput: move |evt| rx_req_memo.set(evt.value()),
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-2",
                                        CopyButton {
                                            value: current_addr.clone(),
                                            label: Some("Copy Address".to_string()),
                                            class: Some("inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer".to_string()),
                                            copied_class: Some("inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 text-white text-xs font-semibold".to_string()),
                                            icon: true,
                                        }
                                        if rx_uri != current_addr {
                                            CopyButton {
                                                value: rx_uri.clone(),
                                                label: Some("Copy Payment URI".to_string()),
                                                icon: true,
                                            }
                                        }
                                        a {
                                            href: "{explorer_address_url(&current_addr)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                            "Explorer"
                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },

                SavingSubTab::Send => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                SendIcon { class: "w-4 h-4 text-teal-500".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Send from Saving (L1)"
                                }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline cursor-pointer",
                                    onclick: move |_| on_open_qr_scanner.call(()),
                                    QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Scan QR"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*batch_mode.peek();
                                        batch_mode.set(next);
                                        send_feedback.set(None);
                                    },
                                    if *batch_mode.read() { "Single Mode" } else { "Batch (up to 64)" }
                                }
                            }
                        }

                        if !*batch_mode.read() {
                            div { class: "space-y-3",
                                div { class: "space-y-1",
                                    label { class: "text-xs font-medium text-foreground", "Destination Address or scruple: URI" }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                        placeholder: "xsl1p… or scruple:xsl1p…?amount=…",
                                        value: "{to_addr.read()}",
                                        oninput: move |evt| {
                                            let val = evt.value();
                                            if let Ok(ParsedScrupleInput::L1PaymentRequest { address, amount_grains, .. }) =
                                                parse_scruple_input(&val)
                                                && val.to_ascii_lowercase().starts_with("scruple:")
                                            {
                                                to_addr.set(address);
                                                if let Some(g) = amount_grains {
                                                    let formatted = if in_xsl {
                                                        format_xsl_number(g).replace(',', "")
                                                    } else {
                                                        g.to_string()
                                                    };
                                                    amount_input.set(formatted);
                                                }
                                            } else {
                                                to_addr.set(val);
                                            }
                                            send_feedback.set(None);
                                        },
                                    }
                                }

                                div { class: "space-y-1",
                                    div { class: "flex items-center justify-between text-xs",
                                        label { class: "font-medium text-foreground",
                                            if in_xsl { "Amount (XSL)" } else { "Amount (grains)" }
                                        }
                                        span { class: "font-mono text-muted-foreground tabular-nums",
                                            "Spendable: {format_scruple_unit(l1_spendable, unit)}"
                                        }
                                    }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-base font-mono text-foreground",
                                        placeholder: if in_xsl { "e.g. 1.0" } else { "e.g. 100000000" },
                                        value: "{amount_input.read()}",
                                        oninput: move |evt| {
                                            amount_input.set(evt.value());
                                            send_feedback.set(None);
                                        },
                                    }
                                    p { class: "text-[11px] text-muted-foreground tabular-nums",
                                        "Minimum L1 output: {format_grains_exact(L1_DUST_FLOOR_GRAINS)}"
                                    }
                                }
                            }
                        } else {
                            // Batch recipient rows (up to 64 outputs)
                            div { class: "space-y-2",
                                for (idx, (addr_val, amt_val)) in batch_rows.read().iter().enumerate() {
                                    div {
                                        key: "batch-{idx}",
                                        class: "grid grid-cols-1 sm:grid-cols-[1fr_140px_auto] gap-2 items-center",
                                        input {
                                            r#type: "text",
                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                            placeholder: "Recipient #{idx + 1} (xsl1p…)",
                                            value: "{addr_val}",
                                            oninput: move |evt| {
                                                let mut rows = batch_rows.peek().clone();
                                                if let Some(r) = rows.get_mut(idx) {
                                                    r.0 = evt.value();
                                                }
                                                batch_rows.set(rows);
                                            },
                                        }
                                        input {
                                            r#type: "text",
                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                            placeholder: if in_xsl { "XSL" } else { "grains" },
                                            value: "{amt_val}",
                                            oninput: move |evt| {
                                                let mut rows = batch_rows.peek().clone();
                                                if let Some(r) = rows.get_mut(idx) {
                                                    r.1 = evt.value();
                                                }
                                                batch_rows.set(rows);
                                            },
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: batch_rows.read().len() <= 1,
                                            class: "p-2 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 disabled:opacity-30 cursor-pointer",
                                            onclick: move |_| {
                                                let mut rows = batch_rows.peek().clone();
                                                if rows.len() > 1 {
                                                    rows.remove(idx);
                                                    batch_rows.set(rows);
                                                }
                                            },
                                            TrashIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                                if batch_rows.read().len() < 64 {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let mut rows = batch_rows.peek().clone();
                                            rows.push((String::new(), String::new()));
                                            batch_rows.set(rows);
                                        },
                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Add Recipient"
                                    }
                                }
                            }
                        }

                        // Live Fee Tier Selector (Eco / Normal / Priority / Custom)
                        div { class: "space-y-2",
                            label { class: "text-xs font-medium text-foreground block", "Network Fee Rate" }
                            div { class: "grid grid-cols-4 gap-2 text-xs",
                                for (tier, label, rate_opt) in [
                                    (FeeTierChoice::Eco, "Eco", Some(fee_presets.min)),
                                    (FeeTierChoice::Normal, "Normal", Some(fee_presets.normal)),
                                    (FeeTierChoice::Priority, "Priority", Some(fee_presets.priority)),
                                    (FeeTierChoice::Custom, "Custom", None),
                                ] {
                                    {
                                        let active = *fee_tier.read() == tier;
                                        rsx! {
                                            button {
                                                key: "{label}",
                                                r#type: "button",
                                                class: if active {
                                                    "p-2 rounded-xl border-2 border-primary bg-primary/10 text-center cursor-pointer"
                                                } else {
                                                    "p-2 rounded-xl border border-border bg-background hover:bg-accent text-center cursor-pointer"
                                                },
                                                onclick: move |_| fee_tier.set(tier),
                                                div { class: "font-semibold text-foreground", "{label}" }
                                                if let Some(r) = rate_opt {
                                                    div { class: "text-[10px] font-mono text-muted-foreground tabular-nums",
                                                        "{r} gr/B"
                                                    }
                                                } else {
                                                    div { class: "text-[10px] text-muted-foreground", "gr/B" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if *fee_tier.read() == FeeTierChoice::Custom {
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                    placeholder: "Custom fee rate in grains/byte (e.g. 5)",
                                    value: "{custom_fee_rate.read()}",
                                    oninput: move |evt| custom_fee_rate.set(evt.value()),
                                }
                            }
                        }

                        label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *fast_fluff.read(),
                                onchange: move |evt| fast_fluff.set(evt.checked()),
                            }
                            span { "Instant 0-conf broadcast (fast_fluff — skips privacy stem delay for point-of-sale speed)" }
                        }

                        if let Some(ref est) = *fee_est.read() {
                            div { class: "rounded-xl bg-muted/40 border border-border px-3 py-2 text-xs font-mono text-muted-foreground tabular-nums",
                                "Estimated fee: {format_grains_exact(est.fee_grains)} · {est.estimated_bytes} bytes · {est.input_count} input(s)"
                            }
                        }

                        if let Some(ref fb) = *send_feedback.read() {
                            match fb {
                                Ok(ok) => rsx! {
                                    div { class: "flex items-center gap-2 text-xs text-emerald-600 dark:text-emerald-400",
                                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { class: "break-all", "{ok}" }
                                    }
                                },
                                Err(err) => rsx! {
                                    p { class: "text-xs text-destructive break-words", "{err}" }
                                },
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: *send_busy.read(),
                                class: "flex-1 py-2.5 px-4 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    let is_batch = *batch_mode.peek();
                                    let rate = selected_fee_rate;
                                    let ff = *fast_fluff.peek();
                                    let mut recipients: Vec<(String, u64)> = Vec::new();
                                    if is_batch {
                                        for (a, amt_s) in batch_rows.peek().iter() {
                                            let a_t = a.trim();
                                            if a_t.is_empty() && amt_s.trim().is_empty() {
                                                continue;
                                            }
                                            match parse_scruple_input_to_grains(amt_s, in_xsl) {
                                                Ok(g) => recipients.push((a_t.to_string(), g)),
                                                Err(e) => {
                                                    send_feedback.set(Some(Err(e)));
                                                    return;
                                                }
                                            }
                                        }
                                        if recipients.is_empty() {
                                            send_feedback.set(Some(Err("Add at least one recipient".to_string())));
                                            return;
                                        }
                                    } else {
                                        let a = to_addr.peek().trim().to_string();
                                        if a.is_empty() {
                                            send_feedback.set(Some(Err("Enter a destination Scruple address".to_string())));
                                            return;
                                        }
                                        let g = match parse_scruple_input_to_grains(&amount_input.peek(), in_xsl) {
                                            Ok(g) => g,
                                            Err(e) => {
                                                send_feedback.set(Some(Err(e)));
                                                return;
                                            }
                                        };
                                        recipients.push((a, g));
                                    }
                                    let total_out: u64 = recipients.iter().map(|(_, g)| *g).sum();
                                    send_feedback.set(None);
                                    spawn(async move {
                                        let est_fee = scruple::estimate_l1_fee(Some(total_out), rate)
                                            .await
                                            .ok()
                                            .inspect(|e| fee_est.set(Some(e.clone())))
                                            .map(|e| e.fee_grains);
                                        confirm_payload.set(Some(PendingConfirmSend {
                                            recipients,
                                            fee_rate: rate,
                                            fast_fluff: ff,
                                            send_max: false,
                                            estimated_fee: est_fee,
                                        }));
                                        confirm_open.set(true);
                                    });
                                },
                                "Review & Send"
                            }
                            if !*batch_mode.read() {
                                button {
                                    r#type: "button",
                                    disabled: *send_busy.read() || l1_spendable < L1_DUST_FLOOR_GRAINS,
                                    class: "px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        let a = to_addr.peek().trim().to_string();
                                        if a.is_empty() {
                                            send_feedback.set(Some(Err("Enter a destination Scruple address first".to_string())));
                                            return;
                                        }
                                        let rate = selected_fee_rate;
                                        let ff = *fast_fluff.peek();
                                        send_feedback.set(None);
                                        spawn(async move {
                                            let est_fee = scruple::estimate_l1_fee(None, rate)
                                                .await
                                                .ok()
                                                .inspect(|e| fee_est.set(Some(e.clone())))
                                                .map(|e| e.fee_grains);
                                            let est_net = l1_spendable.saturating_sub(est_fee.unwrap_or(0));
                                            confirm_payload.set(Some(PendingConfirmSend {
                                                recipients: vec![(a, est_net)],
                                                fee_rate: rate,
                                                fast_fluff: ff,
                                                send_max: true,
                                                estimated_fee: est_fee,
                                            }));
                                            confirm_open.set(true);
                                        });
                                    },
                                    "Send Max"
                                }
                            }
                        }
                    }
                },

                SavingSubTab::Coins => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-semibold text-foreground",
                                "L1 Coins / UTXOs ({utxos.len()})"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Freeze coins to lock them out of automatic sends"
                            }
                        }
                        if utxos.is_empty() {
                            p { class: "py-6 text-center text-xs text-muted-foreground",
                                "No L1 UTXOs yet. Receive Scruple on Saving to see individual coins."
                            }
                        } else {
                            div { class: "divide-y divide-border/60",
                                for u in utxos.iter() {
                                    {
                                        let op_key = outpoint_key(&u.outpoint);
                                        let op_freeze = op_key.clone();
                                        let op_edit = op_key.clone();
                                        let is_frozen = frozen_ops.iter().any(|k| k == &op_key);
                                        let label_val = utxo_labels.get(&op_key).cloned().unwrap_or_default();
                                        let label_init = label_val.clone();
                                        let confs = if u.outpoint.height > 0 && chain_height >= u.outpoint.height {
                                            chain_height.saturating_sub(u.outpoint.height).saturating_add(1)
                                        } else {
                                            0
                                        };
                                        let immature = u.is_coinbase && confs < MAINNET_COINBASE_MATURITY;
                                        let is_editing = editing_utxo_op.read().as_deref() == Some(op_key.as_str());
                                        rsx! {
                                            div {
                                                key: "{op_key}",
                                                class: "py-3 space-y-2 text-xs",
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    div { class: "min-w-0 space-y-0.5",
                                                        div { class: "flex items-center gap-2 flex-wrap",
                                                            span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                                "{format_scruple_unit(u.amount_grains, unit)}"
                                                            }
                                                            if is_frozen {
                                                                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium",
                                                                    LockIcon { class: "w-3 h-3".to_string() }
                                                                    "Frozen"
                                                                }
                                                            }
                                                            if immature {
                                                                span { class: "px-1.5 py-0.5 rounded bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-medium tabular-nums",
                                                                    "Coinbase {confs}/{MAINNET_COINBASE_MATURITY}"
                                                                }
                                                            }
                                                            if !label_val.is_empty() {
                                                                span { class: "px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-medium",
                                                                    "{label_val}"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                            "{op_key} · HD #{u.hd_index} · tx {truncate_mid(&u.txid, 10, 8)}"
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5",
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                            onclick: move |_| {
                                                                editing_utxo_op.set(Some(op_edit.clone()));
                                                                editing_utxo_text.set(label_init.clone());
                                                            },
                                                            if label_val.is_empty() { "Label" } else { "Edit Label" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                            onclick: move |_| {
                                                                let k = op_freeze.clone();
                                                                let next = !is_frozen;
                                                                spawn(async move {
                                                                    let _ = scruple::set_utxo_frozen(&k, next).await;
                                                                });
                                                            },
                                                            if is_frozen { "Unfreeze" } else { "Freeze" }
                                                        }
                                                    }
                                                }
                                                if is_editing {
                                                    {
                                                        let op_save = op_key.clone();
                                                        rsx! {
                                                            div { class: "flex items-center gap-2",
                                                                input {
                                                                    r#type: "text",
                                                                    class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                                    placeholder: "e.g. Cold savings, Mining payout, Change…",
                                                                    value: "{editing_utxo_text.read()}",
                                                                    oninput: move |evt| editing_utxo_text.set(evt.value()),
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "px-2.5 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let k = op_save.clone();
                                                                        let lbl = editing_utxo_text.peek().clone();
                                                                        editing_utxo_op.set(None);
                                                                        spawn(async move {
                                                                            let _ = scruple::set_utxo_label(&k, &lbl).await;
                                                                        });
                                                                    },
                                                                    "Save"
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "px-2 py-1.5 rounded-lg text-[11px] text-muted-foreground hover:bg-accent cursor-pointer",
                                                                    onclick: move |_| editing_utxo_op.set(None),
                                                                    "Cancel"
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
                },
            }

            // ── 2-Step Confirm Send Modal (4-char grouped address + high-fee guard) ──
            Modal {
                open: confirm_open,
                title: Some("Confirm L1 On-Chain Send".to_string()),
                size: ModalSize::Md,
                dismissible: !*send_busy.read(),
                on_close: move |_| {
                    if !*send_busy.peek() {
                        confirm_open.set(false);
                    }
                },
                ModalBody {
                    if let Some(ref payload) = *confirm_payload.read() {
                        {
                            let total_amt: u64 = payload.recipients.iter().map(|(_, g)| *g).sum();
                            let est_fee = payload.estimated_fee.unwrap_or(0);
                            let high_fee = est_fee > 0 && is_high_fee(est_fee, total_amt);
                            rsx! {
                                div { class: "space-y-4 text-xs",
                                    div { class: "space-y-2",
                                        p { class: "font-medium text-muted-foreground",
                                            if payload.recipients.len() == 1 {
                                                "Verify destination address carefully (on-chain transfers are irreversible):"
                                            } else {
                                                "Batch transfer to {payload.recipients.len()} recipients:"
                                            }
                                        }
                                        for (idx, (addr, amt)) in payload.recipients.iter().enumerate() {
                                            div {
                                                key: "cfm-{idx}",
                                                class: "rounded-xl border border-border bg-muted/30 p-3 space-y-1",
                                                div { class: "font-mono text-xs text-foreground break-all leading-relaxed",
                                                    "{format_address_grouped(addr)}"
                                                }
                                                div { class: "font-mono font-bold text-teal-600 dark:text-teal-400 tabular-nums",
                                                    if payload.send_max {
                                                        "Sweep Max (~{format_scruple_unit(*amt, unit)})"
                                                    } else {
                                                        "{format_scruple_unit(*amt, unit)}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-between py-2 border-t border-border/60 tabular-nums",
                                        span { class: "text-muted-foreground", "Estimated Network Fee" }
                                        span { class: "font-mono font-semibold text-foreground",
                                            if est_fee > 0 { "{format_grains_exact(est_fee)}" } else { "Calculated on sign" }
                                        }
                                    }
                                    if high_fee {
                                        div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-800 dark:text-amber-200",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            span {
                                                "High network fee warning: this fee exceeds 5% of the send amount or 0.01 XSL. Consider choosing Eco or Normal."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ModalFooter {
                    button {
                        r#type: "button",
                        disabled: *send_busy.read(),
                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer disabled:opacity-50",
                        onclick: move |_| confirm_open.set(false),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *send_busy.read(),
                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let Some(payload) = confirm_payload.peek().clone() else {
                                return;
                            };
                            send_busy.set(true);
                            send_feedback.set(None);
                            spawn(async move {
                                let res = if payload.send_max {
                                    scruple::send_l1_max(&payload.recipients[0].0, payload.fee_rate).await
                                } else if payload.recipients.len() == 1 {
                                    scruple::send_l1_with_options(
                                        &payload.recipients[0].0,
                                        payload.recipients[0].1,
                                        payload.fee_rate,
                                        payload.fast_fluff,
                                    )
                                    .await
                                } else {
                                    scruple::send_l1_batch(
                                        &payload.recipients,
                                        payload.fee_rate,
                                        payload.fast_fluff,
                                    )
                                    .await
                                };
                                match res {
                                    Ok(sent) => {
                                        send_feedback.set(Some(Ok(format!(
                                            "Broadcast L1 tx {} (fee {}).",
                                            truncate_mid(&sent.txid, 12, 8),
                                            format_grains_exact(sent.fee_grains)
                                        ))));
                                        to_addr.set(String::new());
                                        amount_input.set(String::new());
                                        batch_rows.set(vec![(String::new(), String::new())]);
                                        fee_est.set(None);
                                        confirm_open.set(false);
                                    }
                                    Err(e) => {
                                        send_feedback.set(Some(Err(e)));
                                        confirm_open.set(false);
                                    }
                                }
                                send_busy.set(false);
                            });
                        },
                        if *send_busy.read() { "Signing & Broadcasting…" } else { "Confirm & Broadcast" }
                    }
                }
            }

            // ── Unconditionally Hoisted FSS-RBF Fee-Bump Modal ──
            Modal {
                open: rbf_modal_open,
                title: Some("Speed Up Transaction (FSS-RBF)".to_string()),
                size: ModalSize::Sm,
                dismissible: !*rbf_busy.read(),
                on_close: move |_| {
                    if !*rbf_busy.peek() {
                        rbf_modal_open.set(false);
                    }
                },
                ModalBody {
                    div { class: "space-y-3 text-xs",
                        p { class: "text-muted-foreground leading-relaxed",
                            "Attach an additional fee from your change output using Ownership-Proven FSS-RBF for tx {truncate_mid(&rbf_txid.read(), 10, 8)}."
                        }
                        div { class: "space-y-1",
                            label { class: "font-medium text-foreground", "Additional Fee (grains)" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                value: "{rbf_add_fee.read()}",
                                oninput: move |evt| rbf_add_fee.set(evt.value()),
                            }
                        }
                        if let Some(ref err) = *rbf_error.read() {
                            p { class: "text-destructive break-words", "{err}" }
                        }
                    }
                }
                ModalFooter {
                    button {
                        r#type: "button",
                        disabled: *rbf_busy.read(),
                        class: "px-3.5 py-2 rounded-xl border border-border text-xs font-medium cursor-pointer",
                        onclick: move |_| rbf_modal_open.set(false),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *rbf_busy.read(),
                        class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let txid = rbf_txid.peek().clone();
                            let Ok(add_g) = rbf_add_fee.peek().trim().replace(',', "").parse::<u64>() else {
                                rbf_error.set(Some("Enter a whole number of additional grains".to_string()));
                                return;
                            };
                            if add_g == 0 {
                                rbf_error.set(Some("Additional fee must be > 0 grains".to_string()));
                                return;
                            }
                            rbf_busy.set(true);
                            rbf_error.set(None);
                            spawn(async move {
                                match scruple::bump_l1_tx_fee(&txid, add_g).await {
                                    Ok(_) => rbf_modal_open.set(false),
                                    Err(e) => rbf_error.set(Some(e)),
                                }
                                rbf_busy.set(false);
                            });
                        },
                        if *rbf_busy.read() { "Signing Bump…" } else { "Bump Fee" }
                    }
                }
            }

            if let Some(ref txid) = clear_pending_txid.read().clone() {
                {
                    let tx_confirm = txid.clone();
                    rsx! {
                        ConfirmModal {
                            title: "Clear Stale Pending Transaction?".to_string(),
                            message: "Only clear a pending transaction if you verified it was evicted from the mempool. Clearing locally unlocks its UTXOs for spending again.".to_string(),
                            confirm_text: Some("Clear Pending".to_string()),
                            cancel_text: Some("Keep".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                let t = tx_confirm.clone();
                                clear_pending_txid.set(None);
                                spawn(async move {
                                    let _ = scruple::clear_stale_l1_pending(&t).await;
                                });
                            },
                            on_cancel: move |_| clear_pending_txid.set(None),
                        }
                    }
                }
            }
        }
    }
}
