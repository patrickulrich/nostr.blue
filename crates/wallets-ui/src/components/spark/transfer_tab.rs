//! Send & Receive Tab for `/sparkwallet`.
//!
//! - **Send**: Unified BOLT11, Lightning Address, LNURL-pay/withdraw, Spark Address/Invoice,
//!   and Bitcoin On-Chain L1 (including quote-locked full-drain cooperative exit with
//!   explicit re-confirmation on fee/leaf-optimization changes).
//! - **Receive**: BOLT11 Lightning Invoice (with 15s fallback receive polling while visible),
//!   Hosted Lightning Address QR, Zero-Fee Spark Address / Invoice, and Bitcoin On-Chain L1 Deposit.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::btc_explorer_tx_url;
#[cfg(feature = "external_payment_uris")]
use nostrblue_protocol::spark_uri::format_spark_uri;
use nostrblue_spark::{
    SparkError, SparkOnchainSpeed, SparkParsedInput, SparkPaymentStatus, SparkSendPreview,
    SparkWithdrawOutcome, SparkWithdrawQuote,
};

use super::{format_btc_fiat, truncate_mid, SparkPrefillAction};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    ArrowUpIcon, BoltIcon, ChevronDownIcon, ExternalLinkIcon, QrCodeIcon, RefreshIcon,
};
use crate::components::qr_code::QrCodeSvg;
use crate::hooks::use_stale_guard;
use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferSubTab {
    Send,
    Receive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiveMethodTab {
    LightningInvoice,
    LightningAddress,
    Spark,
    BitcoinOnchain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SendFeedback {
    Completed {
        message: String,
        txid: Option<String>,
    },
    Pending {
        message: String,
        txid: Option<String>,
    },
    Error(String),
}

#[component]
pub fn SparkTransferTab(
    mut prefill: Signal<Option<SparkPrefillAction>>,
    on_open_qr_scanner: EventHandler<()>,
) -> Element {
    let store = SPARK_WALLET.resolve();
    let balance_sats = *store.balance_sats().read();
    let ln_addr = store.lightning_address().read().clone();
    let spark_addr = store.spark_address().read().clone();

    let mut sub_tab = use_signal(|| TransferSubTab::Send);
    let mut recv_method = use_signal(|| ReceiveMethodTab::LightningInvoice);

    // Send state
    let mut dest_input = use_signal(String::new);
    let mut amount_input = use_signal(String::new);
    let mut comment_input = use_signal(String::new);
    let mut onchain_speed = use_signal(|| SparkOnchainSpeed::Medium);
    let mut full_drain_mode = use_signal(|| false);
    let mut parsed_dest = use_signal(|| Option::<SparkParsedInput>::None);
    let mut parse_err = use_signal(|| Option::<String>::None);
    let mut send_preview = use_signal(|| Option::<SparkSendPreview>::None);
    let mut send_idempotency_key = use_signal(|| Option::<String>::None);
    let mut withdraw_quote = use_signal(|| Option::<SparkWithdrawQuote>::None);
    let mut reconfirm_notice = use_signal(|| Option::<String>::None);
    let mut previewing = use_signal(|| false);
    let mut sending = use_signal(|| false);
    let mut send_feedback = use_signal(|| Option::<SendFeedback>::None);

    // Receive state
    let mut recv_amount = use_signal(String::new);
    let mut recv_memo = use_signal(String::new);
    let mut generated_bolt11 = use_signal(|| Option::<String>::None);
    let mut generated_spark_inv = use_signal(|| Option::<String>::None);
    let mut btc_deposit_addr = use_signal(|| Option::<String>::None);
    let mut recv_busy = use_signal(|| false);
    let mut recv_err = use_signal(|| Option::<String>::None);

    let parse_guard = use_stale_guard();

    // Consume prefill actions from BalanceHero or QR scanner.
    use_effect(move || {
        let next = prefill.read().clone();
        if let Some(action) = next {
            prefill.set(None);
            match action {
                SparkPrefillAction::SendTo(maybe_dest) => {
                    sub_tab.set(TransferSubTab::Send);
                    if let Some(d) = maybe_dest {
                        dest_input.set(d);
                        send_preview.set(None);
                        send_idempotency_key.set(None);
                        withdraw_quote.set(None);
                        reconfirm_notice.set(None);
                        send_feedback.set(None);
                    }
                }
                SparkPrefillAction::Receive => {
                    sub_tab.set(TransferSubTab::Receive);
                }
            }
        }
    });

    // 15s fallback receive polling while the Receive panel is visible (instant push events handle normal settlement); stopped immediately when leaving.
    use_effect(move || {
        if *sub_tab.read() == TransferSubTab::Receive {
            spark::start_receive_poll();
        } else {
            spark::stop_receive_poll();
        }
    });
    use_drop(move || {
        spark::stop_receive_poll();
    });

    // Debounced destination classification via `use_stale_guard()`.
    use_effect(move || {
        let raw = dest_input.read().trim().to_string();
        let stamp = parse_guard.bump();
        if raw.is_empty() {
            parsed_dest.set(None);
            parse_err.set(None);
            send_preview.set(None);
            send_idempotency_key.set(None);
            withdraw_quote.set(None);
            return;
        }
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if parse_guard.is_stale(stamp) {
                return;
            }
            match spark::parse_input(&raw).await {
                Ok(parsed) => {
                    if parse_guard.is_stale(stamp) {
                        return;
                    }
                    // Auto-fill embedded amount if user hasn't typed one.
                    if amount_input.peek().trim().is_empty() {
                        match &parsed {
                            SparkParsedInput::Bolt11 {
                                amount_sats: Some(s),
                                ..
                            }
                            | SparkParsedInput::SparkInvoice {
                                amount_sats: Some(s),
                                ..
                            }
                            | SparkParsedInput::BitcoinAddress {
                                amount_sats: Some(s),
                                ..
                            } => {
                                amount_input.set(s.to_string());
                            }
                            SparkParsedInput::LnurlWithdraw { max_sats, .. } if *max_sats > 0 => {
                                amount_input.set(max_sats.to_string());
                            }
                            _ => {}
                        }
                    }
                    if !matches!(parsed, SparkParsedInput::BitcoinAddress { .. }) {
                        full_drain_mode.set(false);
                        withdraw_quote.set(None);
                    }
                    parse_err.set(None);
                    parsed_dest.set(Some(parsed));
                }
                Err(e) => {
                    if !parse_guard.is_stale(stamp) {
                        parsed_dest.set(None);
                        parse_err.set(Some(e));
                    }
                }
            }
        });
    });

    // Auto-load Bitcoin deposit address when user selects the Bitcoin On-Chain receive tab.
    use_effect(move || {
        let on_btc = *sub_tab.read() == TransferSubTab::Receive
            && *recv_method.read() == ReceiveMethodTab::BitcoinOnchain;
        if on_btc && btc_deposit_addr.peek().is_none() && !*recv_busy.peek() {
            recv_busy.set(true);
            recv_err.set(None);
            spawn(async move {
                match spark::get_bitcoin_deposit_address(false).await {
                    Ok(addr) => btc_deposit_addr.set(Some(addr)),
                    Err(e) => recv_err.set(Some(e)),
                }
                recv_busy.set(false);
            });
        }
    });

    let active_sub = *sub_tab.read();
    let active_recv = *recv_method.read();
    let current_parsed = parsed_dest.read().clone();
    let parsed_amount_sats = amount_input
        .read()
        .trim()
        .replace(',', "")
        .parse::<u64>()
        .ok()
        .filter(|&s| s > 0);
    let is_bitcoin_dest = matches!(current_parsed, Some(SparkParsedInput::BitcoinAddress { .. }));
    let is_lnurl_withdraw = matches!(current_parsed, Some(SparkParsedInput::LnurlWithdraw { .. }));
    let allows_comment = matches!(
        current_parsed,
        Some(SparkParsedInput::LightningAddress { comment_allowed, .. })
            | Some(SparkParsedInput::LnurlPay { comment_allowed, .. })
            if comment_allowed > 0
    );

    rsx! {
        div { class: "space-y-4",
            // Sub-tab switcher
            div { class: "inline-flex items-center p-1 rounded-xl border border-border bg-card gap-1",
                button {
                    r#type: "button",
                    class: if active_sub == TransferSubTab::Send {
                        "px-4 py-1.5 rounded-lg bg-orange-600 text-white text-xs font-semibold cursor-pointer"
                    } else {
                        "px-4 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                    },
                    onclick: move |_| sub_tab.set(TransferSubTab::Send),
                    "Send"
                }
                button {
                    r#type: "button",
                    class: if active_sub == TransferSubTab::Receive {
                        "px-4 py-1.5 rounded-lg bg-orange-600 text-white text-xs font-semibold cursor-pointer"
                    } else {
                        "px-4 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                    },
                    onclick: move |_| sub_tab.set(TransferSubTab::Receive),
                    "Receive"
                }
            }

            // ════════════════════════════════════════════════════════════════
            // SEND PANEL
            // ════════════════════════════════════════════════════════════════
            if active_sub == TransferSubTab::Send {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ArrowUpIcon { class: "w-4 h-4 text-orange-500".to_string() }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "Send Bitcoin & Lightning"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-orange-600 dark:text-orange-400 transition cursor-pointer",
                            onclick: move |_| on_open_qr_scanner.call(()),
                            QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                            "Scan QR"
                        }
                    }

                    if let Some(ref fb) = *send_feedback.read() {
                        match fb {
                            SendFeedback::Completed { message, txid } => rsx! {
                                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 space-y-1.5",
                                    p { "{message}" }
                                    if let Some(txid) = txid {
                                        a {
                                            href: "{btc_explorer_tx_url(txid)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-1 font-mono underline",
                                            "View on mempool.space ({truncate_mid(txid, 10, 8)})"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            },
                            SendFeedback::Pending { message, txid } => rsx! {
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-300 space-y-1.5",
                                    p { class: "font-medium", "{message}" }
                                    if let Some(txid) = txid {
                                        a {
                                            href: "{btc_explorer_tx_url(txid)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-1 font-mono underline",
                                            "View on mempool.space ({truncate_mid(txid, 10, 8)})"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            },
                            SendFeedback::Error(err) => rsx! {
                                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive break-words",
                                    "{err}"
                                }
                            },
                        }
                    }

                    // Destination input
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-foreground block",
                            "Recipient (BOLT11, Lightning Address, LNURL, Spark, or Bitcoin L1)"
                        }
                        textarea {
                            class: "w-full min-h-[72px] p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                            placeholder: "lnbc…, alice@breez.tips, lnurl1…, spark1…, or bc1…",
                            value: "{dest_input.read()}",
                            oninput: move |evt| {
                                dest_input.set(evt.value());
                                send_preview.set(None);
                                send_idempotency_key.set(None);
                                withdraw_quote.set(None);
                                reconfirm_notice.set(None);
                                send_feedback.set(None);
                            },
                        }

                        if let Some(ref err) = *parse_err.read() {
                            p { class: "text-[11px] text-destructive break-words", "{err}" }
                        } else if let Some(ref parsed) = current_parsed {
                            match parsed {
                                SparkParsedInput::Bolt11 { amount_sats, description, .. } => rsx! {
                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                        "BOLT11 Lightning Invoice"
                                        if let Some(s) = amount_sats {
                                            " · {format_sats_exact(*s)}"
                                        }
                                        if let Some(d) = description.as_deref().filter(|s| !s.is_empty()) {
                                            " · {d}"
                                        }
                                    }
                                },
                                SparkParsedInput::LightningAddress { address, min_sats, max_sats, .. } => rsx! {
                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                        "Lightning Address: {address} ({format_sats_exact(*min_sats)} – {format_sats_exact(*max_sats)})"
                                    }
                                },
                                SparkParsedInput::LnurlPay { domain, min_sats, max_sats, .. } => rsx! {
                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                        "LNURL-Pay ({domain}) · {format_sats_exact(*min_sats)} – {format_sats_exact(*max_sats)}"
                                    }
                                },
                                SparkParsedInput::LnurlWithdraw { default_description, min_sats, max_sats } => rsx! {
                                    p { class: "text-[11px] text-orange-600 dark:text-orange-400 font-medium",
                                        "LNURL-Withdraw ({format_sats_exact(*min_sats)} – {format_sats_exact(*max_sats)})"
                                        if !default_description.is_empty() {
                                            " · {default_description}"
                                        }
                                    }
                                },
                                SparkParsedInput::SparkAddress { .. } => rsx! {
                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                        "Zero-fee Spark Address transfer"
                                    }
                                },
                                SparkParsedInput::SparkInvoice { amount_sats, description, .. } => rsx! {
                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                        "Zero-fee Spark Invoice"
                                        if let Some(s) = amount_sats {
                                            " · {format_sats_exact(*s)}"
                                        }
                                        if let Some(d) = description.as_deref().filter(|s| !s.is_empty()) {
                                            " · {d}"
                                        }
                                    }
                                },
                                SparkParsedInput::BitcoinAddress { address, .. } => rsx! {
                                    p { class: "text-[11px] text-orange-600 dark:text-orange-400 font-mono truncate",
                                        "Bitcoin On-Chain (L1): {address}"
                                    }
                                },
                                SparkParsedInput::Unsupported(kind) => rsx! {
                                    p { class: "text-[11px] text-destructive",
                                        "Unsupported input type: {kind}"
                                    }
                                },
                            }
                        }
                    }

                    // On-chain Bitcoin speed + full-drain cooperative exit option
                    if is_bitcoin_dest {
                        div { class: "rounded-xl border border-border/80 bg-muted/20 p-3 space-y-3",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                span { class: "text-xs font-medium text-foreground",
                                    "On-Chain Confirmation Speed"
                                }
                                div { class: "inline-flex items-center gap-1",
                                    for (sp, lbl) in [
                                        (SparkOnchainSpeed::Slow, "Slow"),
                                        (SparkOnchainSpeed::Medium, "Medium"),
                                        (SparkOnchainSpeed::Fast, "Fast"),
                                    ] {
                                        button {
                                            key: "{lbl}",
                                            r#type: "button",
                                            class: if *onchain_speed.read() == sp {
                                                "px-2.5 py-1 rounded-lg bg-orange-600 text-white text-[11px] font-semibold cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-lg border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                onchain_speed.set(sp);
                                                withdraw_quote.set(None);
                                                send_preview.set(None);
                                                send_idempotency_key.set(None);
                                            },
                                            "{lbl}"
                                        }
                                    }
                                }
                            }
                            label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    class: "mt-0.5 rounded border-border",
                                    checked: *full_drain_mode.read(),
                                    onchange: move |evt| {
                                        full_drain_mode.set(evt.checked());
                                        withdraw_quote.set(None);
                                        reconfirm_notice.set(None);
                                        send_preview.set(None);
                                        send_idempotency_key.set(None);
                                    },
                                }
                                span {
                                    "Full-Drain Cooperative Exit (withdraw entire spendable balance with fees included & locked quote)"
                                }
                            }
                        }
                    }

                    // Amount input (hidden when full-drain exit is active)
                    if !*full_drain_mode.read() {
                        div { class: "space-y-1.5",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "text-xs font-medium text-foreground",
                                    if is_lnurl_withdraw { "Withdraw Amount (sats)" } else { "Amount (sats)" }
                                }
                                span { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                    "Balance: {format_sats_exact(balance_sats)}"
                                }
                            }
                            input {
                                r#type: "number",
                                min: "1",
                                class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                                placeholder: "Enter sats (optional if fixed in invoice)",
                                value: "{amount_input.read()}",
                                oninput: move |evt| {
                                    amount_input.set(evt.value());
                                    send_preview.set(None);
                                    send_idempotency_key.set(None);
                                },
                            }
                            if let Some(sats) = parsed_amount_sats
                                && let Some(ref fiat) = format_btc_fiat(sats)
                            {
                                p { class: "text-[11px] font-semibold text-orange-600 dark:text-orange-400 tabular-nums",
                                    "≈ {fiat}"
                                }
                            }
                        }
                    }

                    // Optional comment for LNURL-pay / Lightning Address
                    if allows_comment {
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-foreground block",
                                "Comment (optional)"
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                placeholder: "Optional note for recipient…",
                                value: "{comment_input.read()}",
                                oninput: move |evt| {
                                    comment_input.set(evt.value());
                                    send_preview.set(None);
                                    send_idempotency_key.set(None);
                                },
                            }
                        }
                    }

                    // Branch A: LNURL-Withdraw Claim
                    if is_lnurl_withdraw {
                        button {
                            r#type: "button",
                            disabled: *sending.read() || parsed_amount_sats.is_none(),
                            class: "w-full py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let Some(sats) = parsed_amount_sats else {
                                    return;
                                };
                                let raw = dest_input.peek().clone();
                                sending.set(true);
                                send_feedback.set(None);
                                spawn(async move {
                                    match spark::claim_lnurl_withdraw(&raw, sats).await {
                                        Ok(Some(row)) => match row.status {
                                            SparkPaymentStatus::Completed => {
                                                dest_input.set(String::new());
                                                amount_input.set(String::new());
                                                send_feedback.set(Some(SendFeedback::Completed {
                                                    message: format!(
                                                        "Claimed {} via LNURL-withdraw!",
                                                        format_sats_exact(sats)
                                                    ),
                                                    txid: row.txid,
                                                }));
                                            }
                                            SparkPaymentStatus::Pending => {
                                                dest_input.set(String::new());
                                                amount_input.set(String::new());
                                                send_feedback.set(Some(SendFeedback::Pending {
                                                    message: format!(
                                                        "LNURL-withdraw of {} submitted and pending settlement. Check Activity before retrying.",
                                                        format_sats_exact(sats)
                                                    ),
                                                    txid: row.txid,
                                                }));
                                            }
                                            SparkPaymentStatus::Failed => {
                                                send_feedback.set(Some(SendFeedback::Error(format!(
                                                    "LNURL-withdraw failed (id: {}).",
                                                    row.id
                                                ))));
                                            }
                                        },
                                        Ok(None) => {
                                            dest_input.set(String::new());
                                            amount_input.set(String::new());
                                            send_feedback.set(Some(SendFeedback::Pending {
                                                message: format!(
                                                    "LNURL-withdraw request for {} submitted — crediting shortly.",
                                                    format_sats_exact(sats)
                                                ),
                                                txid: None,
                                            }));
                                        }
                                        Err(e) => send_feedback.set(Some(SendFeedback::Error(e))),
                                    }
                                    sending.set(false);
                                });
                            },
                            if *sending.read() { "Claiming…" } else { "Claim LNURL-Withdraw" }
                        }
                    } else if is_bitcoin_dest && *full_drain_mode.read() {
                        // Branch B: Quote-Locked Full-Drain Cooperative Exit
                        if let Some(ref notice) = *reconfirm_notice.read() {
                            div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-300",
                                "{notice}"
                            }
                        }

                        if let Some(ref q) = *withdraw_quote.read() {
                            div { class: "rounded-xl border border-orange-500/35 bg-orange-500/8 p-3.5 text-xs space-y-1.5",
                                div { class: "flex items-center justify-between text-muted-foreground",
                                    span { "Gross Spark Balance" }
                                    span { class: "font-mono font-semibold text-foreground tabular-nums",
                                        "{format_sats_exact(q.gross_sats)}"
                                    }
                                }
                                div { class: "flex items-center justify-between text-muted-foreground",
                                    span { "Cooperative Exit Fee" }
                                    span { class: "font-mono text-foreground tabular-nums",
                                        "-{format_sats_exact(q.fee_sats)}"
                                    }
                                }
                                div { class: "flex items-center justify-between border-t border-border/70 pt-1.5 font-semibold text-foreground",
                                    span { "Net Received On-Chain" }
                                    span { class: "font-mono text-orange-600 dark:text-orange-400 tabular-nums",
                                        "{format_sats_exact(q.net_sats)}"
                                    }
                                }
                            }
                            {
                                let quote_to_exec = q.clone();
                                rsx! {
                                    div { class: "flex gap-2",
                                        button {
                                            r#type: "button",
                                            disabled: *sending.read(),
                                            class: "flex-1 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let confirmed = quote_to_exec.clone();
                                                sending.set(true);
                                                send_feedback.set(None);
                                                reconfirm_notice.set(None);
                                                spawn(async move {
                                                    match spark::execute_quoted_withdraw(&confirmed).await {
                                                        Ok(SparkWithdrawOutcome::Completed(row)) => match row.status {
                                                            SparkPaymentStatus::Completed => {
                                                                withdraw_quote.set(None);
                                                                dest_input.set(String::new());
                                                                full_drain_mode.set(false);
                                                                send_feedback.set(Some(SendFeedback::Completed {
                                                                    message: format!(
                                                                        "Full-drain Bitcoin L1 withdrawal completed ({} net).",
                                                                        format_sats_exact(confirmed.net_sats)
                                                                    ),
                                                                    txid: row.txid,
                                                                }));
                                                            }
                                                            SparkPaymentStatus::Pending => {
                                                                withdraw_quote.set(None);
                                                                dest_input.set(String::new());
                                                                full_drain_mode.set(false);
                                                                send_feedback.set(Some(SendFeedback::Pending {
                                                                    message: format!(
                                                                        "Full-drain Bitcoin L1 withdrawal submitted ({} net · Pending). Do not retry until reconciled in Activity.",
                                                                        format_sats_exact(confirmed.net_sats)
                                                                    ),
                                                                    txid: row.txid,
                                                                }));
                                                            }
                                                            SparkPaymentStatus::Failed => {
                                                                withdraw_quote.set(None);
                                                                send_feedback.set(Some(SendFeedback::Error(format!(
                                                                    "Full-drain Bitcoin L1 withdrawal failed (id: {}).",
                                                                    row.id
                                                                ))));
                                                            }
                                                        },
                                                        Ok(SparkWithdrawOutcome::ReconfirmRequired {
                                                            updated_quote,
                                                            reason,
                                                        }) => {
                                                            withdraw_quote.set(Some(updated_quote));
                                                            reconfirm_notice.set(Some(reason));
                                                        }
                                                        Err(e) => send_feedback.set(Some(SendFeedback::Error(e))),
                                                    }
                                                    sending.set(false);
                                                });
                                            },
                                            if *sending.read() { "Broadcasting…" } else { "Confirm & Broadcast Full-Drain Exit" }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *sending.read(),
                                            class: "px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                withdraw_quote.set(None);
                                                reconfirm_notice.set(None);
                                            },
                                            "Cancel"
                                        }
                                    }
                                }
                            }
                        } else {
                            button {
                                r#type: "button",
                                disabled: *previewing.read() || balance_sats == 0,
                                class: "w-full py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let dest = match parsed_dest.peek().clone() {
                                        Some(SparkParsedInput::BitcoinAddress { address, .. }) => address,
                                        _ => dest_input.peek().trim().to_string(),
                                    };
                                    let sp = *onchain_speed.peek();
                                    previewing.set(true);
                                    send_feedback.set(None);
                                    reconfirm_notice.set(None);
                                    spawn(async move {
                                        match spark::quote_full_drain_withdraw(&dest, sp).await {
                                            Ok(q) => withdraw_quote.set(Some(q)),
                                            Err(e) => send_feedback.set(Some(SendFeedback::Error(e))),
                                        }
                                        previewing.set(false);
                                    });
                                },
                                if *previewing.read() { "Calculating Exit Quote…" } else { "Get Locked Full-Drain Quote" }
                            }
                        }
                    } else {
                        // Branch C: Standard Send Preview & Execution (quote-locked + idempotent)
                        if let Some(ref pv) = *send_preview.read() {
                            {
                                let displayed_fee = if pv.is_onchain {
                                    match *onchain_speed.read() {
                                        SparkOnchainSpeed::Slow => pv.fee_slow_sats.unwrap_or(pv.fee_sats),
                                        SparkOnchainSpeed::Medium => pv.fee_medium_sats.unwrap_or(pv.fee_sats),
                                        SparkOnchainSpeed::Fast => pv.fee_fast_sats.unwrap_or(pv.fee_sats),
                                    }
                                } else {
                                    pv.fee_sats
                                };
                                rsx! {
                                    div { class: "rounded-xl border border-border/80 bg-muted/25 p-3.5 text-xs space-y-1.5",
                                        div { class: "flex items-center justify-between text-muted-foreground",
                                            span { "Method" }
                                            span { class: "font-semibold text-foreground", "{pv.kind_label}" }
                                        }
                                        div { class: "flex items-center justify-between text-muted-foreground",
                                            span { "Amount" }
                                            span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                "{format_sats_exact(pv.amount_sats)}"
                                            }
                                        }
                                        div { class: "flex items-center justify-between text-muted-foreground",
                                            span { "Quoted Fee" }
                                            if pv.is_spark_zero_fee {
                                                span { class: "font-semibold text-emerald-600 dark:text-emerald-400",
                                                    "0 sats (Spark)"
                                                }
                                            } else {
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{format_sats_exact(displayed_fee)}"
                                                }
                                            }
                                        }
                                        if pv.is_onchain {
                                            div { class: "flex flex-wrap items-center justify-between gap-2 pt-1 text-[11px] text-muted-foreground border-t border-border/60",
                                                if let Some(s) = pv.fee_slow_sats {
                                                    span { "Slow: {s} sats" }
                                                }
                                                if let Some(m) = pv.fee_medium_sats {
                                                    span { "Medium: {m} sats" }
                                                }
                                                if let Some(f) = pv.fee_fast_sats {
                                                    span { "Fast: {f} sats" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "flex flex-wrap gap-2",
                            button {
                                r#type: "button",
                                disabled: *previewing.read() || *sending.read() || dest_input.read().trim().is_empty(),
                                class: "px-4 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let raw = dest_input.peek().clone();
                                    let amt = parsed_amount_sats;
                                    let cmt = {
                                        let s = comment_input.peek().trim().to_string();
                                        (!s.is_empty()).then_some(s)
                                    };
                                    previewing.set(true);
                                    send_feedback.set(None);
                                    spawn(async move {
                                        match spark::preview_send(&raw, amt, cmt, false).await {
                                            Ok(pv) => {
                                                send_preview.set(Some(pv));
                                                send_idempotency_key
                                                    .set(Some(uuid::Uuid::new_v4().to_string()));
                                            }
                                            Err(e) => {
                                                send_preview.set(None);
                                                send_idempotency_key.set(None);
                                                send_feedback.set(Some(SendFeedback::Error(e)));
                                            }
                                        }
                                        previewing.set(false);
                                    });
                                },
                                if *previewing.read() { "Estimating…" } else { "Preview Fee" }
                            }
                            button {
                                r#type: "button",
                                disabled: *sending.read() || send_preview.read().is_none(),
                                class: "flex-1 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let raw = dest_input.peek().clone();
                                    let amt = parsed_amount_sats;
                                    let cmt = {
                                        let s = comment_input.peek().trim().to_string();
                                        (!s.is_empty()).then_some(s)
                                    };
                                    let sp = *onchain_speed.peek();
                                    let quote_id = send_preview
                                        .peek()
                                        .as_ref()
                                        .and_then(|pv| pv.quote_id.clone());
                                    let existing_idem = send_idempotency_key.peek().clone();
                                    let idem_key = match existing_idem {
                                        Some(existing) => existing,
                                        None => {
                                            let fresh = uuid::Uuid::new_v4().to_string();
                                            send_idempotency_key.set(Some(fresh.clone()));
                                            fresh
                                        }
                                    };
                                    sending.set(true);
                                    send_feedback.set(None);
                                    spawn(async move {
                                        match spark::execute_send(
                                            &raw,
                                            amt,
                                            cmt,
                                            sp,
                                            false,
                                            quote_id,
                                            Some(idem_key),
                                        )
                                        .await
                                        {
                                            Ok(row) => {
                                                let paid_sats = row.amount_sats.unwrap_or(0);
                                                match row.status {
                                                    SparkPaymentStatus::Completed => {
                                                        dest_input.set(String::new());
                                                        amount_input.set(String::new());
                                                        comment_input.set(String::new());
                                                        send_preview.set(None);
                                                        send_idempotency_key.set(None);
                                                        send_feedback.set(Some(
                                                            SendFeedback::Completed {
                                                                message: format!(
                                                                    "Sent {} (fee {} sats · Completed)",
                                                                    format_sats_exact(paid_sats),
                                                                    row.fees_sats
                                                                ),
                                                                txid: row.txid,
                                                            },
                                                        ));
                                                    }
                                                    SparkPaymentStatus::Pending => {
                                                        dest_input.set(String::new());
                                                        amount_input.set(String::new());
                                                        comment_input.set(String::new());
                                                        send_preview.set(None);
                                                        send_idempotency_key.set(None);
                                                        send_feedback.set(Some(
                                                            SendFeedback::Pending {
                                                                message: format!(
                                                                    "Payment of {} submitted and in flight (fee {} sats · Pending). Do not retry until it settles or fails in Activity.",
                                                                    format_sats_exact(paid_sats),
                                                                    row.fees_sats
                                                                ),
                                                                txid: row.txid,
                                                            },
                                                        ));
                                                    }
                                                    SparkPaymentStatus::Failed => {
                                                        send_preview.set(None);
                                                        send_idempotency_key.set(None);
                                                        send_feedback.set(Some(
                                                            SendFeedback::Error(format!(
                                                                "Payment failed and funds were returned (id: {}). Preview fees again if you want to retry.",
                                                                row.id
                                                            )),
                                                        ));
                                                    }
                                                }
                                            }
                                            Err(err) => {
                                                if matches!(err, SparkError::QuoteExpired(_)) {
                                                    send_preview.set(None);
                                                    send_idempotency_key.set(None);
                                                    send_feedback.set(Some(SendFeedback::Error(
                                                        err.to_string(),
                                                    )));
                                                } else if err.is_definite_pre_send() {
                                                    send_feedback.set(Some(SendFeedback::Error(
                                                        err.to_string(),
                                                    )));
                                                } else {
                                                    send_feedback.set(Some(SendFeedback::Error(
                                                        format!(
                                                            "{err} — Check Activity before retrying. Retrying this preview reuses the same idempotency key."
                                                        ),
                                                    )));
                                                }
                                            }
                                        }
                                        sending.set(false);
                                    });
                                },
                                if *sending.read() { "Sending…" } else { "Confirm & Send" }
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
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ChevronDownIcon { class: "w-4 h-4 text-orange-500".to_string() }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "Receive Bitcoin & Lightning"
                            }
                        }
                        span { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-medium",
                            "Live deposit monitor active"
                        }
                    }

                    // 4 Receive method pills
                    div { class: "flex flex-wrap gap-1.5",
                        for (m, label) in [
                            (ReceiveMethodTab::LightningInvoice, "Lightning Invoice"),
                            (ReceiveMethodTab::LightningAddress, "Lightning Address"),
                            (ReceiveMethodTab::Spark, "Spark (0 Fee)"),
                            (ReceiveMethodTab::BitcoinOnchain, "Bitcoin L1"),
                        ] {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if active_recv == m {
                                    "px-3 py-1.5 rounded-lg bg-orange-600 text-white text-xs font-semibold cursor-pointer"
                                } else {
                                    "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| {
                                    recv_method.set(m);
                                    recv_err.set(None);
                                },
                                "{label}"
                            }
                        }
                    }

                    if let Some(ref err) = *recv_err.read() {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive break-words",
                            "{err}"
                        }
                    }

                    match active_recv {
                        ReceiveMethodTab::LightningInvoice => rsx! {
                            div { class: "space-y-4",
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-medium text-foreground block",
                                            "Amount (sats, optional)"
                                        }
                                        input {
                                            r#type: "number",
                                            min: "1",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground",
                                            placeholder: "e.g. 21000",
                                            value: "{recv_amount.read()}",
                                            oninput: move |evt| recv_amount.set(evt.value()),
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-medium text-foreground block",
                                            "Memo (optional)"
                                        }
                                        input {
                                            r#type: "text",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            placeholder: "Invoice description…",
                                            value: "{recv_memo.read()}",
                                            oninput: move |evt| recv_memo.set(evt.value()),
                                        }
                                    }
                                }

                                button {
                                    r#type: "button",
                                    disabled: *recv_busy.read(),
                                    class: "w-full inline-flex items-center justify-center gap-1.5 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let amt = recv_amount.peek().trim().replace(',', "").parse::<u64>().ok().filter(|&s| s > 0);
                                        let memo = {
                                            let s = recv_memo.peek().trim().to_string();
                                            (!s.is_empty()).then_some(s)
                                        };
                                        recv_busy.set(true);
                                        recv_err.set(None);
                                        spawn(async move {
                                            match spark::create_bolt11_invoice(amt, memo, Some(3600)).await {
                                                Ok(inv) => generated_bolt11.set(Some(inv)),
                                                Err(e) => recv_err.set(Some(e)),
                                            }
                                            recv_busy.set(false);
                                        });
                                    },
                                    BoltIcon { class: "w-3.5 h-3.5".to_string() }
                                    if *recv_busy.read() { "Generating Invoice…" } else { "Generate BOLT11 Invoice" }
                                }

                                if let Some(ref inv) = *generated_bolt11.read() {
                                    div { class: "flex flex-col items-center gap-3 pt-2",
                                        div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                            QrCodeSvg {
                                                value: inv.clone(),
                                                label: Some("BOLT11 Lightning invoice QR".to_string()),
                                                class: Some("w-48 h-48 sm:w-56 sm:h-56".to_string()),
                                            }
                                        }
                                        div { class: "w-full rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                            p { class: "text-[11px] font-mono text-foreground break-all text-center",
                                                "{inv}"
                                            }
                                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                                CopyButton {
                                                    value: inv.clone(),
                                                    label: Some("Copy Invoice".to_string()),
                                                    icon: true,
                                                }
                                                {
                                                    #[cfg(feature = "external_payment_uris")]
                                                    {
                                                        let ln_href = format!("lightning:{inv}");
                                                        rsx! {
                                                            a {
                                                                href: "{ln_href}",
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
                                    }
                                }
                            }
                        },
                        ReceiveMethodTab::LightningAddress => rsx! {
                            if let Some(ref addr) = ln_addr {
                                div { class: "flex flex-col items-center gap-3 py-2",
                                    div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                        QrCodeSvg {
                                            value: addr.lightning_address.clone(),
                                            label: Some(format!("Lightning Address QR for {}", addr.lightning_address)),
                                            class: Some("w-48 h-48".to_string()),
                                        }
                                    }
                                    p { class: "text-sm font-mono font-semibold text-foreground",
                                        "{addr.lightning_address}"
                                    }
                                    CopyButton {
                                        value: addr.lightning_address.clone(),
                                        label: Some("Copy Lightning Address".to_string()),
                                        icon: true,
                                    }
                                }
                            } else {
                                p { class: "text-xs text-muted-foreground py-6 text-center",
                                    "No Lightning Address claimed yet. Claim your free hosted Lightning Address on the Home tab."
                                }
                            }
                        },
                        ReceiveMethodTab::Spark => rsx! {
                            div { class: "space-y-4",
                                if let Some(ref addr) = spark_addr {
                                    div { class: "flex flex-col items-center gap-3",
                                        div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                            QrCodeSvg {
                                                value: generated_spark_inv.read().clone().unwrap_or_else(|| addr.clone()),
                                                label: Some("Spark zero-fee receive QR".to_string()),
                                                class: Some("w-48 h-48".to_string()),
                                            }
                                        }
                                        {
                                            let active_str = generated_spark_inv
                                                .read()
                                                .clone()
                                                .unwrap_or_else(|| addr.clone());
                                            rsx! {
                                                div { class: "w-full rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                                    p { class: "text-[11px] font-mono text-foreground break-all text-center",
                                                        "{active_str}"
                                                    }
                                                    div { class: "flex flex-wrap items-center justify-center gap-2",
                                                        CopyButton {
                                                            value: active_str.clone(),
                                                            label: Some("Copy".to_string()),
                                                            icon: true,
                                                        }
                                                        {
                                                            #[cfg(feature = "external_payment_uris")]
                                                            {
                                                                if let Ok(uri) = format_spark_uri(&active_str) {
                                                                    rsx! {
                                                                        a {
                                                                            href: "{uri}",
                                                                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                                                            "Open Spark App"
                                                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                                                        }
                                                                    }
                                                                } else {
                                                                    rsx! {}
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
                                }

                                // Optional amount-locked Spark Invoice generator
                                div { class: "pt-3 border-t border-border/70 space-y-2.5",
                                    p { class: "text-xs font-medium text-foreground",
                                        "Optional: Create Amount-Locked Spark Invoice (0 Fee)"
                                    }
                                    div { class: "flex flex-wrap gap-2",
                                        input {
                                            r#type: "number",
                                            min: "1",
                                            class: "w-36 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                            placeholder: "Amount (sats)",
                                            value: "{recv_amount.read()}",
                                            oninput: move |evt| recv_amount.set(evt.value()),
                                        }
                                        input {
                                            r#type: "text",
                                            class: "flex-1 min-w-[140px] px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            placeholder: "Memo (optional)",
                                            value: "{recv_memo.read()}",
                                            oninput: move |evt| recv_memo.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *recv_busy.read(),
                                            class: "px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let amt = recv_amount.peek().trim().replace(',', "").parse::<u64>().ok().filter(|&s| s > 0);
                                                let memo = {
                                                    let s = recv_memo.peek().trim().to_string();
                                                    (!s.is_empty()).then_some(s)
                                                };
                                                recv_busy.set(true);
                                                recv_err.set(None);
                                                spawn(async move {
                                                    match spark::create_spark_invoice(amt, memo, None).await {
                                                        Ok(inv) => generated_spark_inv.set(Some(inv)),
                                                        Err(e) => recv_err.set(Some(e)),
                                                    }
                                                    recv_busy.set(false);
                                                });
                                            },
                                            if *recv_busy.read() { "Creating…" } else { "Create Spark Invoice" }
                                        }
                                    }
                                }
                            }
                        },
                        ReceiveMethodTab::BitcoinOnchain => rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Send Bitcoin on-chain (L1) to fund your Spark wallet. Confirmed deposits appear above for automatic or manual claim."
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *recv_busy.read(),
                                        class: "shrink-0 inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            recv_busy.set(true);
                                            recv_err.set(None);
                                            spawn(async move {
                                                match spark::get_bitcoin_deposit_address(true).await {
                                                    Ok(addr) => btc_deposit_addr.set(Some(addr)),
                                                    Err(e) => recv_err.set(Some(e)),
                                                }
                                                recv_busy.set(false);
                                            });
                                        },
                                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Rotate"
                                    }
                                }

                                if let Some(ref addr) = *btc_deposit_addr.read() {
                                    div { class: "flex flex-col items-center gap-3",
                                        div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                            QrCodeSvg {
                                                value: format!("bitcoin:{addr}"),
                                                label: Some(format!("Bitcoin L1 deposit QR for {addr}")),
                                                class: Some("w-48 h-48".to_string()),
                                            }
                                        }
                                        div { class: "w-full rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                            p { class: "text-xs font-mono text-foreground break-all text-center",
                                                "{addr}"
                                            }
                                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                                CopyButton {
                                                    value: addr.clone(),
                                                    label: Some("Copy BTC Address".to_string()),
                                                    icon: true,
                                                }
                                                {
                                                    #[cfg(feature = "external_payment_uris")]
                                                    {
                                                        let btc_href = format!("bitcoin:{addr}");
                                                        rsx! {
                                                            a {
                                                                href: "{btc_href}",
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                                                "Open BTC Wallet"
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
                                    }
                                } else {
                                    p { class: "text-xs text-muted-foreground py-6 text-center",
                                        "Loading Bitcoin L1 deposit address…"
                                    }
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}
