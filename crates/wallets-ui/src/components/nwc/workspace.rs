//! First-class embeddable Nostr Wallet Connect (`NIP-47`) workspace for `/wallet`.
//!
//! Supports connect/disconnect, live balance and alias hero (with privacy masking),
//! Send (BOLT11, pre-send review, and `Ambiguous` retry lock), Receive (`make_invoice`,
//! QR code, and passive `lookup_invoice` settlement poll via `use_stale_guard`), Activity
//! (`list_transactions` with `All`, `Zaps`, and `Payments` filters plus `TxReceiptSheet`),
//! and Settings.

use dioxus::prelude::*;
use nostr::nips::nip47::{
    LookupInvoiceRequest, LookupInvoiceResponse, PayInvoiceRequest, TransactionState,
    TransactionType,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_ui::use_stale_guard;
use zeroize::Zeroize;

use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, CheckCircleIcon, DownloadIcon, LinkIcon, RefreshIcon, SendIcon,
    TrashIcon,
};
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, format_relative_timestamp, is_balance_hidden,
    is_lnurl_or_lightning_address, resolve_lnurl_or_lud16_invoice, truncate_middle, AmountAsset,
    PreSendReviewDetails, PreSendReviewModal, TxReceiptDetails, TxReceiptSheet, WalletAmountInput,
};
use crate::components::{ConfirmModal, CopyButton, QrCodeSvg};
use crate::stores::nwc_store::{
    self, ConnectionStatus, NwcPayOutcome, NWC_BALANCE, NWC_CONNECTION_GEN, NWC_INFO, NWC_STATUS,
};
use crate::stores::ui::i18n::tr;
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};

#[derive(Clone, Debug, PartialEq, Eq)]
enum NwcPayTarget {
    /// Fixed-amount BOLT11 invoice (`invoice`, `sats`).
    FixedBolt11 { invoice: String, sats: u64 },
    /// Amountless BOLT11 invoice paired with an explicit user-entered satoshi amount.
    AmountlessBolt11 { invoice: String, sats: u64 },
    /// Lightning Address (`user@domain`) or Bech32 LNURL (`lnurl1…`) requiring LNURL-pay resolution.
    LnurlOrAddress { target: String, sats: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingNwcPay {
    invoice: String,
    /// Present only for amountless BOLT11 invoices (passed via NIP-47 `PayInvoiceRequest.amount`).
    amount_msats_override: Option<u64>,
    sats: u64,
}

fn input_requires_explicit_amount(raw: &str) -> bool {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw).trim();
    if cleaned.is_empty() {
        return false;
    }
    if is_lnurl_or_lightning_address(cleaned) {
        return true;
    }
    validate_invoice(cleaned, InvoiceExpectation::default())
        .ok()
        .is_some_and(|parsed| parsed.amount_milli_satoshis().is_none())
}

fn validate_manual_bolt11_with_amount(
    raw: &str,
    explicit_sats: Option<u64>,
) -> Result<NwcPayTarget, String> {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw)
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return Err("Enter a BOLT11 invoice, Lightning Address, or LNURL.".to_string());
    }
    if is_lnurl_or_lightning_address(&cleaned) {
        let Some(sats) = explicit_sats.filter(|&s| s > 0) else {
            return Err(
                "Enter a positive satoshi amount to pay this Lightning Address or LNURL."
                    .to_string(),
            );
        };
        if sats.checked_mul(1000).is_none() {
            return Err("Amount is too large.".to_string());
        }
        return Ok(NwcPayTarget::LnurlOrAddress {
            target: cleaned,
            sats,
        });
    }
    let parsed = validate_invoice(&cleaned, InvoiceExpectation::default())?;
    if let Some(msats) = parsed.amount_milli_satoshis() {
        if msats == 0 || !msats.is_multiple_of(1000) {
            return Err(
                "Invoice must specify a positive whole-satoshi amount (0-msat and sub-satoshi invoices are not supported here)."
                    .to_string(),
            );
        }
        return Ok(NwcPayTarget::FixedBolt11 {
            invoice: cleaned,
            sats: msats / 1000,
        });
    }
    let Some(sats) = explicit_sats.filter(|&s| s > 0) else {
        return Err(
            "Amountless invoices require entering an explicit positive satoshi amount for safety."
                .to_string(),
        );
    };
    if sats.checked_mul(1000).is_none() {
        return Err("Amount is too large.".to_string());
    }
    Ok(NwcPayTarget::AmountlessBolt11 {
        invoice: cleaned,
        sats,
    })
}

#[cfg(test)]
fn validate_manual_bolt11_invoice(raw: &str) -> Result<(String, u64), String> {
    match validate_manual_bolt11_with_amount(raw, None)? {
        NwcPayTarget::FixedBolt11 { invoice, sats } => Ok((invoice, sats)),
        _ => Err("Amountless invoices require entering an explicit positive satoshi amount for safety.".to_string()),
    }
}

