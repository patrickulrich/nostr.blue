use crate::components::NwcSetupModal;
use crate::stores::{nwc_store, settings_store};
use dioxus::prelude::*;

#[component]
pub(super) fn NwcSettingsSection() -> Element {
    let mut show_nwc_modal = use_signal(|| false);
    let mut show_txs = use_signal(|| false);
    let mut loading_txs = use_signal(|| false);
    let mut txs_error = use_signal(|| None::<String>);
    let mut transactions = use_signal(Vec::<nwc::prelude::LookupInvoiceResponse>::new);
    let nwc_status = nwc_store::NWC_STATUS.read().clone();
    let nwc_balance = *nwc_store::NWC_BALANCE.read();
    rsx! {
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "⚡ Nostr Wallet Connect"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-47" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    "Connect your lightning wallet to enable instant zaps and payments."
                }
                match &nwc_status {
                    nwc_store::ConnectionStatus::Connected => {
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "p-4 bg-green-50 dark:bg-green-900/20 border border-green-200
                                                                                                                                                                                                                                                                                                                                                                                                                                                    dark:border-green-800 rounded-lg",
                                    div { class: "flex items-center gap-2 mb-2",
                                        span { class: "text-sm font-medium text-green-800 dark:text-green-200",
                                            "✓ Wallet Connected"
                                        }
                                    }
                                    if let Some(balance_msats) = nwc_balance {
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-xs text-gray-600 dark:text-gray-400", "Balance:" }
                                            span { class: "text-sm font-mono text-gray-900 dark:text-white",
                                                {format!("{} sats", balance_msats / 1000)}
                                            }
                                        }
                                    }
                                }
                                div { class: "flex gap-3",
                                    button {
                                        class: "px-4 py-2 text-sm bg-muted
                                                                                                                                                                                                                                                                                                                                                                                                                                                        text-foreground rounded-lg
                                                                                                                                                                                                                                                                                                                                                                                                                                                        hover:bg-accent transition-colors",
                                        onclick: move |_| {
                                            spawn(async move {
                                                let _ = nwc_store::refresh_balance().await;
                                            });
                                        },
                                        "Refresh Balance"
                                    }
                                    button {
                                        class: "px-4 py-2 text-sm bg-muted text-foreground rounded-lg hover:bg-accent transition-colors",
                                        onclick: move |_| {
                                            let next = !*show_txs.peek();
                                            show_txs.set(next);
                                            if next {
                                                loading_txs.set(true);
                                                txs_error.set(None);
                                                spawn(async move {
                                                    match nwc_store::list_transactions(20, 0, false).await {
                                                        Ok(list) => transactions.set(list),
                                                        Err(e) => txs_error.set(Some(e)),
                                                    }
                                                    loading_txs.set(false);
                                                });
                                            }
                                        },
                                        if *show_txs.read() { "Hide History" } else { "Transactions" }
                                    }
                                    button {
                                        class: "px-4 py-2 text-sm bg-red-100 dark:bg-red-900/30
                                                                                                                                                                                                                                                                                                                                                                                                                                                        text-red-700 dark:text-red-300 rounded-lg
                                                                                                                                                                                                                                                                                                                                                                                                                                                        hover:bg-red-200 dark:hover:bg-red-900/50 transition-colors",
                                        onclick: move |_| {
                                            nwc_store::disconnect_nwc(false);
                                        },
                                        "Disconnect"
                                    }
                                }
                                if *show_txs.read() {
                                    div { class: "mt-3 rounded-lg border border-border p-3 space-y-2",
                                        if *loading_txs.read() {
                                            p { class: "text-xs text-muted-foreground", "Loading NWC transactions..." }
                                        } else if let Some(ref err) = *txs_error.read() {
                                            p { class: "text-xs text-destructive", "Could not load transactions: {err}" }
                                        } else if transactions.read().is_empty() {
                                            p { class: "text-xs text-muted-foreground", "No recent transactions." }
                                        } else {
                                            div { class: "max-h-60 overflow-y-auto divide-y divide-border",
                                                for tx in transactions.read().iter() {
                                                    {
                                                        let is_in = matches!(
                                                            tx.transaction_type,
                                                            Some(nwc::prelude::TransactionType::Incoming)
                                                        );
                                                        let sats = tx.amount / 1000;
                                                        let sign = if is_in { "+" } else { "-" };
                                                        let color = if is_in {
                                                            "text-green-600 dark:text-green-400"
                                                        } else {
                                                            "text-amber-600 dark:text-amber-400"
                                                        };
                                                        let desc = tx
                                                            .description
                                                            .as_deref()
                                                            .filter(|d| !d.trim().is_empty())
                                                            .unwrap_or(if is_in { "Incoming payment" } else { "Outgoing payment" });
                                                        rsx! {
                                                            div {
                                                                key: "{tx.payment_hash}",
                                                                class: "py-2 flex items-center justify-between gap-2 text-xs",
                                                                span { class: "truncate text-foreground", "{desc}" }
                                                                span { class: "font-mono font-semibold shrink-0 {color}",
                                                                    "{sign}{sats} sats"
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
                    nwc_store::ConnectionStatus::Connecting => {
                        rsx! {
                            div { class: "p-4 bg-blue-50 dark:bg-blue-900/20 border border-blue-200
                                                                                                                                                                                                                                                                                                                                                                                                                                                dark:border-blue-800 rounded-lg",
                                p { class: "text-sm text-blue-800 dark:text-blue-200", "Connecting to wallet..." }
                            }
                        }
                    }
                    nwc_store::ConnectionStatus::Error(error) => {
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "p-4 bg-red-50 dark:bg-red-900/20 border border-red-200
                                                                                                                                                                                                                                                                                                                                                                                                                                                    dark:border-red-800 rounded-lg",
                                    p { class: "text-sm text-red-800 dark:text-red-200", "Connection error: {error}" }
                                }
                                button {
                                    class: "px-4 py-2 text-sm bg-purple-600 text-white rounded-lg
                                                                                                                                                                                                                                                                                                                                                                                                                                                    hover:bg-purple-700 transition-colors",
                                    onclick: move |_| show_nwc_modal.set(true),
                                    "Connect Wallet"
                                }
                            }
                        }
                    }
                    nwc_store::ConnectionStatus::Disconnected => {
                        rsx! {
                            button {
                                class: "px-4 py-2 text-sm bg-purple-600 text-white rounded-lg
                                                                                                                                                                                                                                                                                                                                                                                                                                                hover:bg-purple-700 transition-colors",
                                onclick: move |_| show_nwc_modal.set(true),
                                "Connect Wallet"
                            }
                        }
                    }
                }
                {
                    #[cfg(feature = "cashu")]
                    {
                        rsx! {
                            div { class: "mt-6 pt-6 border-t border-gray-200 dark:border-gray-700",
                                div { class: "flex items-center justify-between p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg",
                                    div {
                                        div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                            "Auto-load Cashu Wallet"
                                        }
                                        p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                            "Initialize Cashu wallet automatically on app startup for ecash payments"
                                        }
                                    }
                                    label { class: "relative inline-flex items-center cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            class: "sr-only peer",
                                            checked: settings_store::SETTINGS.read().cashu_wallet_auto_load,
                                            onchange: move |evt| {
                                                let enabled = evt.checked();
                                                spawn(async move {
                                                    settings_store::update_cashu_wallet_auto_load(enabled).await;
                                                    if !enabled {
                                                        let current_pref = settings_store::SETTINGS
                                                            .read()
                                                            .payment_method_preference
                                                            .clone();
                                                        if current_pref == "cashu_first" {
                                                            let new_pref = if nwc_store::is_connected() {
                                                                "nwc_first"
                                                            } else {
                                                                "always_ask"
                                                            };
                                                            settings_store::update_payment_method_preference(
                                                                    new_pref.to_string(),
                                                                )
                                                                .await;
                                                            log::info!(
                                                                "Reset payment preference from cashu_first to {}", new_pref
                                                            );
                                                        }
                                                    }
                                                });
                                            },
                                        }
                                        div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-600 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                                    }
                                }
                            }
                        }
                    }
                }
                if matches!(nwc_status, nwc_store::ConnectionStatus::Connected)
                {
                    div { class: "mt-6 pt-6 border-t border-gray-200 dark:border-gray-700",
                        h4 { class: "text-sm font-medium text-gray-900 dark:text-white mb-3",
                            "Payment Method Preference"
                        }
                        p { class: "text-xs text-gray-600 dark:text-gray-400 mb-3",
                            "Choose how you want to pay when zapping content"
                        }
                        div { class: "space-y-2",
                            {
                                #[cfg(feature = "cashu")]
                                {
                                    rsx! {
                                        if settings_store::SETTINGS.read().cashu_wallet_auto_load {
                                            label { class: "flex items-start gap-3 p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg cursor-pointer
                                                        hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors",
                                                input {
                                                    r#type: "radio",
                                                    name: "payment_method",
                                                    value: "cashu_first",
                                                    checked: settings_store::SETTINGS.read().payment_method_preference == "cashu_first",
                                                    onchange: move |_| {
                                                        spawn(async move {
                                                            settings_store::update_payment_method_preference("cashu_first".to_string())
                                                                .await;
                                                        });
                                                    },
                                                }
                                                div {
                                                    div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                                        "Cashu First (Nutzaps)"
                                                    }
                                                    p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                                        "Send ecash via Nostr if recipient supports, fallback to Lightning"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if matches!(nwc_status, nwc_store::ConnectionStatus::Connected) {
                                label { class: "flex items-start gap-3 p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg cursor-pointer
                                            hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors",
                                    input {
                                        r#type: "radio",
                                        name: "payment_method",
                                        value: "nwc_first",
                                        checked: settings_store::SETTINGS.read().payment_method_preference == "nwc_first",
                                        onchange: move |_| {
                                            spawn(async move {
                                                settings_store::update_payment_method_preference("nwc_first".to_string())
                                                    .await;
                                            });
                                        },
                                    }
                                    div {
                                        div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                            "NWC First (Recommended)"
                                        }
                                        p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                            "Try NWC, fallback to WebLN, then show invoice"
                                        }
                                    }
                                }
                            }
                            label { class: "flex items-start gap-3 p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg cursor-pointer
                                        hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors",
                                input {
                                    r#type: "radio",
                                    name: "payment_method",
                                    value: "webln_first",
                                    checked: settings_store::SETTINGS.read().payment_method_preference == "webln_first",
                                    onchange: move |_| {
                                        spawn(async move {
                                            settings_store::update_payment_method_preference("webln_first".to_string())
                                                .await;
                                        });
                                    },
                                }
                                div {
                                    div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                        "WebLN First"
                                    }
                                    p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                        "Try WebLN extension, fallback to NWC, then show invoice"
                                    }
                                }
                            }
                            label { class: "flex items-start gap-3 p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg cursor-pointer
                                        hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors",
                                input {
                                    r#type: "radio",
                                    name: "payment_method",
                                    value: "always_ask",
                                    checked: settings_store::SETTINGS.read().payment_method_preference == "always_ask",
                                    onchange: move |_| {
                                        spawn(async move {
                                            settings_store::update_payment_method_preference("always_ask".to_string())
                                                .await;
                                        });
                                    },
                                }
                                div {
                                    div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                        "Always Ask"
                                    }
                                    p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                        "Show payment method selector each time"
                                    }
                                }
                            }
                            label { class: "flex items-start gap-3 p-3 bg-gray-50 dark:bg-gray-700/50 rounded-lg cursor-pointer
                                        hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors",
                                input {
                                    r#type: "radio",
                                    name: "payment_method",
                                    value: "manual_only",
                                    checked: settings_store::SETTINGS.read().payment_method_preference == "manual_only",
                                    onchange: move |_| {
                                        spawn(async move {
                                            settings_store::update_payment_method_preference("manual_only".to_string())
                                                .await;
                                        });
                                    },
                                }
                                div {
                                    div { class: "text-sm font-medium text-gray-900 dark:text-white",
                                        "Manual Only"
                                    }
                                    p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                        "Always show QR code and invoice (no auto-payment)"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        if *show_nwc_modal.read() {
            NwcSetupModal { on_close: move |_| show_nwc_modal.set(false) }
        }
    }
}
