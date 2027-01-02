//! Emerald Balance Hero Card for `/bchwallet`.

use dioxus::prelude::*;

use super::{format_bch_alt, format_bch_fiat, format_bch_unit, BchPrefillAction};
use crate::components::icons::{
    ArrowUpIcon, BchIcon, ChevronDownIcon, QrCodeIcon, ShieldIcon,
};
use crate::stores::bch::{
    BchTransportMode, BchWalletStoreStoreExt, BCH_WALLET,
};
use crate::stores::ui::i18n::tr;

#[component]
pub fn BchBalanceHero(
    on_select_settings: EventHandler<()>,
    on_open_qr_scanner: EventHandler<()>,
    on_prefill: EventHandler<BchPrefillAction>,
) -> Element {
    let store = BCH_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let spendable = *store.spendable_sats().read();
    let confirmed = *store.confirmed_spendable_sats().read();
    let unconfirmed = *store.unconfirmed_spendable_sats().read();
    let frozen = *store.frozen_sats().read();
    let cashtokens_sats = *store.cashtokens_quarantined_sats().read();
    let cashtokens_cnt = *store.cashtokens_utxo_count().read();
    let utxo_count = *store.utxo_count().read();
    let fee_rate = *store.fee_rate_sat_per_byte().read();
    let tip_height = *store.chain_tip().read();
    let transport_mode = *store.transport_mode().read();
    let operation_label = store.active_operation().read().clone();
    let last_error = store.last_error().read().clone();
    let published_addr = store.prefs().read().last_published_address.clone();

    let hide_balances = crate::components::wallet_shared::is_balance_hidden();
    let fiat_str = format_bch_fiat(spendable);
    let (status_badge_cls, status_text) = match transport_mode {
        BchTransportMode::LiveWebSocket => (
            "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 border-emerald-500/25",
            "Live Fulcrum WSS",
        ),
        BchTransportMode::LiveWebSocketTor => (
            "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 border-emerald-500/25",
            "Live WSS via Tor",
        ),
        BchTransportMode::Connecting => (
            "bg-amber-500/12 text-amber-600 dark:text-amber-400 border-amber-500/25",
            "Connecting…",
        ),
        BchTransportMode::Offline => (
            "bg-muted text-muted-foreground border-border",
            "Offline",
        ),
    };

    rsx! {
        section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5 shadow-xs",
            div { class: "flex flex-wrap items-start justify-between gap-3",
                div { class: "space-y-1 min-w-0",
                    div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground",
                        span { "Spendable Balance" }
                        if utxo_count > 0 {
                            span { class: "text-[11px] tabular-nums", "· {utxo_count} UTXOs" }
                        }
                        if tip_height > 0 {
                            span { class: "text-[11px] font-mono tabular-nums", "· #{tip_height}" }
                        }
                    }
                    div { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground font-mono tabular-nums break-all",
                        if hide_balances { "••••" } else { "{format_bch_unit(spendable, unit)}" }
                    }
                    div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                        if hide_balances {
                            span { class: "font-mono", "Balance hidden" }
                        } else {
                            if let Some(ref fiat) = fiat_str {
                                span { class: "font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                    "≈ {fiat}"
                                }
                                span { "·" }
                            }
                            span { class: "font-mono tabular-nums", "{format_bch_alt(spendable, unit)}" }
                            span { "·" }
                            span { class: "tabular-nums", "~{fee_rate} sat/B" }
                        }
                    }
                }

                div { class: "flex flex-col items-end gap-1.5 shrink-0",
                    span {
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-[11px] font-semibold {status_badge_cls}",
                        span { class: "w-1.5 h-1.5 rounded-full bg-current" }
                        "{status_text}"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| on_select_settings.call(()),
                        BchIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                        if published_addr.is_some() {
                            "Nostr Tips Ready"
                        } else {
                            "Publish Tip Address"
                        }
                    }
                }
            }

            // Secondary breakdown pills (unconfirmed / frozen / CashTokens protection)
            if unconfirmed > 0 || frozen > 0 || cashtokens_cnt > 0 {
                div { class: "flex flex-wrap items-center gap-2 text-[11px]",
                    if unconfirmed > 0 {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border border-emerald-500/20 font-mono tabular-nums",
                            "0-conf: +{format_bch_unit(unconfirmed, unit)} (confirmed: {format_bch_unit(confirmed, unit)})"
                        }
                    }
                    if frozen > 0 {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-mono tabular-nums",
                            "Frozen: {format_bch_unit(frozen, unit)}"
                        }
                    }
                    if cashtokens_cnt > 0 {
                        span {
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/30 font-medium",
                            title: "UTXOs carrying CashTokens are strictly quarantined from ordinary BCH spends so tokens are never accidentally burned.",
                            ShieldIcon { class: "w-3 h-3".to_string() }
                            "{cashtokens_cnt} CashTokens UTXO protected ({format_bch_unit(cashtokens_sats, unit)})"
                        }
                    }
                }
            }

            if let Some(ref op) = operation_label {
                div { class: "flex items-center gap-2 text-xs text-emerald-600 dark:text-emerald-400 bg-emerald-500/8 border border-emerald-500/20 rounded-xl px-3 py-2",
                    div { class: "w-3 h-3 rounded-full border-2 border-emerald-500 border-t-transparent animate-spin shrink-0" }
                    span { "{op}" }
                }
            }

            if let Some(ref err) = last_error {
                div { class: "flex items-center justify-between gap-2 text-xs text-destructive bg-destructive/10 border border-destructive/30 rounded-xl px-3 py-2",
                    span { class: "break-words", "{err}" }
                    button {
                        r#type: "button",
                        class: "text-[11px] font-semibold underline shrink-0 cursor-pointer",
                        onclick: move |_| crate::stores::bch::clear_error_banner(),
                        "Dismiss"
                    }
                }
            }

            // Primary Quick Actions
            div { class: "grid grid-cols-3 gap-2.5",
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_prefill.call(BchPrefillAction::Send {
                        address: None,
                        amount_sats: None,
                        memo: None,
                    }),
                    ArrowUpIcon { class: "w-4 h-4".to_string() }
                    {tr("wallets.send")}
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_prefill.call(BchPrefillAction::Receive),
                    ChevronDownIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    {tr("wallets.receive")}
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_open_qr_scanner.call(()),
                    QrCodeIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    "Scan QR"
                }
            }
        }
    }
}
