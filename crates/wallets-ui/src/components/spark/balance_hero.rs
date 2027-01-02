//! Orange Bitcoin Lightning Balance Hero Card for `/sparkwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;

use super::{format_btc_fiat, format_relative_ts, SparkPrefillAction};
use crate::components::icons::{
    ArrowUpIcon, BoltIcon, ChevronDownIcon, QrCodeIcon, ShieldIcon,
};
use crate::stores::spark::{SparkKeySource, SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::ui::i18n::tr;

#[component]
pub fn SparkBalanceHero(
    on_select_settings: EventHandler<()>,
    on_open_qr_scanner: EventHandler<()>,
    on_prefill: EventHandler<SparkPrefillAction>,
) -> Element {
    let store = SPARK_WALLET.resolve();
    let balance_sats = *store.balance_sats().read();
    let recoverable_sats = *store.recoverable_funds_sats().read();
    let key_source = *store.key_source().read();
    let ln_addr = store
        .lightning_address()
        .read()
        .as_ref()
        .map(|a| a.lightning_address.clone());
    let tokens = store.tokens().read().clone();
    let private_mode = *store.private_mode_enabled().read();
    let last_synced = *store.last_synced_at().read();

    let hide_balances = crate::components::wallet_shared::is_balance_hidden();
    let fiat_str = format_btc_fiat(balance_sats);
    let key_label = match key_source {
        SparkKeySource::UnifiedFundingKey => "24-Word Funding Key",
        SparkKeySource::StandaloneImported => "Imported Spark Key",
    };

    rsx! {
        section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5 shadow-xs",
            div { class: "flex flex-wrap items-start justify-between gap-3",
                div { class: "space-y-1 min-w-0",
                    div { class: "flex flex-wrap items-center gap-2 text-xs font-medium text-muted-foreground",
                        span { "Spendable Balance" }
                        if let Some(ts) = last_synced {
                            span { class: "text-[11px]", "· Synced {format_relative_ts(ts)}" }
                        }
                    }
                    div { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground font-mono tabular-nums break-all",
                        if hide_balances { "••••" } else { "{format_sats_exact(balance_sats)}" }
                    }
                    div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                        if hide_balances {
                            span { class: "font-mono", "Balance hidden" }
                        } else {
                            if let Some(ref fiat) = fiat_str {
                                span { class: "font-semibold text-orange-600 dark:text-orange-400 tabular-nums",
                                    "≈ {fiat}"
                                }
                                span { "·" }
                            }
                            span { class: "font-mono tabular-nums",
                                {format!("{:.8} BTC", balance_sats as f64 / 100_000_000.0)}
                            }
                        }
                    }
                }

                div { class: "flex flex-col items-end gap-1.5 shrink-0",
                    span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-orange-500/25 bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[11px] font-semibold",
                        span { class: "w-1.5 h-1.5 rounded-full bg-orange-500" }
                        "Spark Mainnet"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| on_select_settings.call(()),
                        ShieldIcon { class: "w-3 h-3 text-orange-500".to_string() }
                        "{key_label}"
                    }
                }
            }

            // Secondary badges (Lightning Address, privacy mode, recoverable funds, non-BTC tokens)
            if ln_addr.is_some() || private_mode || recoverable_sats > 0 || !tokens.is_empty() {
                div { class: "flex flex-wrap items-center gap-2 text-[11px]",
                    if let Some(ref addr) = ln_addr {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-orange-500/10 text-orange-700 dark:text-orange-300 border border-orange-500/20 font-mono",
                            BoltIcon { class: "w-3 h-3".to_string() }
                            "{addr}"
                        }
                    }
                    if private_mode {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium",
                            "Private Mode"
                        }
                    }
                    if recoverable_sats > 0 {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/30 font-mono tabular-nums",
                            "Recoverable: {format_sats_exact(recoverable_sats)}"
                        }
                    }
                    for tok in tokens.iter() {
                        span {
                            key: "{tok.token_identifier}",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/60 text-foreground border border-border font-mono tabular-nums",
                            title: "{tok.name}",
                            "{tok.formatted_balance} {tok.ticker}"
                        }
                    }
                }
            }

            // Primary Quick Actions
            div { class: "grid grid-cols-3 gap-2.5",
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_prefill.call(SparkPrefillAction::SendTo(None)),
                    ArrowUpIcon { class: "w-4 h-4".to_string() }
                    {tr("wallets.send")}
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_prefill.call(SparkPrefillAction::Receive),
                    ChevronDownIcon { class: "w-4 h-4 text-orange-500".to_string() }
                    {tr("wallets.receive")}
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs sm:text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| on_open_qr_scanner.call(()),
                    QrCodeIcon { class: "w-4 h-4 text-orange-500".to_string() }
                    "Scan QR"
                }
            }
        }
    }
}
