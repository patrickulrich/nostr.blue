//! Dedicated Payments & Wallets Settings Portal (`/settings/payments`).
//!
//! Lets users:
//! - Turn payments completely ON or OFF (opt-in freedom)
//! - Enable ANY combination of wallets/rails simultaneously (0, 1, or many:
//!   Cashu Direct, Cashu → Lightning, NWC, WebLN, QR / External Lightning,
//!   NIP-A3 PayTo — never locked into a single payment method)
//! - Manage their Unified BIP-39 Funding Key (one phrase powering Cashu,
//!   Mostro, and future Bitcoin / stablecoin / altcoin rails)
//! - Configure default priority ordering, ask-before-paying preference,
//!   secondary display currency, and custom Mempool endpoint.

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
#[cfg(any(feature = "cashu", feature = "scruple"))]
use crate::components::icons::ExternalLinkIcon;
#[cfg(feature = "cashu")]
use crate::components::icons::WalletIcon;
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
use crate::components::icons::{
    BitcoinIcon, BoltIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon,
    GlobeIcon, KeyIcon, ShieldIcon,
};
use crate::components::{NwcSetupModal, SettingsStatusPill, SettingsTone};
#[cfg(feature = "mostro")]
use crate::components::SettingsNavRow;
use crate::platform::lightning;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple"))]
use crate::routes::Route;
use crate::stores::{nwc_store, onboarding, settings_store};
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
#[cfg(feature = "scruple")]
use nostrblue_protocol::scruple_tips::format_scruple_auto;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple"))]
use nostrblue_protocol::wallet_keys::derivation_paths;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};

const CURRENCY_OPTIONS: &[(&str, &str)] = &[
    ("USD", "USD ($)"),
    ("EUR", "EUR (€)"),
    ("GBP", "GBP (£)"),
    ("CAD", "CAD (CA$)"),
    ("AUD", "AUD (A$)"),
    ("CHF", "CHF"),
    ("JPY", "JPY (¥)"),
    ("BRL", "BRL (R$)"),
    ("MXN", "MXN (MX$)"),
];

