//! Send, Receive, and Paper Wallet / CashStamp / External Seed Sweep Tab for `/bchwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::bch_types::{BchDerivationScheme, BchFeeEstimate, BchSweepRemainder};
use nostrblue_protocol::bch_tips::{
    format_bch_number_plain, normalize_cashaddr, parse_cashaddr_mainnet, BCH_DUST_FLOOR_SATS,
};
use nostrblue_protocol::bch_uri::{
    explorer_tx_url, format_bch_payment_uri, parse_bch_input, ParsedBchInput,
};
use nostrblue_ui::{Modal, ModalBody, ModalFooter, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::{
    format_bch_fiat, format_bch_unit, group_cashaddr_4, parse_bch_input_to_sats, truncate_mid,
    BchPrefillAction,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, ArrowUpIcon, ChevronDownIcon, ExternalLinkIcon, KeyIcon, QrCodeIcon,
    RefreshIcon,
};
use crate::components::qr_code::QrCodeSvg;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::bch::{self, BchDisplayUnit, BchWalletStoreStoreExt, BCH_WALLET};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfirmSendSnapshot {
    dest_addr: String,
    send_sats: u64,
    fee_sats: u64,
    input_count: usize,
    est_bytes: usize,
    is_max: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepSourceKind {
    Wif,
    ExternalSeed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SweepSuccessOutcome {
    source: SweepSourceKind,
    txid: String,
    amount_sats: u64,
    remainder: Option<BchSweepRemainder>,
    notice: Option<String>,
}

/// Keep the pasted WIF / seed secret populated in the sweep form whenever any
/// remainder UTXOs (clean batch overflow, CashTokens, immature coinbase, or
/// sub-dust / uneconomical outputs) remain on the source key (`W1-P1-09`).
fn should_preserve_sweep_secret_input(remainder: Option<&BchSweepRemainder>) -> bool {
    remainder.is_some_and(bch::init::has_any_sweep_remainder)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferSubTab {
    Send,
    Receive,
    Sweep,
}

#[component]
pub fn BchTransferTab(
    mut prefill: Signal<Option<BchPrefillAction>>,
    on_open_qr_scanner: EventHandler<()>,
) -> Element {
    let store = BCH_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_bch = unit == BchDisplayUnit::Bch;
    let spendable = *store.spendable_sats().read();
    let current_recv = store.current_receive_address().read().clone();
    let published_addr = store.prefs().read().last_published_address.clone();

    let mut sub_tab = use_signal(|| TransferSubTab::Send);

    // ── Send Form State ──
    let mut recipient_input = use_signal(String::new);
    let mut amount_input = use_signal(String::new);
    let mut send_max_mode = use_signal(|| false);
    let mut local_memo_input = use_signal(String::new);
    let mut fee_estimate = use_signal(|| Option::<BchFeeEstimate>::None);
    let fee_est_guard = use_stale_guard();
    let mut prev_in_bch = use_signal(|| in_bch);
    let mut send_error = use_signal(|| Option::<String>::None);
    let mut send_success = use_signal(|| Option::<(String, u64)>::None);
    let mut confirm_open = use_signal(|| false);
    let mut confirm_snapshot = use_signal(|| Option::<ConfirmSendSnapshot>::None);
    let mut sending = use_signal(|| false);

    // Automatically convert typed amount text when the user toggles BCH <-> sats unit.
    use_effect(use_reactive!(|in_bch| {
        let prev = *prev_in_bch.peek();
        if prev != in_bch {
            prev_in_bch.set(in_bch);
            let cur = amount_input.peek().clone();
            if let Ok(sats) = parse_bch_input_to_sats(&cur, prev) {
                let converted = if in_bch {
                    format_bch_number_plain(sats)
                } else {
                    sats.to_string()
                };
                amount_input.set(converted);
            }
        }
    }));

    // ── Receive Form State ──
    let mut recv_amount_input = use_signal(String::new);
    let mut recv_message_input = use_signal(String::new);
    let mut rotating_addr = use_signal(|| false);

    // ── Sweep Form State (Zeroized on Drop) ──
    let mut wif_input = use_signal(|| Zeroizing::new(String::new()));
    let mut wif_from_stamp = use_signal(|| false);
    let mut sweeping_wif = use_signal(|| false);
    let mut ext_seed_input = use_signal(|| Zeroizing::new(String::new()));
    let mut ext_scheme_legacy = use_signal(|| false);
    let mut sweeping_seed = use_signal(|| false);
    let mut sweep_result = use_signal(|| Option::<Result<SweepSuccessOutcome, String>>::None);

    use_drop(move || {
        if let Ok(mut w) = wif_input.try_write() {
            w.zeroize();
        }
        if let Ok(mut s) = ext_seed_input.try_write() {
            s.zeroize();
        }
    });

    // Consume incoming cross-tab prefill intents from Quick Actions or QR Scanner.
    use_effect(move || {
        let intent = prefill.read().clone();
        if let Some(action) = intent {
            prefill.set(None);
            match action {
                BchPrefillAction::Send {
                    address,
                    amount_sats,
                    memo,
                } => {
                    sub_tab.set(TransferSubTab::Send);
                    send_error.set(None);
                    send_max_mode.set(false);
                    if let Some(a) = address {
                        recipient_input.set(a);
                    }
                    if let Some(sats) = amount_sats {
                        let formatted = if in_bch {
                            format_bch_number_plain(sats)
                        } else {
                            sats.to_string()
                        };
                        amount_input.set(formatted);
                    }
                    if let Some(m) = memo {
                        local_memo_input.set(m);
                    }
                }
                BchPrefillAction::Receive => {
                    sub_tab.set(TransferSubTab::Receive);
                }
                BchPrefillAction::SweepWif { wif, from_stamp_qr } => {
                    sub_tab.set(TransferSubTab::Sweep);
                    wif_input.set(wif);
                    wif_from_stamp.set(from_stamp_qr);
                    sweep_result.set(None);
                }
            }
        }
    });

    // Live recipient CashAddr validation
    let raw_recip = recipient_input.read().trim().to_string();
    let validated_recipient: Option<Result<String, String>> = if raw_recip.is_empty() {
        None
    } else if raw_recip.contains('?') {
        match parse_bch_input(&raw_recip) {
            Ok(ParsedBchInput::PaymentRequest { address, .. }) => Some(Ok(address)),
            Ok(ParsedBchInput::WifPrivateKey { .. }) => {
                Some(Err("That looks like a private key (WIF) — use the Sweep tab instead.".to_string()))
            }
            Err(e) => Some(Err(e)),
        }
    } else {
        Some(normalize_cashaddr(&raw_recip).map_err(|e| e.to_string()))
    };

    let recipient_dust_floor: u64 = validated_recipient
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .and_then(|addr| parse_cashaddr_mainnet(addr).ok())
        .map(|d| d.dust_floor_sats())
        .unwrap_or(BCH_DUST_FLOOR_SATS);

    let parsed_send_sats: Option<u64> = if *send_max_mode.read() {
        fee_estimate.read().as_ref().map(|e| e.sendable_amount_sats)
    } else {
        parse_bch_input_to_sats(&amount_input.read(), in_bch).ok()
    };

    // Recompute byte-accurate multi-input fee estimate whenever recipient/amount/max changes.
    {
        let recip_ok = validated_recipient
            .as_ref()
            .and_then(|r| r.as_ref().ok().cloned());
        let is_max = *send_max_mode.read();
        let raw_amt = amount_input.read().clone();
        use_effect(use_reactive!(|recip_ok, is_max, raw_amt, in_bch| {
            let ver = fee_est_guard.bump();
            let Some(addr) = recip_ok else {
                fee_estimate.set(None);
                return;
            };
            if is_max {
                spawn(async move {
                    let res = bch::estimate_send_max_fee(&addr, None).await;
                    if fee_est_guard.current() != ver {
                        return;
                    }
                    match res {
                        Ok(est) => {
                            fee_estimate.set(Some(est));
                            send_error.set(None);
                        }
                        Err(e) => {
                            fee_estimate.set(None);
                            send_error.set(Some(e));
                        }
                    }
                });
            } else if let Ok(sats) = parse_bch_input_to_sats(&raw_amt, in_bch) {
                spawn(async move {
                    let res = bch::estimate_send_fee(&addr, sats, None, None).await;
                    if fee_est_guard.current() != ver {
                        return;
                    }
                    match res {
                        Ok(est) => {
                            fee_estimate.set(Some(est));
                            send_error.set(None);
                        }
                        Err(e) => {
                            fee_estimate.set(None);
                            send_error.set(Some(e));
                        }
                    }
                });
            } else {
                fee_estimate.set(None);
            }
        }));
    }

    // Receive dynamic BIP-21 URI
    let recv_sats = parse_bch_input_to_sats(&recv_amount_input.read(), in_bch).ok();
    let recv_msg = recv_message_input.read().trim().to_string();
    let recv_uri = current_recv.as_deref().map(|addr| {
        format_bch_payment_uri(
            addr,
            recv_sats,
            (!recv_msg.is_empty()).then_some(recv_msg.as_str()),
        )
        .unwrap_or_else(|_| addr.to_string())
    });

    let active_sub = *sub_tab.read();

    rsx! {
        div { class: "space-y-4",
            // Sub-tab segmented switcher
            div { class: "inline-flex items-center p-1 rounded-xl border border-border bg-card gap-1",
                for (tab, label) in [
                    (TransferSubTab::Send, "Send"),
                    (TransferSubTab::Receive, "Receive"),
                    (TransferSubTab::Sweep, "Sweep WIF / Seed"),
                ] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        class: if active_sub == tab {
                            "px-3.5 py-1.5 rounded-lg bg-emerald-600 text-white text-xs font-semibold transition cursor-pointer"
                        } else {
                            "px-3.5 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| sub_tab.set(tab),
                        "{label}"
                    }
                }
            }

            // ════════════════════════════════════════════════════════════════
            // SEND PANEL
            // ════════════════════════════════════════════════════════════════
            if active_sub == TransferSubTab::Send {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ArrowUpIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "Send Bitcoin Cash"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                            onclick: move |_| on_open_qr_scanner.call(()),
                            QrCodeIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            "Scan QR"
                        }
                    }

                    if let Some((ref txid, amt)) = *send_success.read() {
                        div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3.5 space-y-1.5 text-xs",
                            p { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                "Broadcast {format_bch_unit(amt, unit)}!"
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                span { class: "font-mono text-muted-foreground", "tx: {truncate_mid(txid, 14, 10)}" }
                                a {
                                    href: "{explorer_tx_url(txid)}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-0.5 font-semibold text-emerald-600 dark:text-emerald-400 hover:underline",
                                    "View on Explorer"
                                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }

                    // Recipient CashAddr input
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-foreground block",
                            "Recipient CashAddr or bitcoincash: URI"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                            placeholder: "bitcoincash:q…",
                            value: "{recipient_input.read()}",
                            oninput: move |evt| {
                                let v = evt.value();
                                // Auto-extract BIP-21 parameters on paste
                                if v.contains('?')
                                    && let Ok(ParsedBchInput::PaymentRequest {
                                        address,
                                        amount_sats,
                                        message,
                                        label,
                                    }) = parse_bch_input(&v)
                                {
                                    recipient_input.set(address);
                                    if let Some(s) = amount_sats {
                                        send_max_mode.set(false);
                                        amount_input.set(if in_bch {
                                            format_bch_number_plain(s)
                                        } else {
                                            s.to_string()
                                        });
                                    }
                                    if let Some(m) = message.or(label) {
                                        local_memo_input.set(m);
                                    }
                                    send_error.set(None);
                                    return;
                                }
                                recipient_input.set(v);
                                send_error.set(None);
                            },
                        }
                        if let Some(Err(ref err)) = validated_recipient {
                            p { class: "text-[11px] text-destructive", "{err}" }
                        } else if let Some(Ok(ref canonical)) = validated_recipient {
                            p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                "Valid CashAddr: {canonical}"
                            }
                        }
                    }

                    // Amount input + Max button
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            label { class: "text-xs font-medium text-foreground",
                                if in_bch { "Amount (BCH)" } else { "Amount (sats)" }
                            }
                            div { class: "flex items-center gap-2 text-[11px] text-muted-foreground",
                                span { class: "font-mono tabular-nums",
                                    "Spendable: {format_bch_unit(spendable, unit)}"
                                }
                                button {
                                    r#type: "button",
                                    class: if *send_max_mode.read() {
                                        "px-2 py-0.5 rounded bg-emerald-600 text-white font-semibold cursor-pointer"
                                    } else {
                                        "px-2 py-0.5 rounded border border-emerald-500/40 text-emerald-600 dark:text-emerald-400 hover:bg-emerald-500/10 font-semibold cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let next = !*send_max_mode.peek();
                                        send_max_mode.set(next);
                                        if next {
                                            amount_input.set(String::new());
                                        }
                                        send_error.set(None);
                                    },
                                    "Max"
                                }
                            }
                        }
                        if *send_max_mode.read() {
                            div { class: "px-3 py-2.5 rounded-xl border border-emerald-500/40 bg-emerald-500/8 text-xs font-mono text-emerald-700 dark:text-emerald-300 flex items-center justify-between gap-2",
                                span { "Sending maximum spendable balance (exact multi-input fee deducted)" }
                                if let Some(ref est) = *fee_estimate.read() {
                                    span { class: "font-bold tabular-nums",
                                        "{format_bch_unit(est.sendable_amount_sats, unit)}"
                                    }
                                }
                            }
                        } else {
                            input {
                                r#type: "text",
                                inputmode: "decimal",
                                class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                                placeholder: if in_bch { "0.001" } else { "10000" },
                                value: "{amount_input.read()}",
                                oninput: move |evt| {
                                    send_max_mode.set(false);
                                    amount_input.set(evt.value());
                                    send_error.set(None);
                                },
                            }
                        }
                        if let Some(sats) = parsed_send_sats {
                            div { class: "flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground",
                                if let Some(ref fiat) = format_bch_fiat(sats) {
                                    span { class: "font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                        "≈ {fiat}"
                                    }
                                }
                                if sats < recipient_dust_floor {
                                    span { class: "text-destructive",
                                        "Minimum output is {recipient_dust_floor} sats (BCH dust limit)"
                                    }
                                }
                            }
                        }
                    }

                    // Strictly local encrypted memo
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground block",
                            "Private Local Note (optional)"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                            placeholder: "Encrypted locally in your wallet — never published on Nostr or on-chain",
                            value: "{local_memo_input.read()}",
                            oninput: move |evt| local_memo_input.set(evt.value()),
                        }
                    }

                    // Live Fee Breakdown
                    if let Some(ref est) = *fee_estimate.read() {
                        div { class: "rounded-xl border border-border/80 bg-muted/25 p-3 text-xs space-y-1",
                            div { class: "flex items-center justify-between text-muted-foreground",
                                span { "Network Fee ({est.input_count} input(s) · ~{est.estimated_bytes} B · {est.fee_rate_per_byte} sat/B)" }
                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                    "{est.fee_sats} sats"
                                }
                            }
                            div { class: "flex items-center justify-between text-muted-foreground",
                                span { "Platform Fee" }
                                span { class: "font-semibold text-emerald-600 dark:text-emerald-400", "0%" }
                            }
                        }
                    }

                    if let Some(ref err) = *send_error.read() {
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    }

                    {
                        let review_dest = validated_recipient
                            .as_ref()
                            .and_then(|r| r.as_ref().ok().cloned());
                        let review_est = fee_estimate.read().clone();
                        let can_review = review_dest.is_some()
                            && review_est.is_some()
                            && parsed_send_sats.is_some_and(|s| s >= recipient_dust_floor);
                        rsx! {
                            button {
                                r#type: "button",
                                disabled: !can_review || *sending.read(),
                                class: "w-full py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    if let (Some(dest), Some(est)) = (review_dest.clone(), review_est.clone()) {
                                        confirm_snapshot.set(Some(ConfirmSendSnapshot {
                                            dest_addr: dest,
                                            send_sats: est.sendable_amount_sats,
                                            fee_sats: est.fee_sats,
                                            input_count: est.input_count,
                                            est_bytes: est.estimated_bytes,
                                            is_max: *send_max_mode.peek(),
                                        }));
                                        confirm_open.set(true);
                                    }
                                },
                                "Review & Confirm Send"
                            }
                        }
                    }
                }
            }

            // ════════════════════════════════════════════════════════════════
            // RECEIVE PANEL
            // ════════════════════════════════════════════════════════════════
            if active_sub == TransferSubTab::Receive {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ChevronDownIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "Receive Bitcoin Cash"
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *rotating_addr.read(),
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                rotating_addr.set(true);
                                spawn(async move {
                                    let _ = bch::allocate_receive_address().await;
                                    rotating_addr.set(false);
                                });
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            "Next Fresh Address"
                        }
                    }

                    if let (Some(addr), Some(uri)) = (current_recv.as_ref(), recv_uri.as_ref()) {
                        div { class: "flex flex-col items-center gap-4",
                            div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                QrCodeSvg {
                                    value: uri.clone(),
                                    label: Some(format!("Bitcoin Cash payment QR for {addr}")),
                                    class: Some("w-48 h-48 sm:w-56 sm:h-56".to_string()),
                                }
                            }

                            if published_addr.as_deref() == Some(addr.as_str()) {
                                span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-[11px] font-medium",
                                    "Published on Nostr for Tips"
                                }
                            }

                            div { class: "w-full rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                p { class: "text-xs font-mono text-foreground break-all text-center",
                                    "{uri}"
                                }
                                div { class: "flex flex-wrap items-center justify-center gap-2",
                                    CopyButton {
                                        value: addr.clone(),
                                        label: Some("Copy Address".to_string()),
                                        icon: true,
                                    }
                                    if uri != addr {
                                        CopyButton {
                                            value: uri.clone(),
                                            label: Some("Copy Payment URI".to_string()),
                                            icon: true,
                                        }
                                    }
                                    {
                                        #[cfg(feature = "external_payment_uris")]
                                        {
                                            rsx! {
                                                a {
                                                    href: "{uri}",
                                                    class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                                    "Open Wallet"
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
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

                            // Optional dynamic BIP-21 amount & message fields
                            div { class: "w-full grid grid-cols-1 sm:grid-cols-2 gap-3 pt-2 border-t border-border/70",
                                div { class: "space-y-1",
                                    label { class: "text-[11px] font-medium text-muted-foreground block",
                                        if in_bch { "Request Amount (BCH, optional)" } else { "Request Amount (sats, optional)" }
                                    }
                                    input {
                                        r#type: "text",
                                        inputmode: "decimal",
                                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                        placeholder: if in_bch { "e.g. 0.01" } else { "e.g. 50000" },
                                        value: "{recv_amount_input.read()}",
                                        oninput: move |evt| recv_amount_input.set(evt.value()),
                                    }
                                }
                                div { class: "space-y-1",
                                    label { class: "text-[11px] font-medium text-muted-foreground block",
                                        "Request Memo (optional)"
                                    }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                        placeholder: "Invoice note…",
                                        value: "{recv_message_input.read()}",
                                        oninput: move |evt| recv_message_input.set(evt.value()),
                                    }
                                }
                            }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground py-4 text-center",
                            "Receive address unavailable — sync wallet first."
                        }
                    }
                }
            }

            // ════════════════════════════════════════════════════════════════
            // SWEEP PAPER WALLET / WIF / CASHSTAMP / EXTERNAL SEED PANEL
            // ════════════════════════════════════════════════════════════════
            if active_sub == TransferSubTab::Sweep {
                div { class: "space-y-4",
                    if let Some(ref res) = *sweep_result.read() {
                        match res {
                            Ok(outcome) => {
                                let rem = outcome.remainder.as_ref();
                                let has_unrecovered = rem.is_some_and(BchSweepRemainder::has_unrecovered_funds);
                                let has_any_rem = rem.is_some_and(bch::init::has_any_sweep_remainder);
                                let source_kind = outcome.source;
                                rsx! {
                                    div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3.5 space-y-2.5 text-xs",
                                        div { class: "space-y-1",
                                            p { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                                "Swept {format_bch_unit(outcome.amount_sats, unit)} into your HD wallet!"
                                            }
                                            a {
                                                href: "{explorer_tx_url(&outcome.txid)}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "inline-flex items-center gap-1 font-mono text-emerald-600 dark:text-emerald-400 hover:underline",
                                                "tx: {truncate_mid(&outcome.txid, 14, 10)}"
                                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                            }
                                        }
                                        if has_any_rem {
                                            div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2 text-amber-800 dark:text-amber-200",
                                                div { class: "flex items-start gap-2",
                                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                    div { class: "space-y-1 min-w-0",
                                                        p { class: "font-semibold",
                                                            if has_unrecovered {
                                                                "Remainder Funds Still on Source Key — Do NOT Discard Key Yet"
                                                            } else {
                                                                "Sub-Dust Outputs Left on Source Key"
                                                            }
                                                        }
                                                        if let Some(ref notice) = outcome.notice {
                                                            p { class: "leading-relaxed break-words", "{notice}" }
                                                        }
                                                        if let Some(r) = rem {
                                                            ul { class: "list-disc pl-4 space-y-0.5 text-[11px]",
                                                                if r.remaining_clean_utxos > 0 {
                                                                    li { "{r.remaining_clean_utxos} clean BCH UTXO(s) remaining — click Sweep again to sweep the next batch." }
                                                                }
                                                                if r.skipped_cashtokens_utxos > 0 {
                                                                    li { "{r.skipped_cashtokens_utxos} CashTokens UTXO(s) left untouched on source key to prevent token burn." }
                                                                }
                                                                if r.skipped_immature_coinbase_utxos > 0 {
                                                                    li { "{r.skipped_immature_coinbase_utxos} immature coinbase UTXO(s) awaiting 100 confirmations." }
                                                                }
                                                                if r.skipped_uneconomical_utxos > 0 {
                                                                    li { "{r.skipped_uneconomical_utxos} sub-dust / uneconomical UTXO(s) skipped (fee exceeds value)." }
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-[11px] opacity-90",
                                                            "Your pasted key/phrase was kept in the form below so you can run another sweep pass or verify before clearing."
                                                        }
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-2 pt-1",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg border border-amber-500/45 bg-background/80 hover:bg-amber-500/15 text-[11px] font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            match source_kind {
                                                                SweepSourceKind::Wif => {
                                                                    wif_input.write().zeroize();
                                                                    wif_input.set(Zeroizing::new(String::new()));
                                                                    wif_from_stamp.set(false);
                                                                }
                                                                SweepSourceKind::ExternalSeed => {
                                                                    ext_seed_input.write().zeroize();
                                                                    ext_seed_input.set(Zeroizing::new(String::new()));
                                                                }
                                                            }
                                                        },
                                                        "I Verified Remainder — Clear Key From Form"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Err(err) => rsx! {
                                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive break-words",
                                    "{err}"
                                }
                            },
                        }
                    }

                    // 1. WIF / Paper Wallet / CashStamp QR Sweep
                    section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                KeyIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Sweep Paper Wallet (WIF) or CashStamp QR"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                onclick: move |_| on_open_qr_scanner.call(()),
                                QrCodeIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                "Scan QR"
                            }
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Sweeps all ordinary BCH UTXOs from a mainnet WIF private key (starts with 5, K, or L) or a printed CashStamp QR into a fresh receive address of your wallet. Keys are cleared immediately after broadcast and never persisted. UTXOs containing CashTokens are automatically protected and refused."
                        }
                        if *wif_from_stamp.read() {
                            div { class: "rounded-lg border border-emerald-500/30 bg-emerald-500/8 px-3 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300",
                                "CashStamp private key extracted locally from QR payload — no external URL was contacted."
                            }
                        }
                        input {
                            r#type: "password",
                            autocomplete: "off",
                            class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                            placeholder: "Paste WIF key (5 / K / L…) or CashStamp QR URL…",
                            value: "{wif_input.read().as_str()}",
                            oninput: move |evt| {
                                let v = Zeroizing::new(evt.value());
                                if let Ok(ParsedBchInput::WifPrivateKey { wif, from_stamp_qr, .. }) = parse_bch_input(&v) {
                                    wif_input.set(wif);
                                    wif_from_stamp.set(from_stamp_qr);
                                } else {
                                    wif_input.set(v);
                                    wif_from_stamp.set(false);
                                }
                                sweep_result.set(None);
                            },
                        }
                        button {
                            r#type: "button",
                            disabled: wif_input.read().trim().is_empty() || *sweeping_wif.read(),
                            class: "px-4 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let key = Zeroizing::new(wif_input.peek().trim().to_string());
                                sweeping_wif.set(true);
                                sweep_result.set(None);
                                spawn(async move {
                                    match bch::sweep_wif(&key).await {
                                        Ok(res) => {
                                            let preserve_key = should_preserve_sweep_secret_input(
                                                res.sweep_remainder.as_ref(),
                                            );
                                            let notice = res
                                                .sweep_remainder
                                                .as_ref()
                                                .filter(|r| bch::init::has_any_sweep_remainder(r))
                                                .map(|r| {
                                                    bch::init::format_sweep_remainder_notice(
                                                        "paper wallet WIF",
                                                        r,
                                                    )
                                                });
                                            if !preserve_key {
                                                wif_input.write().zeroize();
                                                wif_input.set(Zeroizing::new(String::new()));
                                                wif_from_stamp.set(false);
                                            }
                                            sweep_result.set(Some(Ok(SweepSuccessOutcome {
                                                source: SweepSourceKind::Wif,
                                                txid: res.txid,
                                                amount_sats: res.amount_sats,
                                                remainder: res.sweep_remainder,
                                                notice,
                                            })));
                                        }
                                        Err(e) => sweep_result.set(Some(Err(e))),
                                    }
                                    drop(key);
                                    sweeping_wif.set(false);
                                });
                            },
                            if *sweeping_wif.read() { "Sweeping WIF…" } else { "Sweep Paper Wallet to My BCH Wallet" }
                        }
                    }

                    // 2. External 12/24-Word BCH Seed Sweep
                    section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Sweep External 12/24-Word BCH Seed"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "One-time sweep of an external BIP-39 Bitcoin Cash recovery phrase into your active nostr.blue wallet without replacing your unified Funding Key."
                        }
                        textarea {
                            class: "w-full min-h-[76px] p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                            placeholder: "Enter 12 or 24 BIP-39 words separated by spaces…",
                            value: "{ext_seed_input.read().as_str()}",
                            oninput: move |evt| {
                                ext_seed_input.set(Zeroizing::new(evt.value()));
                                sweep_result.set(None);
                            },
                        }
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            label { class: "inline-flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                                input {
                                    r#type: "checkbox",
                                    checked: *ext_scheme_legacy.read(),
                                    onchange: move |evt| ext_scheme_legacy.set(evt.checked()),
                                    class: "rounded border-border text-emerald-600 focus:ring-emerald-500",
                                }
                                "Use legacy pre-2018 path (m/44'/0'/0') instead of standard m/44'/145'/0'"
                            }
                            button {
                                r#type: "button",
                                disabled: ext_seed_input.read().trim().is_empty() || *sweeping_seed.read(),
                                class: "px-4 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let words = Zeroizing::new(ext_seed_input.peek().as_str().to_string());
                                    let scheme = if *ext_scheme_legacy.peek() {
                                        BchDerivationScheme::LegacyBtcCoin0
                                    } else {
                                        BchDerivationScheme::StandardBip44Coin145
                                    };
                                    sweeping_seed.set(true);
                                    sweep_result.set(None);
                                    spawn(async move {
                                        match bch::sweep_external_mnemonic(&words, scheme).await {
                                            Ok(res) => {
                                                let preserve_key =
                                                    should_preserve_sweep_secret_input(
                                                        res.sweep_remainder.as_ref(),
                                                    );
                                                let notice = res
                                                    .sweep_remainder
                                                    .as_ref()
                                                    .filter(|r| {
                                                        bch::init::has_any_sweep_remainder(r)
                                                    })
                                                    .map(|r| {
                                                        bch::init::format_sweep_remainder_notice(
                                                            "external BCH seed",
                                                            r,
                                                        )
                                                    });
                                                if !preserve_key {
                                                    ext_seed_input.write().zeroize();
                                                    ext_seed_input
                                                        .set(Zeroizing::new(String::new()));
                                                }
                                                sweep_result.set(Some(Ok(SweepSuccessOutcome {
                                                    source: SweepSourceKind::ExternalSeed,
                                                    txid: res.txid,
                                                    amount_sats: res.amount_sats,
                                                    remainder: res.sweep_remainder,
                                                    notice,
                                                })));
                                            }
                                            Err(e) => sweep_result.set(Some(Err(e))),
                                        }
                                        drop(words);
                                        sweeping_seed.set(false);
                                    });
                                },
                                if *sweeping_seed.read() { "Scanning & Sweeping…" } else { "Scan & Sweep Seed" }
                            }
                        }
                    }
                }
            }

            // ── Confirm Send Modal (frozen snapshot + 4-char grouped CashAddr review) ──
            if let Some(snap) = confirm_snapshot.read().clone() {
                {
                    let dest_addr = snap.dest_addr;
                    let send_sats = snap.send_sats;
                    let fee_sats = snap.fee_sats;
                    let input_count = snap.input_count;
                    let est_bytes = snap.est_bytes;
                    let is_max = snap.is_max;
                    let fiat = format_bch_fiat(send_sats);
                    let grouped = group_cashaddr_4(&dest_addr);
                    rsx! {
                        Modal {
                            open: confirm_open,
                            title: Some("Confirm Bitcoin Cash Send".to_string()),
                            size: ModalSize::Md,
                            on_close: move |_| {
                                if !*sending.peek() {
                                    confirm_open.set(false);
                                    confirm_snapshot.set(None);
                                }
                            },
                            ModalBody {
                                div { class: "space-y-3 text-xs",
                                    div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-800 dark:text-amber-300",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        p { "Bitcoin Cash on-chain transactions are irreversible. Double-check the CashAddr below before signing." }
                                    }
                                    div { class: "rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                        div { class: "space-y-0.5",
                                            span { class: "text-[11px] text-muted-foreground", "Recipient CashAddr" }
                                            p { class: "font-mono text-xs text-foreground break-all font-semibold",
                                                "{grouped}"
                                            }
                                        }
                                        div { class: "flex items-center justify-between pt-2 border-t border-border/60",
                                            span { class: "text-muted-foreground", "Amount" }
                                            div { class: "text-right",
                                                p { class: "font-mono font-bold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                                    "{format_bch_unit(send_sats, unit)}"
                                                }
                                                if let Some(ref f) = fiat {
                                                    p { class: "text-[11px] text-muted-foreground", "≈ {f}" }
                                                }
                                            }
                                        }
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-muted-foreground", "Miner Fee ({input_count} inputs · ~{est_bytes} B)" }
                                            span { class: "font-mono font-semibold text-foreground tabular-nums", "{fee_sats} sats" }
                                        }
                                    }
                                }
                            }
                            ModalFooter {
                                div { class: "flex items-center justify-end gap-2 w-full",
                                    button {
                                        r#type: "button",
                                        disabled: *sending.read(),
                                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            confirm_open.set(false);
                                            confirm_snapshot.set(None);
                                        },
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *sending.read(),
                                        class: "px-4 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let dest_now = dest_addr.clone();
                                            let memo_raw = local_memo_input.peek().trim().to_string();
                                            let memo_opt = (!memo_raw.is_empty()).then_some(memo_raw);
                                            sending.set(true);
                                            send_error.set(None);
                                            spawn(async move {
                                                let result = if is_max {
                                                    bch::send_bch_max(&dest_now, memo_opt, None)
                                                        .await
                                                        .map_err(|e| e.to_string())
                                                } else {
                                                    bch::send_bch(&dest_now, send_sats, None, memo_opt, None)
                                                        .await
                                                        .map_err(|e| e.to_string())
                                                };
                                                match result {
                                                    Ok(res) => {
                                                        send_success.set(Some((res.txid, res.amount_sats)));
                                                        recipient_input.set(String::new());
                                                        amount_input.set(String::new());
                                                        local_memo_input.set(String::new());
                                                        send_max_mode.set(false);
                                                        fee_estimate.set(None);
                                                        confirm_open.set(false);
                                                        confirm_snapshot.set(None);
                                                    }
                                                    Err(e) => {
                                                        send_error.set(Some(e));
                                                        confirm_open.set(false);
                                                        confirm_snapshot.set(None);
                                                    }
                                                }
                                                sending.set(false);
                                            });
                                        },
                                        if *sending.read() { "Signing & Broadcasting…" } else { "Sign & Broadcast" }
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

#[cfg(test)]
mod sweep_remainder_ui_tests {
    use super::*;

    #[test]
    fn sweep_secret_input_preserved_whenever_any_remainder_exists() {
        assert!(!should_preserve_sweep_secret_input(None));
        assert!(!should_preserve_sweep_secret_input(Some(
            &BchSweepRemainder::default()
        )));

        assert!(should_preserve_sweep_secret_input(Some(
            &BchSweepRemainder {
                remaining_clean_utxos: 1,
                ..Default::default()
            }
        )));
        assert!(should_preserve_sweep_secret_input(Some(
            &BchSweepRemainder {
                skipped_cashtokens_utxos: 1,
                ..Default::default()
            }
        )));
        assert!(should_preserve_sweep_secret_input(Some(
            &BchSweepRemainder {
                skipped_immature_coinbase_utxos: 1,
                ..Default::default()
            }
        )));
        assert!(should_preserve_sweep_secret_input(Some(
            &BchSweepRemainder {
                skipped_uneconomical_utxos: 2,
                ..Default::default()
            }
        )));
    }
}