async fn pay_nwc_amountless_invoice_verified(
    invoice: String,
    amount_msats: u64,
) -> NwcPayOutcome {
    let Some(client) = nwc_store::NWC_CLIENT.peek().clone() else {
        return NwcPayOutcome::Failed("NWC not connected".to_string());
    };
    let decoded_payment_hash = invoice
        .trim()
        .parse::<lightning_invoice::Bolt11Invoice>()
        .ok()
        .map(|inv| inv.payment_hash().to_string());
    let request = PayInvoiceRequest {
        id: None,
        invoice: invoice.clone(),
        amount: Some(amount_msats),
    };
    match client.pay_invoice(request).await {
        Ok(response) => {
            let _ = nwc_store::refresh_balance().await;
            let preimage = (!response.preimage.trim().is_empty()).then_some(response.preimage);
            NwcPayOutcome::Paid {
                preimage,
                fees_paid: response.fees_paid,
            }
        }
        Err(err) => {
            let err_msg = err.to_string();
            log::warn!(
                "NWC amountless pay_invoice returned error: {err_msg}; reconciling via lookup_invoice"
            );
            let lookup_res = client
                .lookup_invoice(LookupInvoiceRequest {
                    invoice: Some(invoice),
                    payment_hash: decoded_payment_hash,
                })
                .timeout(std::time::Duration::from_secs(10))
                .await;
            match lookup_res {
                Ok(tx) => {
                    let settled = matches!(
                        tx.state,
                        Some(TransactionState::Settled | TransactionState::Accepted)
                    ) || tx.settled_at.is_some_and(|t| t.as_secs() > 0)
                        || tx.preimage.as_deref().is_some_and(|p| !p.trim().is_empty());
                    if settled {
                        let _ = nwc_store::refresh_balance().await;
                        NwcPayOutcome::Paid {
                            preimage: tx.preimage.filter(|p| !p.trim().is_empty()),
                            fees_paid: Some(tx.fees_paid),
                        }
                    } else if matches!(
                        tx.state,
                        Some(TransactionState::Failed | TransactionState::Expired)
                    ) {
                        NwcPayOutcome::Failed(err_msg)
                    } else {
                        NwcPayOutcome::Ambiguous(format!(
                            "NWC payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                        ))
                    }
                }
                Err(lookup_err) => {
                    let lookup_msg = lookup_err.to_string().to_ascii_lowercase();
                    if lookup_msg.contains("not_found") || lookup_msg.contains("not found") {
                        NwcPayOutcome::Failed(err_msg)
                    } else {
                        NwcPayOutcome::Ambiguous(format!(
                            "NWC payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                        ))
                    }
                }
            }
        }
    }
}

/// Cross-hub prefill intent routed into [`NwcWalletWorkspace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NwcPrefillAction {
    PayInvoice(String),
    Receive,
}

/// Active tab inside [`NwcWalletWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NwcWalletTab {
    #[default]
    Home,
    Transfer,
    Activity,
    Settings,
}

impl NwcWalletTab {
    pub fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("transfer") | Some("send") | Some("receive") => Self::Transfer,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Transfer => Some("transfer".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Transfer => "Send & Receive",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Home => tr("nav.home"),
            Self::Transfer => format!("{} & {}", tr("wallets.send"), tr("wallets.receive")),
            Self::Activity => tr("wallets.activity"),
            Self::Settings => tr("nav.settings"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NwcActivityFilter {
    All,
    Zaps,
    Payments,
}

fn is_zap_tx(tx: &LookupInvoiceResponse) -> bool {
    tx.description
        .as_deref()
        .is_some_and(|d| d.to_ascii_lowercase().contains("zap"))
        || tx.metadata.as_ref().is_some_and(|m| m.get("nostr").is_some())
}

#[component]
pub fn NwcWalletWorkspace(
    #[props(default)]
    initial_tab: Option<String>,
    #[props(default)]
    external_prefill: Option<Signal<Option<NwcPrefillAction>>>,
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let mut active_tab = use_signal(|| NwcWalletTab::from_param(initial_tab.as_deref()));
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != initial_tab {
        last_tab_param.set(initial_tab.clone());
        active_tab.set(NwcWalletTab::from_param(initial_tab.as_deref()));
    }

    // Connection form state
    let mut uri_input = use_signal(String::new);
    let mut remember_wallet = use_signal(|| true);
    let mut connect_error = use_signal(|| Option::<String>::None);
    let mut refreshing = use_signal(|| false);
    let mut confirm_disconnect = use_signal(|| false);

    // Send state
    let mut transfer_mode_receive = use_signal(|| false);
    let mut invoice_input = use_signal(String::new);
    let mut send_amount_sats = use_signal(|| Option::<u64>::None);
    let mut resolving_lnurl = use_signal(|| false);
    let lnurl_resolve_guard = use_stale_guard();
    let mut send_error = use_signal(|| Option::<String>::None);
    let mut send_success = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);
    let mut review_open = use_signal(|| false);
    let mut review_details = use_signal(|| Option::<PreSendReviewDetails>::None);
    let mut pending_pay_invoice = use_signal(|| Option::<PendingNwcPay>::None);
    let mut sending = use_signal(|| false);

    // Receive state
    let receive_amount_sats = use_signal(|| Option::<u64>::None);
    let mut receive_memo = use_signal(String::new);
    let mut creating_invoice = use_signal(|| false);
    let mut generated_invoice = use_signal(|| Option::<(String, Option<String>)>::None); // (bolt11, payment_hash)
    let mut receive_settled = use_signal(|| false);
    let mut receive_error = use_signal(|| Option::<String>::None);
    let receive_poll_guard = use_stale_guard();

    // Activity state
    let mut transactions = use_signal(Vec::<LookupInvoiceResponse>::new);
    let mut loading_txs = use_signal(|| false);
    let mut txs_error = use_signal(|| Option::<String>::None);
    let mut tx_filter = use_signal(|| NwcActivityFilter::All);
    let mut receipt_open = use_signal(|| false);
    let mut active_receipt = use_signal(|| Option::<TxReceiptDetails>::None);
    let tx_fetch_guard = use_stale_guard();

    // Zeroize any pasted NWC secret URI when unmounting.
    use_drop(move || {
        if let Ok(mut u) = uri_input.try_write() {
            u.zeroize();
        }
    });

    // Clear wallet-scoped receive QR, active settlement polls, cached history,
    // and send/ambiguous locks whenever NWC disconnects or switches wallets.
    let mut last_conn_state =
        use_signal(|| (nwc_store::NWC_CLIENT.peek().is_some(), *NWC_CONNECTION_GEN.peek()));
    use_effect(move || {
        let connected = nwc_store::is_connected();
        let conn_gen = *NWC_CONNECTION_GEN.read();
        let current = (connected, conn_gen);
        if *last_conn_state.peek() == current {
            return;
        }
        last_conn_state.set(current);
        receive_poll_guard.bump();
        tx_fetch_guard.bump();
        lnurl_resolve_guard.bump();
        resolving_lnurl.set(false);
        send_amount_sats.set(None);
        generated_invoice.set(None);
        receive_settled.set(false);
        receive_error.set(None);
        creating_invoice.set(false);
        transactions.set(Vec::new());
        txs_error.set(None);
        loading_txs.set(false);
        pending_pay_invoice.set(None);
        review_open.set(false);
        review_details.set(None);
        ambiguous_warning.set(None);
        send_error.set(None);
        send_success.set(None);
        receipt_open.set(false);
        active_receipt.set(None);
    });

    // Route incoming prefill actions from `/wallet` Universal QR.
    use_effect(move || {
        let Some(mut ext) = external_prefill else {
            return;
        };
        if ext.read().is_none() {
            return;
        }
        if let Some(action) = ext.take() {
            match action {
                NwcPrefillAction::PayInvoice(inv) => {
                    invoice_input.set(inv);
                    transfer_mode_receive.set(false);
                    active_tab.set(NwcWalletTab::Transfer);
                }
                NwcPrefillAction::Receive => {
                    transfer_mode_receive.set(true);
                    active_tab.set(NwcWalletTab::Transfer);
                }
            }
        }
    });

    let status = NWC_STATUS.read().clone();
    let is_connected = nwc_store::is_connected();
    let balance_sats = (*NWC_BALANCE.read()).map(|msats| msats / 1000);
    let nwc_info = NWC_INFO.read().clone();
    let hide_balances = is_balance_hidden();
    let current_tab = *active_tab.read();

    // Auto-load NWC transactions whenever connected and viewing Home or Activity.
    use_effect(move || {
        let connected = nwc_store::is_connected();
        let tab = *active_tab.read();
        if !connected || !matches!(tab, NwcWalletTab::Home | NwcWalletTab::Activity) {
            return;
        }
        let stamp = tx_fetch_guard.bump();
        loading_txs.set(true);
        txs_error.set(None);
        spawn(async move {
            match nwc_store::list_transactions(30, 0, false).await {
                Ok(list) => {
                    if !tx_fetch_guard.is_stale(stamp) {
                        transactions.set(list);
                    }
                }
                Err(e) => {
                    if !tx_fetch_guard.is_stale(stamp) {
                        txs_error.set(Some(e));
                    }
                }
            }
            if !tx_fetch_guard.is_stale(stamp) {
                loading_txs.set(false);
            }
        });
    });

    let mut switch_tab = move |next: NwcWalletTab| {
        active_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    };

    let alias_label = nwc_info
        .as_ref()
        .and_then(|i| i.alias.clone())
        .unwrap_or_else(|| "NWC Lightning Wallet".to_string());

    let filtered_txs: Vec<LookupInvoiceResponse> = transactions
        .read()
        .iter()
        .filter(|tx| match *tx_filter.read() {
            NwcActivityFilter::All => true,
            NwcActivityFilter::Zaps => is_zap_tx(tx),
            NwcActivityFilter::Payments => !is_zap_tx(tx),
        })
        .cloned()
        .collect();

    rsx! {
        div { class: "space-y-5",
            if !is_connected {
                // ── Connect NWC Card ──
                section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-4 shadow-xs",
                    div { class: "flex items-start gap-3",
                        div { class: "w-10 h-10 rounded-full bg-purple-500/12 text-purple-600 dark:text-purple-400 flex items-center justify-center shrink-0",
                            LinkIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "space-y-1",
                            h3 { class: "text-base font-bold text-foreground", "Connect Nostr Wallet Connect (NIP-47)" }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Connect Alby Hub, Coinos, or any NIP-47 compatible Lightning wallet to send, receive, zap, and view activity directly inside /wallet."
                            }
                        }
                    }

                    div { class: "space-y-2",
                        label { class: "text-xs font-medium text-muted-foreground",
                            "NWC Connection URI"
                        }
                        div { class: "flex gap-2",
                            input {
                                r#type: "password",
                                aria_label: "NWC connection URI",
                                placeholder: "nostr+walletconnect://…",
                                value: "{uri_input}",
                                class: "flex-1 rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                                oninput: move |evt| uri_input.set(evt.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    spawn(async move {
                                        if let Ok(text) = crate::platform::clipboard::read_text_from_clipboard().await {
                                            uri_input.set(text.trim().to_string());
                                        }
                                    });
                                },
                                "Paste"
                            }
                        }
                    }

                    label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                        input {
                            r#type: "checkbox",
                            checked: *remember_wallet.read(),
                            onchange: move |evt| remember_wallet.set(evt.checked()),
                        }
                        "Store connection securely on this device"
                    }

                    if let Some(ref err) = *connect_error.read() {
                        div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                            "{err}"
                        }
                    } else if let ConnectionStatus::Error(ref err) = status {
                        div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                            "{err}"
                        }
                    }

                    button {
                        r#type: "button",
                        disabled: matches!(status, ConnectionStatus::Connecting) || uri_input.read().trim().is_empty(),
                        class: "w-full sm:w-auto px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let uri = uri_input.peek().trim().to_string();
                            let remember = *remember_wallet.peek();
                            connect_error.set(None);
                            spawn(async move {
                                match nwc_store::connect_nwc(&uri, remember).await {
                                    Ok(()) => {
                                        uri_input.write().zeroize();
                                    }
                                    Err(e) => {
                                        connect_error.set(Some(e));
                                    }
                                }
                            });
                        },
                        if matches!(status, ConnectionStatus::Connecting) {
                            "Connecting…"
                        } else {
                            "Connect NWC Wallet"
                        }
                    }
                }
            } else {
                // ── Connected NWC Hero ──
                section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5 shadow-xs",
                    div { class: "flex flex-wrap items-start justify-between gap-3",
                        div { class: "space-y-1 min-w-0",
                            div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground",
                                span { class: "w-2 h-2 rounded-full bg-emerald-500" }
                                span { "{alias_label}" }
                                if let Some(ref net) = nwc_info.as_ref().and_then(|i| i.network.clone()) {
                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-[10px] font-mono", "{net}" }
                                }
                            }
                            div { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground font-mono tabular-nums break-all",
                                if hide_balances {
                                    "••••"
                                } else if let Some(sats) = balance_sats {
                                    "{format_sats_exact(sats)}"
                                } else {
                                    "Balance unavailable"
                                }
                            }
                            if !hide_balances
                                && let Some(sats) = balance_sats
                                && let Some(fiat) = format_btc_fiat_reactive(sats)
                            {
                                div { class: "text-xs font-semibold text-purple-600 dark:text-purple-400 tabular-nums",
                                    "≈ {fiat}"
                                }
                            }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Refresh NWC balance",
                            disabled: *refreshing.read(),
                            class: "p-2 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                refreshing.set(true);
                                spawn(async move {
                                    let _ = nwc_store::refresh_balance().await;
                                    refreshing.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *refreshing.read() {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                    }

                    div { class: "grid grid-cols-2 gap-2",
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                transfer_mode_receive.set(false);
                                switch_tab(NwcWalletTab::Transfer);
                            },
                            SendIcon { class: "w-3.5 h-3.5".to_string() }
                            {tr("wallets.send")}
                        }
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                transfer_mode_receive.set(true);
                                switch_tab(NwcWalletTab::Transfer);
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            {tr("wallets.receive")}
                        }
                    }
                }

                // 4-tab bar
                nav {
                    class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                    role: "tablist",
                    for t in [
                        NwcWalletTab::Home,
                        NwcWalletTab::Transfer,
                        NwcWalletTab::Activity,
                        NwcWalletTab::Settings,
                    ] {
                        {
                            let selected = current_tab == t;
                            rsx! {
                                button {
                                    key: "{t.label()}",
                                    r#type: "button",
                                    role: "tab",
                                    "aria-selected": selected,
                                    class: if selected {
                                        "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-purple-500 -mb-px transition whitespace-nowrap cursor-pointer"
                                    } else {
                                        "px-4 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent -mb-px transition whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| switch_tab(t),
                                    {t.display_label()}
                                }
                            }
                        }
                    }
                }

                match current_tab {
                    NwcWalletTab::Home => rsx! {
                        div { class: "space-y-4",
                            if let Some(ref info) = nwc_info
                                && !info.methods.is_empty()
                            {
                                div { class: "rounded-2xl border border-border bg-card p-4 space-y-2",
                                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Supported NIP-47 Methods"
                                    }
                                    div { class: "flex flex-wrap gap-1.5",
                                        for m in info.methods.iter() {
                                            span {
                                                key: "{m}",
                                                class: "px-2 py-0.5 rounded-md bg-muted text-[11px] font-mono text-muted-foreground",
                                                "{m}"
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                                div { class: "flex items-center justify-between",
                                    h4 { class: "text-sm font-semibold text-foreground", {tr("wallets.activity")} }
                                    button {
                                        r#type: "button",
                                        class: "text-xs text-primary hover:underline cursor-pointer",
                                        onclick: move |_| switch_tab(NwcWalletTab::Activity),
                                        "View all"
                                    }
                                }
                                if *loading_txs.read() {
                                    p { class: "text-xs text-muted-foreground", {tr("common.loading")} }
                                } else if filtered_txs.is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No recent NWC transactions." }
                                } else {
                                    div { class: "divide-y divide-border/60",
                                        for tx in filtered_txs.iter().take(5).cloned() {
                                            {
                                                let is_in = matches!(tx.transaction_type, Some(TransactionType::Incoming));
                                                let sign = if is_in { "+" } else { "-" };
                                                let sats = tx.amount / 1000;
                                                let ts = tx.settled_at.unwrap_or(tx.created_at).as_secs();
                                                let title = tx.description.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
                                                    if is_in { "Received Lightning".to_string() } else { "Sent Lightning".to_string() }
                                                });
                                                let tx_for_click = tx.clone();
                                                let alias_for_click = alias_label.clone();
                                                rsx! {
                                                    button {
                                                        key: "{tx.payment_hash}-{ts}",
                                                        r#type: "button",
                                                        class: "w-full py-2.5 flex items-center justify-between gap-3 text-start hover:bg-accent/40 rounded-lg px-2 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let t = tx_for_click.clone();
                                                            let incoming = matches!(t.transaction_type, Some(TransactionType::Incoming));
                                                            let amount_sats = t.amount / 1000;
                                                            let fee_sats = t.fees_paid / 1000;
                                                            let payee_pk = crate::stores::clink_store::lookup_clink_offer_payee(&t.payment_hash)
                                                                .map(|r| r.recipient_pubkey);
                                                            active_receipt.set(Some(TxReceiptDetails {
                                                                id: t.payment_hash.clone(),
                                                                direction_label: if incoming { "Incoming".to_string() } else { "Outgoing".to_string() },
                                                                status_label: match t.state {
                                                                    Some(TransactionState::Pending) => "Pending".to_string(),
                                                                    Some(TransactionState::Failed) => "Failed".to_string(),
                                                                    Some(TransactionState::Expired) => "Expired".to_string(),
                                                                    _ => "Settled".to_string(),
                                                                },
                                                                is_incoming: incoming,
                                                                asset_badge: "BTC".to_string(),
                                                                rail_label: "NWC (NIP-47)".to_string(),
                                                                amount_display: format!("{}{}", if incoming { "+" } else { "-" }, format_sats_exact(amount_sats)),
                                                                fiat_display: format_btc_fiat_reactive(amount_sats),
                                                                fee_display: (fee_sats > 0).then(|| format_sats_exact(fee_sats)),
                                                                timestamp: t.settled_at.unwrap_or(t.created_at).as_secs(),
                                                                memo: t.description.clone(),
                                                                counterparty_pubkey: payee_pk,
                                                                note_event_id: None,
                                                                preimage: t.preimage.clone(),
                                                                txid: Some(t.payment_hash.clone()),
                                                                mint_or_server: Some(alias_for_click.clone()),
                                                                explorer_url: None,
                                                            }));
                                                            receipt_open.set(true);
                                                        },
                                                        div { class: "min-w-0",
                                                            div { class: "text-sm font-medium text-foreground truncate", "{title}" }
                                                            div { class: "text-xs text-muted-foreground", "{format_relative_timestamp(ts)}" }
                                                        }
                                                        div {
                                                            class: if is_in {
                                                                "font-mono text-sm font-semibold tabular-nums text-emerald-600 dark:text-emerald-400 shrink-0"
                                                            } else {
                                                                "font-mono text-sm font-semibold tabular-nums text-foreground shrink-0"
                                                            },
                                                            if hide_balances {
                                                                "••••"
                                                            } else {
                                                                "{sign}{format_sats_exact(sats)}"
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
                    NwcWalletTab::Transfer => rsx! {
                        div { class: "space-y-4",
                            // Toggle Send vs Receive
                            div { class: "inline-flex rounded-xl border border-border bg-muted/40 p-1",
                                button {
                                    r#type: "button",
                                    class: if !*transfer_mode_receive.read() {
                                        "px-4 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                                    } else {
                                        "px-4 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                    },
                                    onclick: move |_| transfer_mode_receive.set(false),
                                    {format!("{} (BOLT11)", tr("wallets.send"))}
                                }
                                button {
                                    r#type: "button",
                                    class: if *transfer_mode_receive.read() {
                                        "px-4 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                                    } else {
                                        "px-4 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                    },
                                    onclick: move |_| transfer_mode_receive.set(true),
                                    {format!("{} (Invoice)", tr("wallets.receive"))}
                                }
                            }

                            if !*transfer_mode_receive.read() {
                                // ── NWC Send Form ──
                                div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                    div { class: "space-y-1.5",
                                        label { class: "text-xs font-medium text-muted-foreground",
                                            "BOLT11 Invoice, Lightning Address, or LNURL"
                                        }
                                        textarea {
                                            rows: "3",
                                            aria_label: "BOLT11 invoice, Lightning Address, or LNURL",
                                            placeholder: "lnbc1…, user@domain.com, or lnurl1…",
                                            value: "{invoice_input}",
                                            class: "w-full rounded-xl border border-border bg-background p-3 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                                            oninput: move |evt| {
                                                invoice_input.set(evt.value());
                                                send_error.set(None);
                                                send_success.set(None);
                                            },
                                        }
                                    }

                                    if input_requires_explicit_amount(&invoice_input.read()) {
                                        div { class: "space-y-1.5",
                                            WalletAmountInput {
                                                asset: AmountAsset::BtcSats,
                                                amount_native: send_amount_sats,
                                                label: if is_lnurl_or_lightning_address(&invoice_input.read()) {
                                                    "Amount to Send (Lightning Address / LNURL)".to_string()
                                                } else {
                                                    "Explicit Amount (Amountless BOLT11 Invoice)".to_string()
                                                },
                                            }
                                            p { class: "text-[11px] text-muted-foreground",
                                                if is_lnurl_or_lightning_address(&invoice_input.read()) {
                                                    "We will fetch a fixed-amount BOLT11 invoice from this endpoint before asking you to confirm."
                                                } else {
                                                    "This BOLT11 invoice carries no embedded amount. Enter the exact satoshis to pay via NIP-47."
                                                }
                                            }
                                        }
                                    }

                                    if let Some(ref warn) = *ambiguous_warning.read() {
                                        div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-700 dark:text-amber-300 space-y-2",
                                            div { class: "flex items-center gap-1.5 font-semibold",
                                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                "Payment Status Unconfirmed — Retry Locked"
                                            }
                                            p { "{warn}" }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-medium cursor-pointer",
                                                onclick: move |_| ambiguous_warning.set(None),
                                                "I Checked My Wallet — Unlock"
                                            }
                                        }
                                    }

                                    if let Some(ref err) = *send_error.read() {
                                        div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                            "{err}"
                                        }
                                    }
                                    if let Some(ref ok) = *send_success.read() {
                                        div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                                            CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            "{ok}"
                                        }
                                    }

                                    button {
                                        r#type: "button",
                                        disabled: ambiguous_warning.read().is_some()
                                            || *sending.read()
                                            || *resolving_lnurl.read()
                                            || invoice_input.read().trim().is_empty(),
                                        class: "px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            if *resolving_lnurl.peek() || *sending.peek() {
                                                return;
                                            }
                                            let raw = invoice_input.peek().trim().to_string();
                                            let explicit_sats = *send_amount_sats.peek();
                                            let rail_alias = alias_label.clone();
                                            match validate_manual_bolt11_with_amount(&raw, explicit_sats) {
                                                Ok(NwcPayTarget::FixedBolt11 { invoice: cleaned, sats }) => {
                                                    send_error.set(None);
                                                    pending_pay_invoice.set(Some(PendingNwcPay {
                                                        invoice: cleaned.clone(),
                                                        amount_msats_override: None,
                                                        sats,
                                                    }));
                                                    review_details.set(Some(PreSendReviewDetails {
                                                        title: "Confirm NWC Payment".to_string(),
                                                        recipient_label: truncate_middle(&cleaned, 18, 12),
                                                        recipient_pubkey: None,
                                                        rail_label: format!("NWC · {}", rail_alias),
                                                        amount_display: format_sats_exact(sats),
                                                        fiat_display: format_btc_fiat_reactive(sats),
                                                        fee_display: Some("Routed by NWC wallet".to_string()),
                                                        total_display: format_sats_exact(sats),
                                                        memo: None,
                                                        warnings: vec![],
                                                        confirm_label: format!("Pay {}", format_sats_exact(sats)),
                                                    }));
                                                    review_open.set(true);
                                                }
                                                Ok(NwcPayTarget::AmountlessBolt11 { invoice: cleaned, sats }) => {
                                                    send_error.set(None);
                                                    pending_pay_invoice.set(Some(PendingNwcPay {
                                                        invoice: cleaned.clone(),
                                                        amount_msats_override: Some(sats.saturating_mul(1000)),
                                                        sats,
                                                    }));
                                                    review_details.set(Some(PreSendReviewDetails {
                                                        title: "Confirm Amountless NWC Payment".to_string(),
                                                        recipient_label: truncate_middle(&cleaned, 18, 12),
                                                        recipient_pubkey: None,
                                                        rail_label: format!("NWC · {}", rail_alias),
                                                        amount_display: format_sats_exact(sats),
                                                        fiat_display: format_btc_fiat_reactive(sats),
                                                        fee_display: Some("Routed by NWC wallet".to_string()),
                                                        total_display: format_sats_exact(sats),
                                                        memo: Some("Explicit amount supplied for amountless BOLT11 invoice".to_string()),
                                                        warnings: vec![
                                                            "Amountless invoice: your NWC wallet must support NIP-47 amount override.".to_string(),
                                                        ],
                                                        confirm_label: format!("Pay {}", format_sats_exact(sats)),
                                                    }));
                                                    review_open.set(true);
                                                }
                                                Ok(NwcPayTarget::LnurlOrAddress { target, sats }) => {
                                                    send_error.set(None);
                                                    resolving_lnurl.set(true);
                                                    let stamp = lnurl_resolve_guard.bump();
                                                    spawn(async move {
                                                        match resolve_lnurl_or_lud16_invoice(&target, sats).await {
                                                            Ok(bolt11) => {
                                                                if lnurl_resolve_guard.is_stale(stamp) {
                                                                    return;
                                                                }
                                                                match validate_manual_bolt11_with_amount(&bolt11, None) {
                                                                    Ok(NwcPayTarget::FixedBolt11 { invoice: cleaned, sats: inv_sats })
                                                                        if inv_sats == sats =>
                                                                    {
                                                                        pending_pay_invoice.set(Some(PendingNwcPay {
                                                                            invoice: cleaned,
                                                                            amount_msats_override: None,
                                                                            sats: inv_sats,
                                                                        }));
                                                                        review_details.set(Some(PreSendReviewDetails {
                                                                            title: "Confirm NWC Payment".to_string(),
                                                                            recipient_label: target,
                                                                            recipient_pubkey: None,
                                                                            rail_label: format!("NWC · {}", rail_alias),
                                                                            amount_display: format_sats_exact(inv_sats),
                                                                            fiat_display: format_btc_fiat_reactive(inv_sats),
                                                                            fee_display: Some("Routed by NWC wallet".to_string()),
                                                                            total_display: format_sats_exact(inv_sats),
                                                                            memo: None,
                                                                            warnings: vec![],
                                                                            confirm_label: format!("Pay {}", format_sats_exact(inv_sats)),
                                                                        }));
                                                                        review_open.set(true);
                                                                    }
                                                                    Ok(_) => {
                                                                        send_error.set(Some(
                                                                            "LNURL endpoint returned an invoice whose amount does not match your requested satoshis.".to_string(),
                                                                        ));
                                                                    }
                                                                    Err(e) => {
                                                                        send_error.set(Some(format!("Invalid invoice returned by LNURL endpoint: {e}")));
                                                                    }
                                                                }
                                                            }
                                                            Err(e) => {
                                                                if !lnurl_resolve_guard.is_stale(stamp) {
                                                                    send_error.set(Some(e));
                                                                }
                                                            }
                                                        }
                                                        if !lnurl_resolve_guard.is_stale(stamp) {
                                                            resolving_lnurl.set(false);
                                                        }
                                                    });
                                                }
                                                Err(e) => {
                                                    send_error.set(Some(e));
                                                }
                                            }
                                        },
                                        if *resolving_lnurl.read() {
                                            "Resolving LNURL…"
                                        } else {
                                            "Review Payment"
                                        }
                                    }
                                }
                            } else {
                                // ── NWC Receive Form ──
                                div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                    WalletAmountInput {
                                        asset: AmountAsset::BtcSats,
                                        amount_native: receive_amount_sats,
                                        label: "Amount to Receive".to_string(),
                                    }
                                    div { class: "space-y-1.5",
                                        label { class: "text-xs font-medium text-muted-foreground", "Memo (optional)" }
                                        input {
                                            r#type: "text",
                                            aria_label: "Invoice description",
                                            placeholder: "What is this payment for?",
                                            value: "{receive_memo}",
                                            class: "w-full rounded-xl border border-border bg-background px-3.5 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                                            oninput: move |evt| receive_memo.set(evt.value()),
                                        }
                                    }
                                    if let Some(ref err) = *receive_error.read() {
                                        div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                            "{err}"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *creating_invoice.read() || receive_amount_sats.read().is_none(),
                                        class: "px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            if *creating_invoice.peek() {
                                                return;
                                            }
                                            let Some(sats) = *receive_amount_sats.peek() else {
                                                return;
                                            };
                                            let desc = receive_memo.peek().trim().to_string();
                                            let desc_opt = (!desc.is_empty()).then_some(desc);
                                            creating_invoice.set(true);
                                            receive_error.set(None);
                                            receive_settled.set(false);
                                            let stamp = receive_poll_guard.bump();
                                            spawn(async move {
                                                match nwc_store::make_invoice(sats.saturating_mul(1000), desc_opt, Some(3600)).await {
                                                    Ok(resp) => {
                                                        if receive_poll_guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        let bolt11 = resp.invoice.clone();
                                                        let hash = resp.payment_hash.clone();
                                                        generated_invoice.set(Some((bolt11.clone(), hash.clone())));
                                                        creating_invoice.set(false);
                                                        // Passive settlement poll with stale guard
                                                        for _ in 0..45u8 {
                                                            crate::platform::timer::sleep_ms(4000).await;
                                                            if receive_poll_guard.is_stale(stamp) {
                                                                return;
                                                            }
                                                            if let Ok(lookup) = nwc_store::lookup_invoice(Some(bolt11.clone()), hash.clone()).await
                                                                && (matches!(lookup.state, Some(TransactionState::Settled | TransactionState::Accepted))
                                                                    || lookup.settled_at.is_some_and(|t| t.as_secs() > 0))
                                                            {
                                                                if !receive_poll_guard.is_stale(stamp) {
                                                                    receive_settled.set(true);
                                                                    let _ = nwc_store::refresh_balance().await;
                                                                }
                                                                return;
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        if !receive_poll_guard.is_stale(stamp) {
                                                            receive_error.set(Some(e));
                                                            creating_invoice.set(false);
                                                        }
                                                    }
                                                }
                                            });
                                        },
                                        if *creating_invoice.read() { "Generating Invoice…" } else { "Generate Lightning Invoice" }
                                    }

                                    if let Some((ref bolt11, _)) = *generated_invoice.read() {
                                        div { class: "rounded-2xl border border-border bg-muted/30 p-4 space-y-3 text-center",
                                            if *receive_settled.read() {
                                                div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-xs font-semibold",
                                                    CheckCircleIcon { class: "w-4 h-4".to_string() }
                                                    "Payment Received!"
                                                }
                                            } else {
                                                div { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground",
                                                    BoltIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                    "Waiting for Lightning payment…"
                                                }
                                            }
                                            div { class: "flex justify-center bg-white p-3 rounded-xl mx-auto w-fit",
                                                QrCodeSvg {
                                                    value: bolt11.clone(),
                                                    label: "NWC Lightning receive invoice QR".to_string(),
                                                    class: "w-52 h-52".to_string(),
                                                }
                                            }
                                            p { class: "font-mono text-[11px] break-all text-muted-foreground", "{bolt11}" }
                                            CopyButton {
                                                value: bolt11.clone(),
                                                label: Some("Copy Invoice".to_string()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    NwcWalletTab::Activity => rsx! {
                        div { class: "space-y-3",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-1.5",
                                    for (f, lbl) in [
                                        (NwcActivityFilter::All, "All"),
                                        (NwcActivityFilter::Zaps, "Zaps"),
                                        (NwcActivityFilter::Payments, "Payments"),
                                    ] {
                                        {
                                            let active = *tx_filter.read() == f;
                                            rsx! {
                                                button {
                                                    key: "{lbl}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                    } else {
                                                        "px-3 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| tx_filter.set(f),
                                                    "{lbl}"
                                                }
                                            }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "text-xs text-primary hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        let stamp = tx_fetch_guard.bump();
                                        loading_txs.set(true);
                                        spawn(async move {
                                            if let Ok(list) = nwc_store::list_transactions(30, 0, false).await
                                                && !tx_fetch_guard.is_stale(stamp)
                                            {
                                                transactions.set(list);
                                            }
                                            if !tx_fetch_guard.is_stale(stamp) {
                                                loading_txs.set(false);
                                            }
                                        });
                                    },
                                    {tr("common.refresh")}
                                }
                            }

                            if let Some(ref err) = *txs_error.read() {
                                div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                    "{err}"
                                }
                            } else if *loading_txs.read() && filtered_txs.is_empty() {
                                p { class: "text-xs text-muted-foreground py-4", {tr("common.loading")} }
                            } else if filtered_txs.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-6 text-center text-xs text-muted-foreground",
                                    "No matching NWC transactions."
                                }
                            } else {
                                div { class: "rounded-2xl border border-border bg-card divide-y divide-border/60 overflow-hidden",
                                    for tx in filtered_txs {
                                        {
                                            let is_in = matches!(tx.transaction_type, Some(TransactionType::Incoming));
                                            let sign = if is_in { "+" } else { "-" };
                                            let sats = tx.amount / 1000;
                                            let ts = tx.settled_at.unwrap_or(tx.created_at).as_secs();
                                            let title = tx.description.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
                                                if is_in { "Received Lightning".to_string() } else { "Sent Lightning".to_string() }
                                            });
                                            let tx_for_click = tx.clone();
                                            let alias_for_click = alias_label.clone();
                                            rsx! {
                                                button {
                                                    key: "act-{tx.payment_hash}-{ts}",
                                                    r#type: "button",
                                                    class: "w-full px-4 py-3 flex items-center justify-between gap-3 text-start hover:bg-accent/40 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let t = tx_for_click.clone();
                                                        let incoming = matches!(t.transaction_type, Some(TransactionType::Incoming));
                                                        let amount_sats = t.amount / 1000;
                                                        let fee_sats = t.fees_paid / 1000;
                                                        let payee_pk = crate::stores::clink_store::lookup_clink_offer_payee(&t.payment_hash)
                                                            .map(|r| r.recipient_pubkey);
                                                        active_receipt.set(Some(TxReceiptDetails {
                                                            id: t.payment_hash.clone(),
                                                            direction_label: if incoming { "Incoming".to_string() } else { "Outgoing".to_string() },
                                                            status_label: match t.state {
                                                                Some(TransactionState::Pending) => "Pending".to_string(),
                                                                Some(TransactionState::Failed) => "Failed".to_string(),
                                                                Some(TransactionState::Expired) => "Expired".to_string(),
                                                                _ => "Settled".to_string(),
                                                            },
                                                            is_incoming: incoming,
                                                            asset_badge: "BTC".to_string(),
                                                            rail_label: "NWC (NIP-47)".to_string(),
                                                            amount_display: format!("{}{}", if incoming { "+" } else { "-" }, format_sats_exact(amount_sats)),
                                                            fiat_display: format_btc_fiat_reactive(amount_sats),
                                                            fee_display: (fee_sats > 0).then(|| format_sats_exact(fee_sats)),
                                                            timestamp: t.settled_at.unwrap_or(t.created_at).as_secs(),
                                                            memo: t.description.clone(),
                                                            counterparty_pubkey: payee_pk,
                                                            note_event_id: None,
                                                            preimage: t.preimage.clone(),
                                                            txid: Some(t.payment_hash.clone()),
                                                            mint_or_server: Some(alias_for_click.clone()),
                                                            explorer_url: None,
                                                        }));
                                                        receipt_open.set(true);
                                                    },
                                                    div { class: "min-w-0",
                                                        div { class: "text-sm font-medium text-foreground truncate", "{title}" }
                                                        div { class: "text-xs text-muted-foreground", "{format_relative_timestamp(ts)}" }
                                                    }
                                                    div {
                                                        class: if is_in {
                                                            "font-mono text-sm font-semibold tabular-nums text-emerald-600 dark:text-emerald-400 shrink-0"
                                                        } else {
                                                            "font-mono text-sm font-semibold tabular-nums text-foreground shrink-0"
                                                        },
                                                        if hide_balances {
                                                            "••••"
                                                        } else {
                                                            "{sign}{format_sats_exact(sats)}"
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
                    NwcWalletTab::Settings => rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                            div { class: "space-y-1",
                                h4 { class: "text-sm font-semibold text-foreground", "Connected NWC Wallet" }
                                p { class: "text-xs text-muted-foreground",
                                    "Alias: {alias_label}"
                                }
                                if let Some(ref pk) = nwc_info.as_ref().and_then(|i| i.pubkey.clone()) {
                                    p { class: "text-xs font-mono text-muted-foreground break-all",
                                        "Node pubkey: {truncate_middle(pk, 12, 10)}"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl border border-destructive/40 text-destructive hover:bg-destructive/10 text-xs font-semibold transition cursor-pointer",
                                onclick: move |_| confirm_disconnect.set(true),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Disconnect NWC Wallet"
                            }
                        }
                    },
                }
            }

            PreSendReviewModal {
                open: review_open,
                details: review_details.read().clone(),
                submitting: *sending.read(),
                on_close: move |_| {
                    if !*sending.peek() {
                        review_open.set(false);
                    }
                },
                on_confirm: move |_| {
                    if *sending.peek() || ambiguous_warning.peek().is_some() {
                        return;
                    }
                    let Some(pending) = pending_pay_invoice.peek().clone() else {
                        return;
                    };
                    let recheck_sats = pending.amount_msats_override.map(|m| m / 1000);
                    if let Err(e) = validate_manual_bolt11_with_amount(&pending.invoice, recheck_sats) {
                        send_error.set(Some(e));
                        review_open.set(false);
                        return;
                    }
                    sending.set(true);
                    send_error.set(None);
                    send_success.set(None);
                    spawn(async move {
                        let outcome = match pending.amount_msats_override {
                            Some(msats) => {
                                pay_nwc_amountless_invoice_verified(pending.invoice, msats).await
                            }
                            None => nwc_store::pay_invoice_verified(pending.invoice).await,
                        };
                        match outcome {
                            NwcPayOutcome::Paid { .. } => {
                                send_success.set(Some(format!(
                                    "Paid {} via NWC!",
                                    format_sats_exact(pending.sats)
                                )));
                                invoice_input.set(String::new());
                                send_amount_sats.set(None);
                                pending_pay_invoice.set(None);
                                review_open.set(false);
                            }
                            NwcPayOutcome::Ambiguous(reason) => {
                                ambiguous_warning.set(Some(reason));
                                review_open.set(false);
                            }
                            NwcPayOutcome::Failed(reason) => {
                                send_error.set(Some(reason));
                                review_open.set(false);
                            }
                        }
                        sending.set(false);
                    });
                },
            }

            TxReceiptSheet {
                open: receipt_open,
                receipt: active_receipt.read().clone(),
                on_close: move |_| receipt_open.set(false),
            }

            if *confirm_disconnect.read() {
                ConfirmModal {
                    title: "Disconnect NWC wallet?".to_string(),
                    message: "This removes your saved NIP-47 connection string from this device. Your funds remain safe in your NWC wallet.".to_string(),
                    confirm_text: Some("Disconnect".to_string()),
                    on_confirm: move |_| {
                        confirm_disconnect.set(false);
                        receive_poll_guard.bump();
                        tx_fetch_guard.bump();
                        generated_invoice.set(None);
                        receive_settled.set(false);
                        receive_error.set(None);
                        creating_invoice.set(false);
                        transactions.set(Vec::new());
                        txs_error.set(None);
                        loading_txs.set(false);
                        pending_pay_invoice.set(None);
                        review_open.set(false);
                        review_details.set(None);
                        ambiguous_warning.set(None);
                        send_error.set(None);
                        send_success.set(None);
                        receipt_open.set(false);
                        active_receipt.set(None);
                        nwc_store::disconnect_nwc(false);
                    },
                    on_cancel: move |_| confirm_disconnect.set(false),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::{sha256, Hash};
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder};

    fn signed_invoice(msats: Option<u64>, created_offset_secs: i64, expiry_secs: u64) -> String {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x33; 32]).unwrap();
        let hash = sha256::Hash::hash(b"nwc-workspace-test-invoice");
        let now = crate::platform::timestamp::now_secs() as i64;
        let ts = (now + created_offset_secs).max(1) as u64;
        let mut builder = InvoiceBuilder::new(Currency::Bitcoin)
            .description("NWC test".to_string())
            .payment_hash(hash)
            .payment_secret(lightning_invoice::PaymentSecret([0x44; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(ts))
            .expiry_time(std::time::Duration::from_secs(expiry_secs));
        if let Some(m) = msats {
            builder = builder.amount_milli_satoshis(m);
        }
        builder
            .min_final_cltv_expiry_delta(40)
            .build_signed(|msg_hash| secp.sign_ecdsa_recoverable(msg_hash, &sk))
            .unwrap()
            .to_string()
    }

    #[test]
    fn manual_bolt11_validator_strips_mixed_case_and_rejects_subsat_zero_and_expired() {
        let ok_inv = signed_invoice(Some(21_000), 0, 3600);
        let (cleaned, sats) =
            validate_manual_bolt11_invoice(&format!("  Lightning:{ok_inv}  ")).expect("valid");
        assert_eq!(cleaned, ok_inv);
        assert_eq!(sats, 21);

        let zero_inv = signed_invoice(Some(0), 0, 3600);
        assert!(validate_manual_bolt11_invoice(&zero_inv).is_err());

        let subsat_inv = signed_invoice(Some(500), 0, 3600);
        assert!(validate_manual_bolt11_invoice(&subsat_inv).is_err());

        let fractional_inv = signed_invoice(Some(1_999), 0, 3600);
        assert!(validate_manual_bolt11_invoice(&fractional_inv).is_err());

        let amountless_inv = signed_invoice(None, 0, 3600);
        // Amountless without explicit amount MUST still fail closed for safety.
        assert!(validate_manual_bolt11_invoice(&amountless_inv).is_err());
        assert!(validate_manual_bolt11_with_amount(&amountless_inv, None).is_err());
        assert!(validate_manual_bolt11_with_amount(&amountless_inv, Some(0)).is_err());
        // Amountless with explicit positive satoshi amount succeeds validation.
        assert_eq!(
            validate_manual_bolt11_with_amount(&amountless_inv, Some(250)).expect("explicit sats"),
            NwcPayTarget::AmountlessBolt11 {
                invoice: amountless_inv.clone(),
                sats: 250,
            }
        );
        assert!(input_requires_explicit_amount(&amountless_inv));

        // Lightning Address requires explicit positive satoshi amount.
        assert!(validate_manual_bolt11_with_amount("alice@example.com", None).is_err());
        assert!(validate_manual_bolt11_with_amount("alice@example.com", Some(0)).is_err());
        assert_eq!(
            validate_manual_bolt11_with_amount("lightning:alice@example.com", Some(1000))
                .expect("lud16 with amount"),
            NwcPayTarget::LnurlOrAddress {
                target: "alice@example.com".to_string(),
                sats: 1000,
            }
        );
        assert!(input_requires_explicit_amount("alice@example.com"));

        let expired_inv = signed_invoice(Some(10_000), -7200, 60);
        assert!(validate_manual_bolt11_invoice(&expired_inv).is_err());
    }
}