#[component]
pub fn SettingsPayments() -> Element {
    let mut show_nwc_modal = use_signal(|| false);
    let mut show_txs = use_signal(|| false);
    let mut loading_txs = use_signal(|| false);
    let mut txs_error = use_signal(|| None::<String>);
    let mut transactions = use_signal(Vec::<nwc::prelude::LookupInvoiceResponse>::new);
    let mut mempool_input = use_signal(|| settings_store::SETTINGS.peek().mempool_endpoint.clone());
    let mut mempool_saved = use_signal(|| false);

    let settings = settings_store::SETTINGS.read().clone();
    let payments = settings.payments.clone();
    let nwc_status = nwc_store::NWC_STATUS.read().clone();
    let nwc_balance = *nwc_store::NWC_BALANCE.read();
    let has_webln = lightning::webln_available();
    let _fk_modal_tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
    let funds_word_count = onboarding::funds_mnemonic_word_count();
    let has_funds_key = funds_word_count.is_some();
    let is_pq_funds_key = funds_word_count == Some(24);

    #[cfg(feature = "cashu")]
    let cashu_balance_sats = crate::services::payments::coordinator::total_cashu_balance_sats();
    #[cfg(feature = "cashu")]
    let cashu_mint_count = crate::stores::cashu::get_mints().len();
    #[cfg(feature = "scruple")]
    let (scruple_total_grains, scruple_fed_count) = {
        use crate::stores::scruple::SCRUPLE_WALLET;
        let store = SCRUPLE_WALLET.resolve();
        let snapshot = store.read();
        (snapshot.total_balance_grains(), snapshot.federations.len())
    };

    let effective_rails = payments.effective_ordered_rails(&settings);
    let wallets_badge_text = if !payments.enabled {
        "Off".to_string()
    } else if effective_rails.is_empty() {
        "0 wallets active".to_string()
    } else if effective_rails.len() == 1 {
        "1 wallet active".to_string()
    } else {
        format!("{} wallets active", effective_rails.len())
    };
    let nwc_badge_text = nwc_balance
        .map(|bal_msats| format_sats_exact(bal_msats / 1000))
        .unwrap_or_else(|| "Connected".to_string());

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Payments,
            page_title: "Payments & Wallets".to_string(),
            page_subtitle: Some("Cashu, NWC, WebLN, QR invoices, currency, and funding key".to_string()),
            header_right: Some(rsx! {
                SettingsStatusPill {
                    label: wallets_badge_text.clone(),
                    tone: if payments.enabled { SettingsTone::Amber } else { SettingsTone::Neutral },
                }
            }),

            div { class: "space-y-6",
                // ── 1. Master Enable + Display Currency Card ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "flex items-start justify-between gap-4",
                        div { class: "space-y-1",
                            h2 { class: "text-base font-semibold text-foreground",
                                "Enable In-App Payments"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Turn payments on to connect any combination of wallets — use Cashu, Scruple, NWC, WebLN, and QR invoices side-by-side, or turn payments off completely."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: payments.enabled,
                                onchange: move |evt| {
                                    let next = evt.checked();
                                    spawn(async move {
                                        settings_store::set_payments_enabled(next).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-muted peer-focus:outline-hidden rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-primary" }
                        }
                    }

                    // Display Currency Row
                    div { class: "pt-4 border-t border-border/60 flex flex-wrap items-center justify-between gap-3",
                        div {
                            span { class: "text-sm font-medium text-foreground block",
                                "Secondary Display Currency"
                            }
                            span { class: "text-xs text-muted-foreground",
                                "Listings always show their native price first, with live conversion in this currency or sats."
                            }
                        }
                        select {
                            class: "px-3 py-1.5 rounded-lg border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{payments.display_currency}",
                            onchange: move |evt| {
                                let curr = evt.value();
                                spawn(async move {
                                    settings_store::set_payments_display_currency(curr).await;
                                });
                            },
                            for (code, label) in CURRENCY_OPTIONS {
                                option {
                                    key: "{code}",
                                    value: "{code}",
                                    selected: payments.display_currency.eq_ignore_ascii_case(code),
                                    "{label}"
                                }
                            }
                        }
                    }
                }

                // ── 2. Active Wallets & Payment Rails (Multi-Select!) ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Available Wallets & Payment Rails"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Toggle as many or as few methods as you like. Every enabled wallet appears when zapping or checking out in Marketplace."
                        }
                    }

                    // Cashu Section (Full builds only; Play Store preserves prefs without exposing Cashu UI)
                    {
                        #[cfg(feature = "cashu")]
                        {
                            let direct_on = payments.is_rail_enabled(rail_ids::CASHU_DIRECT);
                            let melt_on = payments.is_rail_enabled(rail_ids::CASHU_LIGHTNING);
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/20 p-4 space-y-3",
                                    div { class: "flex items-center justify-between gap-3",
                                        div { class: "flex items-center gap-2.5",
                                            div { class: "w-9 h-9 rounded-xl bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center",
                                                WalletIcon { class: "w-4.5 h-4.5 text-emerald-600 dark:text-emerald-400" }
                                            }
                                            div {
                                                div { class: "flex items-center gap-2",
                                                    span { class: "text-sm font-semibold text-foreground",
                                                        "Cashu Ecash Wallet"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "{format_sats_exact(cashu_balance_sats)} · {cashu_mint_count} mints"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Built-in private ecash backed by your Unified Funding Key (NUT-13 + NIP-60/61)."
                                                }
                                            }
                                        }
                                        Link {
                                            to: Route::CashuWallet {},
                                            class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                            "Open Wallet"
                                            ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-1",
                                        RailToggleTile {
                                            title: "Direct Cashu / P2PK",
                                            subtitle: "Zero routing fees when merchants or nutzaps accept ecash.",
                                            enabled: direct_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::CASHU_DIRECT, on).await;
                                                });
                                            },
                                        }
                                        RailToggleTile {
                                            title: "Cashu → Lightning (Melt)",
                                            subtitle: "Pay any standard Lightning invoice directly from your Cashu mints.",
                                            enabled: melt_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::CASHU_LIGHTNING, on).await;
                                                });
                                            },
                                        }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "cashu"))]
                        {
                            rsx! {}
                        }
                    }

                    // Scruple Dual-Layer Section (Opt-in; omitted on Play Store)
                    {
                        #[cfg(feature = "scruple")]
                        {
                            let ecash_on = payments.is_rail_enabled(rail_ids::SCRUPLE_ECASH);
                            let onchain_on = payments.is_rail_enabled(rail_ids::SCRUPLE_ONCHAIN);
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/20 p-4 space-y-3",
                                    div { class: "flex items-center justify-between gap-3",
                                        div { class: "flex items-center gap-2.5",
                                            div { class: "w-9 h-9 rounded-xl bg-teal-500/12 border border-teal-500/25 flex items-center justify-center",
                                                ScrupleIcon { class: "w-4.5 h-4.5 text-teal-600 dark:text-teal-400" }
                                            }
                                            div {
                                                div { class: "flex items-center gap-2",
                                                    span { class: "text-sm font-semibold text-foreground",
                                                        "Scruple Wallet (℈ / XSL)"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        "{format_scruple_auto(scruple_total_grains)} · {scruple_fed_count} fed(s)"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Post-quantum SIP-0002 private eCash + SQIsign L1 on-chain wallet powered by your 24-word Funding Key."
                                                }
                                            }
                                        }
                                        Link {
                                            to: Route::ScrupleWallet { tab: None },
                                            class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                            "Open Wallet"
                                            ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-1",
                                        RailToggleTile {
                                            title: "Scruple eCash (SIP-0002)",
                                            subtitle: "Instant private tips (kind:9322) & Marketplace checkout via STARK notes.",
                                            enabled: ecash_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::SCRUPLE_ECASH, on).await;
                                                });
                                            },
                                        }
                                        RailToggleTile {
                                            title: "Scruple On-Chain (L1)",
                                            subtitle: "Self-custodial SQIsign UTXO payments with Ownership-Proven FSS-RBF.",
                                            enabled: onchain_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::SCRUPLE_ONCHAIN, on).await;
                                                });
                                            },
                                        }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "scruple"))]
                        {
                            rsx! {}
                        }
                    }

                    // NWC Lightning Section (All builds)
                    {
                        let nwc_on = payments.is_rail_enabled(rail_ids::NWC);
                        let is_connected = matches!(nwc_status, nwc_store::ConnectionStatus::Connected);
                        rsx! {
                            div { class: "rounded-xl border border-border/80 bg-muted/20 p-4 space-y-3",
                                div { class: "flex items-start justify-between gap-3",
                                    div { class: "flex items-start gap-2.5 min-w-0",
                                        div { class: "w-9 h-9 rounded-xl bg-amber-500/12 border border-amber-500/25 flex items-center justify-center shrink-0",
                                            BoltIcon { class: "w-4.5 h-4.5 text-amber-500" }
                                        }
                                        div { class: "min-w-0",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                span { class: "text-sm font-semibold text-foreground",
                                                    "Nostr Wallet Connect (NIP-47)"
                                                }
                                                if is_connected {
                                                    span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        CheckCircleIcon { class: "w-3 h-3" }
                                                        "{nwc_badge_text}"
                                                    }
                                                } else {
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "Not connected"
                                                    }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground mt-0.5",
                                                "Connect Alby, Coinos, Primal, Mutiny, Zeus, or your own node for one-click Lightning payments."
                                            }
                                        }
                                    }
                                    label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                                        input {
                                            r#type: "checkbox",
                                            class: "sr-only peer",
                                            checked: nwc_on,
                                            disabled: !payments.enabled,
                                            onchange: move |evt| {
                                                let on = evt.checked();
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::NWC, on).await;
                                                });
                                            },
                                        }
                                        div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                    }
                                }

                                div { class: "flex flex-wrap items-center gap-2",
                                    if is_connected {
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition",
                                            onclick: move |_| {
                                                spawn(async move {
                                                    let _ = nwc_store::refresh_balance().await;
                                                });
                                            },
                                            "Refresh Balance"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition",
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
                                            r#type: "button",
                                            class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition",
                                            onclick: move |_| {
                                                nwc_store::disconnect_nwc(false);
                                            },
                                            "Disconnect"
                                        }
                                    } else {
                                        button {
                                            r#type: "button",
                                            class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                            onclick: move |_| show_nwc_modal.set(true),
                                            "Connect NWC Wallet"
                                        }
                                    }
                                }

                                if *show_txs.read() && is_connected {
                                    div { class: "mt-2 rounded-lg border border-border bg-background p-3 space-y-2",
                                        if *loading_txs.read() {
                                            p { class: "text-xs text-muted-foreground", "Loading NWC transactions..." }
                                        } else if let Some(ref err) = *txs_error.read() {
                                            p { class: "text-xs text-destructive", "Could not load transactions: {err}" }
                                        } else if transactions.read().is_empty() {
                                            p { class: "text-xs text-muted-foreground", "No recent transactions." }
                                        } else {
                                            div { class: "max-h-52 overflow-y-auto scrollbar-styled divide-y divide-border/60",
                                                for tx in transactions.read().iter() {
                                                    {
                                                        let is_in = matches!(
                                                            tx.transaction_type,
                                                            Some(nwc::prelude::TransactionType::Incoming)
                                                        );
                                                        let sats = tx.amount / 1000;
                                                        let sign = if is_in { "+" } else { "-" };
                                                        let color = if is_in {
                                                            "text-emerald-600 dark:text-emerald-400"
                                                        } else {
                                                            "text-amber-600 dark:text-amber-400"
                                                        };
                                                        let desc = tx
                                                            .description
                                                            .as_deref()
                                                            .filter(|d| !d.trim().is_empty())
                                                            .unwrap_or(if is_in { "Incoming" } else { "Outgoing" });
                                                        rsx! {
                                                            div {
                                                                key: "{tx.payment_hash}",
                                                                class: "py-2 flex items-center justify-between gap-2 text-xs",
                                                                span { class: "truncate text-foreground", "{desc}" }
                                                                span { class: "font-mono font-semibold shrink-0 {color}",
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
                        }
                    }

                    // WebLN + BYO Lightning QR + NIP-A3 PayTo Grid
                    div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2.5",
                        RailToggleTile {
                            title: "WebLN Extension",
                            subtitle: if has_webln {
                                "Browser WebLN extension detected and ready."
                            } else {
                                "Use a WebLN browser extension whenever available."
                            },
                            enabled: payments.is_rail_enabled(rail_ids::WEBLN),
                            disabled: !payments.enabled,
                            on_toggle: move |on| {
                                spawn(async move {
                                    settings_store::toggle_payment_rail(rail_ids::WEBLN, on).await;
                                });
                            },
                        }
                        RailToggleTile {
                            title: "Bring Your Own Lightning",
                            subtitle: if cfg!(feature = "external_payment_uris") {
                                "QR code, copy invoice, or open installed wallet app."
                            } else {
                                "Scan QR code or copy BOLT11 invoice manually."
                            },
                            enabled: payments.is_rail_enabled(rail_ids::EXTERNAL_QR),
                            disabled: !payments.enabled,
                            on_toggle: move |on| {
                                spawn(async move {
                                    settings_store::toggle_payment_rail(rail_ids::EXTERNAL_QR, on).await;
                                });
                            },
                        }
                        RailToggleTile {
                            title: "Multi-Asset PayTo (NIP-A3)",
                            subtitle: "Display merchants' Lightning, Bitcoin, BIP-353 & multi-currency payto targets.",
                            enabled: payments.is_rail_enabled(rail_ids::NIP_A3_PAYTO),
                            disabled: !payments.enabled,
                            on_toggle: move |on| {
                                spawn(async move {
                                    settings_store::toggle_payment_rail(rail_ids::NIP_A3_PAYTO, on).await;
                                });
                            },
                        }
                    }
                }

                // ── 3. Priority Order & Prompt Mode (Visible whenever ANY rail is active!) ──
                if payments.enabled && !effective_rails.is_empty() {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        div { class: "flex items-start justify-between gap-4",
                            div { class: "space-y-1",
                                h2 { class: "text-base font-semibold text-foreground",
                                    "Preferred Wallet Order & Prompting"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Order which enabled wallet is highlighted first. You can still pick any of your enabled wallets on each purchase or zap."
                                }
                            }
                            label { class: "flex items-center gap-2 text-xs font-medium text-foreground cursor-pointer shrink-0",
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border",
                                    checked: payments.ask_before_paying,
                                    onchange: move |evt| {
                                        let ask = evt.checked();
                                        spawn(async move {
                                            settings_store::set_payments_ask_before_paying(ask).await;
                                        });
                                    },
                                }
                                span { "Always show picker" }
                            }
                        }

                        div { class: "space-y-1.5",
                            for (idx, rail_id) in effective_rails.iter().enumerate() {
                                {
                                    let label = find_rail_spec(rail_id)
                                        .map(|s| s.label)
                                        .unwrap_or(rail_id.as_str());
                                    let total = effective_rails.len();
                                    let id_up = rail_id.clone();
                                    let id_down = rail_id.clone();
                                    rsx! {
                                        div {
                                            key: "{rail_id}",
                                            class: "flex items-center justify-between gap-3 px-3.5 py-2.5 rounded-xl border border-border/70 bg-muted/20",
                                            div { class: "flex items-center gap-2.5 min-w-0",
                                                span { class: "w-5 h-5 rounded-full bg-primary/10 text-primary text-[11px] font-bold flex items-center justify-center shrink-0",
                                                    "{idx + 1}"
                                                }
                                                span { class: "text-sm font-medium text-foreground truncate",
                                                    "{label}"
                                                }
                                            }
                                            div { class: "flex items-center gap-1 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition",
                                                    disabled: idx == 0,
                                                    aria_label: "Move up",
                                                    onclick: move |_| {
                                                        let id = id_up.clone();
                                                        spawn(async move {
                                                            settings_store::move_payment_rail_priority(&id, true).await;
                                                        });
                                                    },
                                                    ChevronUpIcon { class: "w-4 h-4" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition",
                                                    disabled: idx + 1 >= total,
                                                    aria_label: "Move down",
                                                    onclick: move |_| {
                                                        let id = id_down.clone();
                                                        spawn(async move {
                                                            settings_store::move_payment_rail_priority(&id, false).await;
                                                        });
                                                    },
                                                    ChevronDownIcon { class: "w-4 h-4" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // ── 4. Unified 24-Word BIP-39 Funding Key ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "flex items-start justify-between gap-4",
                        div { class: "flex items-start gap-3",
                            div { class: "w-9 h-9 rounded-xl bg-primary/10 border border-primary/20 flex items-center justify-center shrink-0",
                                KeyIcon { class: "w-4.5 h-4.5 text-primary" }
                            }
                            div { class: "space-y-1",
                                div { class: "flex flex-wrap items-center gap-2",
                                    h2 { class: "text-base font-semibold text-foreground",
                                        "Unified 24-Word BIP-39 Funding Key"
                                    }
                                    if is_pq_funds_key {
                                        span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                            ShieldIcon { class: "w-3 h-3" }
                                            "24 words · Post-Quantum Ready"
                                        }
                                    } else if has_funds_key {
                                        span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                            ShieldIcon { class: "w-3 h-3" }
                                            "12 words · Upgrade to 24 Words"
                                        }
                                    } else {
                                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                            "Not set up yet"
                                        }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground leading-relaxed",
                                    "One standard 24-word post-quantum BIP-39 recovery phrase deterministically powers your built-in self-custodial wallets without key collisions. Imported legacy 12-word phrases remain supported."
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "shrink-0 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                            onclick: move |_| {
                                *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                            },
                            if is_pq_funds_key {
                                "Manage Phrase"
                            } else if has_funds_key {
                                "Upgrade / Manage"
                            } else {
                                "Set Up Key"
                            }
                        }
                    }

                    // Active Derived Wallets
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                        {
                            #[cfg(feature = "cashu")]
                            {
                                rsx! {
                                    div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-xs font-semibold text-foreground", "Cashu Ecash & Nutzaps" }
                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "Active" }
                                        }
                                        p { class: "text-[11px] font-mono text-muted-foreground",
                                            "{derivation_paths::CASHU_P2PK_PATH}"
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "cashu"))]
                            {
                                rsx! {}
                            }
                        }
                        {
                            #[cfg(feature = "mostro")]
                            {
                                rsx! {
                                    div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-xs font-semibold text-foreground", "Mostro P2P Trading" }
                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "Active" }
                                        }
                                        p { class: "text-[11px] font-mono text-muted-foreground",
                                            "{derivation_paths::MOSTRO_ACCOUNT_PREFIX}"
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "mostro"))]
                            {
                                rsx! {}
                            }
                        }
                        {
                            #[cfg(feature = "scruple")]
                            {
                                rsx! {
                                    div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-xs font-semibold text-foreground", "Scruple L1 + SIP-0002 eCash (Post-Quantum)" }
                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300", "24 Words" }
                                        }
                                        p { class: "text-[11px] font-mono text-muted-foreground",
                                            "{derivation_paths::SCRUPLE_ONCHAIN_SPEC} · {derivation_paths::SCRUPLE_ECASH_SPEC}"
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "scruple"))]
                            {
                                rsx! {}
                            }
                        }
                    }
                }

                // ── 5. Bitcoin Explorer / Mempool Endpoint ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                    div { class: "flex items-center gap-2",
                        BitcoinIcon { class: "w-4.5 h-4.5 text-orange-500" }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Mempool Explorer Endpoint"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Used for Bitcoin transaction lookups and fee estimates."
                    }
                    div { class: "flex gap-2",
                        input {
                            r#type: "url",
                            class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono",
                            value: "{mempool_input}",
                            oninput: move |evt| {
                                mempool_input.set(evt.value());
                                mempool_saved.set(false);
                            },
                            placeholder: "https://mempool.space/api",
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer",
                            onclick: move |_| {
                                let url = mempool_input.read().trim().to_string();
                                if !url.is_empty() {
                                    spawn(async move {
                                        settings_store::update_mempool_endpoint(url).await;
                                        mempool_saved.set(true);
                                    });
                                }
                            },
                            if *mempool_saved.read() { "Saved" } else { "Save" }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                mempool_input.set(settings_store::default_mempool_endpoint());
                                spawn(async move {
                                    settings_store::reset_mempool_endpoint().await;
                                    mempool_saved.set(true);
                                });
                            },
                            "Reset"
                        }
                    }
                }

                // ── 6. Mostro P2P Exchange portal (feature-gated) ──
                {
                    #[cfg(feature = "mostro")]
                    {
                        rsx! {
                            SettingsNavRow {
                                to: Route::SettingsMostro {},
                                title: "Mostro P2P Exchange Settings".to_string(),
                                subtitle: Some("Manage P2P trade keys, privacy mode, daemon selection, and mnemonic backup".to_string()),
                                icon: Some(rsx! { KeyIcon { class: "w-4 h-4".to_string() } }),
                                tone: SettingsTone::Amber,
                            }
                        }
                    }
                    #[cfg(not(feature = "mostro"))]
                    {
                        rsx! {}
                    }
                }

                // ── 7. Receiving Targets Tip ──
                div { class: "rounded-2xl border border-border/70 bg-muted/20 p-4 flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2.5",
                        GlobeIcon { class: "w-4.5 h-4.5 text-sky-500 shrink-0" }
                        div {
                            span { class: "text-xs font-semibold text-foreground block",
                                "Receiving Payments & Seller Payouts"
                            }
                            span { class: "text-xs text-muted-foreground",
                                "Configure your Lightning address (`lud16`) in Profile Edit, or publish multi-currency NIP-A3 `payto` targets on your profile."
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
}

#[component]
fn RailToggleTile(
    #[props(into)] title: String,
    #[props(into)] subtitle: String,
    enabled: bool,
    disabled: bool,
    on_toggle: EventHandler<bool>,
) -> Element {
    let cls = if enabled && !disabled {
        "rounded-xl border border-primary/45 bg-primary/5 p-3 space-y-1.5 transition"
    } else {
        "rounded-xl border border-border/80 bg-background/70 p-3 space-y-1.5 transition"
    };
    rsx! {
        div { class: "{cls}",
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground", "{title}" }
                label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                    input {
                        r#type: "checkbox",
                        class: "sr-only peer",
                        checked: enabled,
                        disabled: disabled,
                        onchange: move |evt| on_toggle.call(evt.checked()),
                    }
                    div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                }
            }
            p { class: "text-[11px] text-muted-foreground leading-snug", "{subtitle}" }
        }
    }
}
