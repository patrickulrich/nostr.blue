use crate::components::cashu::{NutzapBadge, WalletHealthIndicator, WalletHealthModal};
use crate::components::icons::{
    ArrowUpIcon, ArrowsExchangeIcon, BitcoinIcon, DownloadArrowIcon, FileTextIcon, MailIcon,
    SendIcon, SettingsIcon, SparklesIcon, ZapIcon,
};
use crate::services::payments::btc_price;
use crate::stores::cashu;
use crate::stores::cashu_cdk_bridge::WALLET_BALANCES;
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::utils::format_sats_with_separator;
use dioxus::prelude::*;

#[component]
pub fn WalletBalanceCard(
    on_send: EventHandler<()>,
    on_receive: EventHandler<()>,
    on_lightning_deposit: EventHandler<()>,
    on_lightning_withdraw: EventHandler<()>,
    on_onchain: EventHandler<()>,
    on_optimize: EventHandler<()>,
    on_transfer: EventHandler<()>,
    on_create_request: EventHandler<()>,
    on_pay_request: EventHandler<()>,
    on_nutzap_settings: EventHandler<()>,
    on_nutzap_inbox: EventHandler<()>,
) -> Element {
    let balances = WALLET_BALANCES.read();
    let proof_count = cashu::get_total_proof_count();
    let mint_count = cashu::get_mints().len();
    let mut show_health_modal = use_signal(|| false);
    let formatted_balance = format_sats_with_separator(balances.available);
    let has_pending = balances.pending > 0;
    let formatted_pending = format_sats_with_separator(balances.pending);
    let display_currency = SETTINGS.resolve().payments().read().display_currency.clone();
    let fiat_equivalent =
        btc_price::format_secondary_price(balances.available as f64, "SATS", &display_currency);

    rsx! {
        div { class: "bg-gradient-to-br from-blue-500 to-blue-600 rounded-2xl p-6 text-white shadow-lg shadow-blue-500/20",
            div { class: "mb-6",
                div { class: "text-xs font-semibold uppercase tracking-wider text-white/80 mb-1.5",
                    if has_pending {
                        "Available Balance"
                    } else {
                        "Total Balance"
                    }
                }
                div { class: "flex items-baseline gap-2 flex-wrap",
                    span { class: "text-4xl sm:text-5xl font-bold tracking-tight tabular-nums",
                        "{formatted_balance}"
                    }
                    span { class: "text-sm font-medium text-white/80", "sats" }
                }
                if let Some(ref fiat) = fiat_equivalent {
                    div { class: "text-sm text-white/85 font-medium mt-1 tabular-nums",
                        "{fiat}"
                    }
                }
                if has_pending {
                    div { class: "mt-2 text-xs text-white/85 flex items-center gap-2",
                        span { class: "inline-block w-2 h-2 rounded-full bg-amber-300 animate-pulse" }
                        span { "Pending: {formatted_pending} sats" }
                    }
                }
                WalletHealthIndicator { on_open_modal: move |_| show_health_modal.set(true) }
            }

            div { class: "space-y-3",
                div {
                    div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/75 mb-1.5",
                        "Lightning & On-Chain"
                    }
                    div { class: "grid grid-cols-3 gap-2.5",
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-3 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-1.5 cursor-pointer",
                            onclick: move |_| on_lightning_deposit.call(()),
                            ZapIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Deposit" }
                        }
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-3 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-1.5 cursor-pointer",
                            onclick: move |_| on_lightning_withdraw.call(()),
                            ArrowUpIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Withdraw" }
                        }
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-3 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-1.5 cursor-pointer",
                            onclick: move |_| on_onchain.call(()),
                            BitcoinIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "On-Chain" }
                        }
                    }
                }

                div {
                    div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/75 mb-1.5",
                        "Ecash"
                    }
                    div { class: "grid grid-cols-2 gap-2.5",
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_receive.call(()),
                            DownloadArrowIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Receive" }
                        }
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_send.call(()),
                            SendIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Send" }
                        }
                    }
                }

                div {
                    div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/75 mb-1.5",
                        "Payment Requests (NUT-18)"
                    }
                    div { class: "grid grid-cols-2 gap-2.5",
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_create_request.call(()),
                            FileTextIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Request" }
                        }
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_pay_request.call(()),
                            ZapIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Pay Request" }
                        }
                    }
                }

                div {
                    div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/75 mb-1.5",
                        "Nutzaps (NIP-61)"
                    }
                    div { class: "grid grid-cols-2 gap-2.5",
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_nutzap_settings.call(()),
                            SettingsIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Zap Settings" }
                        }
                        button {
                            r#type: "button",
                            class: "bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 relative cursor-pointer",
                            onclick: move |_| on_nutzap_inbox.call(()),
                            MailIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Zap Inbox" }
                            {
                                let pending_count = cashu::pending_nutzap_count();
                                let pending_value = cashu::pending_nutzap_value();
                                if pending_count > 0 {
                                    rsx! {
                                        div { class: "absolute -top-1.5 -right-1.5",
                                            NutzapBadge { count: Some(pending_count), value: Some(pending_value) }
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                        }
                    }
                }

                if mint_count >= 2 {
                    div {
                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/75 mb-1.5",
                            "Multi-Mint"
                        }
                        button {
                            r#type: "button",
                            class: "w-full bg-white/18 hover:bg-white/28 backdrop-blur-sm py-2.5 px-4 rounded-xl text-sm font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_transfer.call(()),
                            ArrowsExchangeIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Transfer Between Mints" }
                        }
                    }
                }

                if proof_count > 8 {
                    div { class: "pt-3 border-t border-white/20",
                        button {
                            r#type: "button",
                            class: "w-full bg-white/12 hover:bg-white/22 backdrop-blur-sm py-2 px-4 rounded-xl text-xs font-semibold transition flex items-center justify-center gap-2 cursor-pointer",
                            onclick: move |_| on_optimize.call(()),
                            SparklesIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Optimize Wallet ({proof_count} proofs)" }
                        }
                    }
                }
            }
        }
        WalletHealthModal {
            open: show_health_modal,
            on_close: move |_| show_health_modal.set(false),
        }
    }
}
