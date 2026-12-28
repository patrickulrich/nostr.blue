//! Dedicated Payments & Wallets Settings Portal (`/settings/payments`).
//!
//! Asset-First architecture:
//! - Turn payments completely ON or OFF (opt-in freedom)
//! - Organize providers under their settlement currency (**Bitcoin** `BTC / sats`
//!   and opt-in **Scruple** `XSL / ℈`), enabling any combination simultaneously
//! - Reorder spend priority strictly within each currency without hidden-rail glitches
//! - Manage cross-asset options (`NIP-A3 PayTo`, always-show-picker, secondary display currency)
//! - Manage the Unified 24-Word BIP-39 Funding Key (omitted on `playstore` where
//!   all Funding-Key-derived wallets are compiled out) and Mempool Explorer endpoint.

use std::collections::HashMap;

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
use crate::components::icons::ExternalLinkIcon;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
use crate::components::icons::{KeyIcon, ShieldIcon};
#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
#[cfg(feature = "cashu")]
use crate::components::icons::WalletIcon;
use crate::components::icons::{
    BitcoinIcon, BoltIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon, GlobeIcon,
};
#[cfg(feature = "mostro")]
use crate::components::SettingsNavRow;
use crate::components::{NwcSetupModal, SettingsStatusPill, SettingsTone};
#[cfg(feature = "web")]
use crate::platform::lightning;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
use crate::routes::Route;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
use crate::stores::onboarding;
use crate::stores::{nwc_store, settings_store};
use dioxus::prelude::*;
#[cfg(feature = "bch")]
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
#[cfg(feature = "scruple")]
use nostrblue_protocol::scruple_tips::format_scruple_auto;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
use nostrblue_protocol::wallet_keys::derivation_paths;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids, PaymentAssetKind};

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
    // Remember previously enabled providers per asset within this session so
    // toggling an entire currency off and back on restores the user's exact setup.
    let mut asset_rail_memory = use_signal(HashMap::<PaymentAssetKind, Vec<String>>::new);

    #[cfg(feature = "bch")]
    let mut bch_publish_busy = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_publish_status = use_signal(|| Option::<Result<String, String>>::None);
    #[cfg(feature = "scruple")]
    let mut scruple_publish_busy = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_publish_status = use_signal(|| Option::<Result<String, String>>::None);
    #[cfg(feature = "spark")]
    let mut spark_publish_busy = use_signal(|| false);
    #[cfg(feature = "spark")]
    let mut spark_publish_status = use_signal(|| Option::<Result<String, String>>::None);

    let settings = settings_store::SETTINGS.read().clone();
    let payments = settings.payments.clone();
    let nwc_status = nwc_store::NWC_STATUS.read().clone();
    let nwc_balance = *nwc_store::NWC_BALANCE.read();
    #[cfg(feature = "web")]
    let has_webln = lightning::webln_available();

    #[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
    let (has_funds_key, is_pq_funds_key) = {
        let _fk_modal_tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
        let funds_word_count = onboarding::funds_mnemonic_word_count();
        (funds_word_count.is_some(), funds_word_count == Some(24))
    };

    #[cfg(feature = "cashu")]
    let cashu_balance_sats = crate::services::payments::coordinator::total_cashu_balance_sats();
    #[cfg(feature = "cashu")]
    let cashu_mint_count = crate::stores::cashu::get_mints().len();
    #[cfg(feature = "spark")]
    let (spark_status, spark_balance_sats, spark_ln_addr, spark_key_source, spark_published_lud16) = {
        use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};
        let store = SPARK_WALLET.resolve();
        let st = store.status().read().clone();
        let bal = *store.balance_sats().read();
        let ln = store
            .lightning_address()
            .read()
            .as_ref()
            .map(|a| a.lightning_address.clone());
        let src = *store.key_source().read();
        let pub_lud16 = store.prefs().read().last_published_lud16.clone();
        (st, bal, ln, src, pub_lud16)
    };
    #[cfg(feature = "spark")]
    let spark_fiat_text = crate::services::payments::btc_price::sats_to_fiat(
        spark_balance_sats,
        &payments.display_currency,
    )
    .map(|v| {
        nostrblue_protocol::nip99_commerce::format_market_price_compact(
            v,
            &payments.display_currency,
        )
    });
    #[cfg(feature = "scruple")]
    let (scruple_total_grains, scruple_fed_count, scruple_l1_addr, scruple_has_10022, scruple_published_l1) = {
        use crate::stores::scruple::SCRUPLE_WALLET;
        let store = SCRUPLE_WALLET.resolve();
        let snapshot = store.read();
        let pub_l1 = crate::stores::scruple::get_own_nipa3_scruple_address_tracked()
            .or_else(|| snapshot.prefs.last_published_l1_payto_address.clone());
        (
            snapshot.total_balance_grains(),
            snapshot.federations.len(),
            snapshot.current_l1_address.clone(),
            snapshot.my_tip_config.is_some(),
            pub_l1,
        )
    };
    #[cfg(feature = "bch")]
    let (bch_spendable_sats, bch_utxo_count, bch_receive_addr, bch_published_addr) = {
        use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
        let store = BCH_WALLET.resolve();
        let spendable = *store.spendable_sats().read();
        let utxos = *store.utxo_count().read();
        let recv = store.current_receive_address().read().clone();
        let pub_addr = store
            .published_tip_address()
            .read()
            .clone()
            .or_else(|| store.prefs().read().last_published_address.clone())
            .or_else(|| {
                crate::stores::auth_store::get_pubkey().and_then(|pk| {
                    crate::stores::bch::get_recipient_info_tracked(&pk)
                        .and_then(|info| info.primary_address().map(str::to_string))
                })
            });
        (spendable, utxos, recv, pub_addr)
    };
    #[cfg(feature = "bch")]
    let bch_fiat_text = crate::services::payments::btc_price::bch_sats_to_fiat(
        bch_spendable_sats,
        &payments.display_currency,
    )
    .map(|v| {
        nostrblue_protocol::nip99_commerce::format_market_price_compact(
            v,
            &payments.display_currency,
        )
    });

    let effective_rails = payments.effective_ordered_rails(&settings);
    let btc_rails = payments.effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);
    let btc_enabled = payments.is_asset_enabled(PaymentAssetKind::BtcSats, &settings);
    let scruple_rails =
        payments.effective_ordered_rails_for_asset(PaymentAssetKind::ScrupleGrains, &settings);
    #[cfg(feature = "scruple")]
    let scruple_enabled = payments.is_asset_enabled(PaymentAssetKind::ScrupleGrains, &settings);
    let bch_rails = payments.effective_ordered_rails_for_asset(PaymentAssetKind::BchSats, &settings);
    #[cfg(feature = "bch")]
    let bch_enabled = payments.is_asset_enabled(PaymentAssetKind::BchSats, &settings);

    let is_effective_rail = |id: &str| effective_rails.iter().any(|r| r == id);

    let active_asset_tickers: Vec<&'static str> = {
        let mut t = Vec::new();
        if !btc_rails.is_empty() {
            t.push("BTC");
        }
        if !scruple_rails.is_empty() {
            t.push("XSL");
        }
        if !bch_rails.is_empty() {
            t.push("BCH");
        }
        t
    };
    let total_active_providers = btc_rails.len() + scruple_rails.len() + bch_rails.len();
    let wallets_badge_text = if !payments.enabled {
        "Off".to_string()
    } else if active_asset_tickers.is_empty() {
        "0 providers active".to_string()
    } else if active_asset_tickers.len() == 1 {
        format!("{} · {} active", active_asset_tickers[0], total_active_providers)
    } else {
        format!(
            "{} · {} providers",
            active_asset_tickers.join(" + "),
            total_active_providers
        )
    };
    let nwc_badge_text = nwc_balance
        .map(|bal_msats| format_sats_exact(bal_msats / 1000))
        .unwrap_or_else(|| "Connected".to_string());

    let page_subtitle = if cfg!(all(feature = "scruple", feature = "bch")) {
        "Bitcoin, Bitcoin Cash & Scruple providers, priority order, display currency, and funding key"
    } else if cfg!(feature = "bch") {
        "Bitcoin & Bitcoin Cash providers, priority order, display currency, and funding key"
    } else if cfg!(feature = "scruple") {
        "Bitcoin & Scruple providers, priority order, display currency, and funding key"
    } else if cfg!(any(feature = "cashu", feature = "spark")) {
        "Bitcoin providers (Spark Lightning, Cashu, NWC, QR), priority order, currency, and funding key"
    } else {
        "Bitcoin providers (NWC, QR invoices), priority order, and display currency"
    };

    let btc_rails_for_toggle = btc_rails.clone();
    #[cfg(feature = "scruple")]
    let scruple_rails_for_toggle = scruple_rails.clone();
    #[cfg(feature = "bch")]
    let bch_rails_for_toggle = bch_rails.clone();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Payments,
            page_title: "Payments & Wallets".to_string(),
            page_subtitle: Some(page_subtitle.to_string()),
            header_right: Some(rsx! {
                SettingsStatusPill {
                    label: wallets_badge_text.clone(),
                    tone: if payments.enabled && total_active_providers > 0 {
                        SettingsTone::Amber
                    } else {
                        SettingsTone::Neutral
                    },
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
                                "Turn payments on to select your currencies and connect any combination of providers side-by-side, or turn payments off completely."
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

                // ── 2. Asset-First Currencies & Payment Providers ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-5",
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Currencies & Payment Providers"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Enable a currency, then choose how you want to interact with it. Every enabled provider appears when zapping or checking out."
                        }
                    }

                    // ── Asset Container A: Bitcoin (BTC / sats) ──
                    div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-4",
                        div { class: "flex items-start justify-between gap-3",
                            div { class: "flex items-start gap-2.5 min-w-0",
                                div { class: "w-10 h-10 rounded-xl bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                    BitcoinIcon { class: "w-5 h-5 text-orange-500" }
                                }
                                div { class: "min-w-0",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        h3 { class: "text-sm font-bold text-foreground",
                                            "Bitcoin"
                                        }
                                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                            "BTC · sats"
                                        }
                                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                            if !payments.enabled || btc_rails.is_empty() {
                                                "Off"
                                            } else if btc_rails.len() == 1 {
                                                "1 provider"
                                            } else {
                                                "{btc_rails.len()} providers"
                                            }
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground mt-0.5",
                                        "Send zaps, pay Lightning invoices, and shop on Marketplace using any combination of Bitcoin providers."
                                    }
                                }
                            }
                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                input {
                                    r#type: "checkbox",
                                    class: "sr-only peer",
                                    checked: payments.enabled && btc_enabled,
                                    disabled: !payments.enabled,
                                    onchange: move |evt| {
                                        let next = evt.checked();
                                        if !next {
                                            asset_rail_memory
                                                .write()
                                                .insert(PaymentAssetKind::BtcSats, btc_rails_for_toggle.clone());
                                            spawn(async move {
                                                settings_store::toggle_payment_asset(
                                                    PaymentAssetKind::BtcSats,
                                                    false,
                                                    None,
                                                )
                                                .await;
                                            });
                                        } else {
                                            let saved = asset_rail_memory
                                                .peek()
                                                .get(&PaymentAssetKind::BtcSats)
                                                .cloned();
                                            spawn(async move {
                                                settings_store::toggle_payment_asset(
                                                    PaymentAssetKind::BtcSats,
                                                    true,
                                                    saved,
                                                )
                                                .await;
                                            });
                                        }
                                    },
                                }
                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                            }
                        }

                        // Nested Bitcoin providers
                        div { class: "space-y-3",
                            // 0. Spark Bitcoin Lightning (Full / FOSS builds only)
                            {
                                #[cfg(feature = "spark")]
                                {
                                    use crate::stores::spark::{SparkKeySource, SparkWalletStatus};
                                    let spark_on = is_effective_rail(rail_ids::SPARK);
                                    let spark_ready = spark_status == SparkWalletStatus::Ready;
                                    let spark_badge = match &spark_status {
                                        SparkWalletStatus::Ready => match &spark_fiat_text {
                                            Some(fiat) => format!("{} · ≈ {fiat}", format_sats_exact(spark_balance_sats)),
                                            None => format_sats_exact(spark_balance_sats),
                                        },
                                        SparkWalletStatus::Loading => "Connecting…".to_string(),
                                        SparkWalletStatus::NeedsKey => "Needs Key".to_string(),
                                        SparkWalletStatus::NeedsApiKey => "Needs API Key".to_string(),
                                        SparkWalletStatus::Error(_) => "Error".to_string(),
                                        SparkWalletStatus::Uninitialized => "Standby".to_string(),
                                    };
                                    let key_source_label = match spark_key_source {
                                        SparkKeySource::UnifiedFundingKey => "24-Word Funding Key",
                                        SparkKeySource::StandaloneImported => "Imported Spark Key",
                                    };
                                    let ln_addr_for_pub = spark_ln_addr.clone();
                                    let is_lud16_synced = spark_ln_addr.is_some()
                                        && spark_published_lud16.as_deref() == spark_ln_addr.as_deref();
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex items-start justify-between gap-3",
                                                div { class: "flex items-start gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                                        BoltIcon { class: "w-4 h-4 text-orange-500" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "Spark Bitcoin Lightning"
                                                            }
                                                            span {
                                                                class: if spark_ready {
                                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300"
                                                                } else {
                                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground"
                                                                },
                                                                "{spark_badge}"
                                                            }
                                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                                                "{key_source_label}"
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                                            "Self-custodial Bitcoin L2 & Lightning wallet with hosted Lightning Addresses and zero-fee Spark transfers."
                                                        }
                                                    }
                                                }
                                                label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "sr-only peer",
                                                        checked: spark_on,
                                                        disabled: !payments.enabled,
                                                        onchange: move |evt| {
                                                            let on = evt.checked();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_rail(rail_ids::SPARK, on).await;
                                                            });
                                                        },
                                                    }
                                                    div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                                }
                                            }

                                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                                div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                                    if let Some(ref addr) = spark_ln_addr {
                                                        span { class: "text-xs font-mono text-foreground bg-muted/40 border border-border/70 px-2.5 py-1 rounded-lg truncate max-w-full",
                                                            "{addr}"
                                                        }
                                                        if is_lud16_synced {
                                                            span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                CheckCircleIcon { class: "w-3 h-3" }
                                                                "Nostr Profile Synced"
                                                            }
                                                        } else {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *spark_publish_busy.read(),
                                                                class: "px-2.5 py-1 rounded-lg text-xs font-medium bg-orange-600 hover:bg-orange-700 text-white disabled:opacity-50 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    let Some(target_addr) = ln_addr_for_pub.clone() else {
                                                                        return;
                                                                    };
                                                                    spark_publish_busy.set(true);
                                                                    spark_publish_status.set(None);
                                                                    spawn(async move {
                                                                        let res = crate::stores::spark::publish_lightning_address_to_nostr(&target_addr).await;
                                                                        spark_publish_status.set(Some(res));
                                                                        spark_publish_busy.set(false);
                                                                    });
                                                                },
                                                                if *spark_publish_busy.read() {
                                                                    "Publishing…"
                                                                } else {
                                                                    "Publish to Nostr Profile"
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        span { class: "text-xs text-muted-foreground",
                                                            "Open Spark Wallet to initialize or claim a Lightning Address."
                                                        }
                                                    }
                                                }

                                                Link {
                                                    to: Route::WalletHub {
                                                        asset: Some("btc".to_string()),
                                                        wallet: Some("spark".to_string()),
                                                        tab: None,
                                                        uri: None,
                                                    },
                                                    class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                    "Open Spark"
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }

                                            if let Some(ref res) = *spark_publish_status.read() {
                                                match res {
                                                    Ok(addr) => rsx! {
                                                        p { class: "text-xs text-emerald-600 dark:text-emerald-400",
                                                            "Published {addr} to Nostr profile (kind:0 lud16 + NIP-A3)."
                                                        }
                                                    },
                                                    Err(err) => rsx! {
                                                        p { class: "text-xs text-destructive break-words", "{err}" }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "spark"))]
                                {
                                    rsx! {}
                                }
                            }

                            // 1. Cashu eCash (Full / FOSS builds only)
                            {
                                #[cfg(feature = "cashu")]
                                {
                                    let direct_on = is_effective_rail(rail_ids::CASHU_DIRECT);
                                    let melt_on = is_effective_rail(rail_ids::CASHU_LIGHTNING);
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex items-center justify-between gap-3",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                        WalletIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "Cashu eCash"
                                                            }
                                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                "{format_sats_exact(cashu_balance_sats)} · {cashu_mint_count} mints"
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground",
                                                            "Built-in private Bitcoin ecash backed by your 24-word Funding Key (NUT-13 + NIP-60/61)."
                                                        }
                                                    }
                                                }
                                                Link {
                                                    to: Route::WalletHub {
                                                        asset: Some("btc".to_string()),
                                                        wallet: Some("cashu".to_string()),
                                                        tab: None,
                                                        uri: None,
                                                    },
                                                    class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                    "Open Cashu"
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }

                                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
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

                            // 2. Nostr Wallet Connect (NIP-47)
                            {
                                let nwc_on = is_effective_rail(rail_ids::NWC);
                                let is_connected = matches!(nwc_status, nwc_store::ConnectionStatus::Connected);
                                rsx! {
                                    div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                        div { class: "flex items-start justify-between gap-3",
                                            div { class: "flex items-start gap-2.5 min-w-0",
                                                div { class: "w-8 h-8 rounded-lg bg-amber-500/12 border border-amber-500/25 flex items-center justify-center shrink-0",
                                                    BoltIcon { class: "w-4 h-4 text-amber-500" }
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
                                                        "Connect Alby, Coinos, Primal, Mutiny, Zeus, or your own Lightning node."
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
                                                div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }

                                        div { class: "flex flex-wrap items-center gap-2",
                                            if is_connected {
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| {
                                                        spawn(async move {
                                                            let _ = nwc_store::refresh_balance().await;
                                                        });
                                                    },
                                                    "Refresh Balance"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer",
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
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        nwc_store::disconnect_nwc(false);
                                                    },
                                                    "Disconnect"
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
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

                            // 2b. CLINK Debits (`ndebit1…`, FOSS builds only)
                            {
                                #[cfg(any(
                                    feature = "cashu",
                                    feature = "scruple",
                                    feature = "bch",
                                    feature = "spark"
                                ))]
                                {
                                    let clink_on = is_effective_rail(rail_ids::CLINK_DEBIT);
                                    let active_clink = crate::stores::clink_store::active_debit_entry_tracked();
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex flex-wrap items-center justify-between gap-3",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                                        BoltIcon { class: "w-4 h-4 text-orange-500" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "CLINK Debits (ndebit1…)"
                                                            }
                                                            if let Some(ref entry) = active_clink {
                                                                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                                                    "{entry.alias} · Spend-only"
                                                                }
                                                            } else {
                                                                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                                    "Not connected"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground",
                                                            "Spend-only remote Lightning debit wallet with recurring budgets & CLINK Offers."
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 shrink-0",
                                                    Link {
                                                        to: Route::WalletHub {
                                                            asset: Some("btc".to_string()),
                                                            wallet: Some("clink".to_string()),
                                                            tab: None,
                                                            uri: None,
                                                        },
                                                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                        "Manage in Wallet"
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                    }
                                                }
                                            }
                                            RailToggleTile {
                                                title: "Use CLINK Debit for Zaps & Checkout",
                                                subtitle: "Allow your active ndebit1… connection as an instant Bitcoin Lightning rail.",
                                                enabled: clink_on,
                                                disabled: !payments.enabled,
                                                on_toggle: move |on| {
                                                    spawn(async move {
                                                        settings_store::toggle_payment_rail(rail_ids::CLINK_DEBIT, on).await;
                                                    });
                                                },
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(any(
                                    feature = "cashu",
                                    feature = "scruple",
                                    feature = "bch",
                                    feature = "spark"
                                )))]
                                {
                                    rsx! {}
                                }
                            }

                            // 3. WebLN (web builds only) + External Wallet (QR / Copy)
                            div {
                                class: if cfg!(feature = "web") {
                                    "grid grid-cols-1 sm:grid-cols-2 gap-2.5"
                                } else {
                                    "grid grid-cols-1 gap-2.5"
                                },
                                {
                                    #[cfg(feature = "web")]
                                    {
                                        rsx! {
                                            RailToggleTile {
                                                title: "WebLN Browser Extension",
                                                subtitle: if has_webln {
                                                    "Browser WebLN extension detected and ready."
                                                } else {
                                                    "Pay Lightning invoices via an installed WebLN browser extension."
                                                },
                                                enabled: is_effective_rail(rail_ids::WEBLN),
                                                disabled: !payments.enabled,
                                                on_toggle: move |on| {
                                                    spawn(async move {
                                                        settings_store::toggle_payment_rail(rail_ids::WEBLN, on).await;
                                                    });
                                                },
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "web"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                RailToggleTile {
                                    title: "External Wallet (QR / Copy)",
                                    subtitle: if cfg!(feature = "external_payment_uris") {
                                        "Scan a QR code, copy a BOLT11 invoice, or hand off to an installed wallet app."
                                    } else {
                                        "Scan a QR code or copy a BOLT11 invoice manually."
                                    },
                                    enabled: is_effective_rail(rail_ids::EXTERNAL_QR),
                                    disabled: !payments.enabled,
                                    on_toggle: move |on| {
                                        spawn(async move {
                                            settings_store::toggle_payment_rail(rail_ids::EXTERNAL_QR, on).await;
                                        });
                                    },
                                }
                            }

                            // 4. Per-Asset Bitcoin Provider Priority
                            if payments.enabled && btc_rails.len() >= 2 {
                                RailPriorityList {
                                    title: "Bitcoin Provider Priority",
                                    subtitle: "First ready Bitcoin provider is pre-selected for zaps and Marketplace checkout.",
                                    rails: btc_rails.clone(),
                                }
                            }
                        }
                    }

                    // ── Asset Container B: Scruple (XSL / ℈) (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "scruple")]
                        {
                            let ecash_on = is_effective_rail(rail_ids::SCRUPLE_ECASH);
                            let onchain_on = is_effective_rail(rail_ids::SCRUPLE_ONCHAIN);
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-3.5",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-10 h-10 rounded-xl bg-teal-500/12 border border-teal-500/25 flex items-center justify-center shrink-0",
                                                ScrupleIcon { class: "w-5 h-5 text-teal-600 dark:text-teal-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    h3 { class: "text-sm font-bold text-foreground",
                                                        "Scruple"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        "XSL · ℈"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "{format_scruple_auto(scruple_total_grains)} · {scruple_fed_count} fed(s)"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground mt-0.5",
                                                    "Opt-in post-quantum currency with SIP-0002 private eCash and SQIsign L1 on-chain, powered by your 24-word Funding Key."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2.5 shrink-0",
                                            Link {
                                                to: Route::WalletHub {
                                                    asset: Some("xsl".to_string()),
                                                    wallet: None,
                                                    tab: None,
                                                    uri: None,
                                                },
                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                "Open Scruple"
                                                ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                            }
                                            label { class: "relative inline-flex items-center cursor-pointer",
                                                input {
                                                    r#type: "checkbox",
                                                    class: "sr-only peer",
                                                    checked: payments.enabled && scruple_enabled,
                                                    disabled: !payments.enabled,
                                                    onchange: move |evt| {
                                                        let next = evt.checked();
                                                        if !next {
                                                            asset_rail_memory
                                                                .write()
                                                                .insert(PaymentAssetKind::ScrupleGrains, scruple_rails_for_toggle.clone());
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::ScrupleGrains,
                                                                    false,
                                                                    None,
                                                                )
                                                                .await;
                                                            });
                                                        } else {
                                                            let saved = asset_rail_memory
                                                                .peek()
                                                                .get(&PaymentAssetKind::ScrupleGrains)
                                                                .cloned();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::ScrupleGrains,
                                                                    true,
                                                                    saved,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    },
                                                }
                                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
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

                                    if payments.enabled && scruple_rails.len() >= 2 {
                                        RailPriorityList {
                                            title: "Scruple Provider Priority",
                                            subtitle: "First ready Scruple provider is pre-selected for tips and checkout.",
                                            rails: scruple_rails.clone(),
                                        }
                                    }

                                    // Profile Scruple Tip Readiness Bar (NIP-A3 kind:10133 + kind:10022)
                                    {
                                        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
                                        let scruple_synced = scruple_published_l1.is_some()
                                            && (scruple_has_10022 || scruple_fed_count == 0);
                                        let l1_for_pub = scruple_l1_addr.clone();
                                        let has_feds = scruple_fed_count > 0;
                                        rsx! {
                                            div { class: "rounded-xl border border-border/70 bg-background/70 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-1.5",
                                                        span { class: "text-xs font-semibold text-foreground",
                                                            "Profile Scruple Tip Readiness"
                                                        }
                                                        if scruple_synced {
                                                            span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                "Synced"
                                                            }
                                                        } else {
                                                            span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                                "Not published"
                                                            }
                                                        }
                                                    }
                                                    if let Some(ref pub_l1) = scruple_published_l1 {
                                                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                            "{pub_l1}"
                                                        }
                                                    } else {
                                                        p { class: "text-[11px] text-muted-foreground",
                                                            "Publish your Scruple L1 address via NIP-A3 (kind:10133) and instant eCash tip config (kind:10022)."
                                                        }
                                                    }
                                                }
                                                if has_signer {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *scruple_publish_busy.read() || (l1_for_pub.is_none() && !has_feds),
                                                        class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-teal-500/35 bg-teal-500/10 text-teal-700 dark:text-teal-300 hover:bg-teal-500/20 disabled:opacity-50 transition cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let pub_l1 = l1_for_pub.is_some();
                                                            let pub_ecash = has_feds;
                                                            if !pub_l1 && !pub_ecash {
                                                                scruple_publish_status.set(Some(Err(
                                                                    "Open Wallet → Scruple first to initialize your wallet.".to_string(),
                                                                )));
                                                                return;
                                                            }
                                                            scruple_publish_busy.set(true);
                                                            scruple_publish_status.set(None);
                                                            spawn(async move {
                                                                match crate::stores::scruple::publish_my_scruple_profile(pub_l1, pub_ecash, None).await {
                                                                    Ok(res) => {
                                                                        let mut parts = Vec::new();
                                                                        if res.l1_nipa3_address.is_some() {
                                                                            parts.push("NIP-A3 L1 (kind:10133)");
                                                                        }
                                                                        if res.ecash_10022_mints.is_some() {
                                                                            parts.push("eCash Tips (kind:10022)");
                                                                        }
                                                                        scruple_publish_status.set(Some(Ok(format!(
                                                                            "Published {} to Nostr profile.",
                                                                            parts.join(" + ")
                                                                        ))));
                                                                    }
                                                                    Err(e) => scruple_publish_status.set(Some(Err(e))),
                                                                }
                                                                scruple_publish_busy.set(false);
                                                            });
                                                        },
                                                        if *scruple_publish_busy.read() {
                                                            "Publishing..."
                                                        } else if scruple_synced {
                                                            "Re-sync Profile"
                                                        } else {
                                                            "Publish Scruple Profile"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref res) = *scruple_publish_status.read() {
                                                match res {
                                                    Ok(msg) => rsx! {
                                                        p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                                            "{msg}"
                                                        }
                                                    },
                                                    Err(err) => rsx! {
                                                        p { class: "text-[11px] text-destructive",
                                                            "{err}"
                                                        }
                                                    },
                                                }
                                            }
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

                    // ── Asset Container C: Bitcoin Cash (BCH / sats) (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "bch")]
                        {
                            let bch_onchain_on = is_effective_rail(rail_ids::BCH_ONCHAIN);
                            let recv_for_publish = bch_receive_addr.clone();
                            let published_for_view = bch_published_addr.clone();
                            let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
                            let balance_badge = if let Some(ref fiat) = bch_fiat_text {
                                format!(
                                    "{} ({}) · {} UTXO(s)",
                                    format_bch_auto(bch_spendable_sats),
                                    fiat,
                                    bch_utxo_count
                                )
                            } else {
                                format!(
                                    "{} · {} UTXO(s)",
                                    format_bch_auto(bch_spendable_sats),
                                    bch_utxo_count
                                )
                            };
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-3.5",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-10 h-10 rounded-xl bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                BchIcon { class: "w-5 h-5 text-emerald-600 dark:text-emerald-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    h3 { class: "text-sm font-bold text-foreground",
                                                        "Bitcoin Cash"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "BCH · sats"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "{balance_badge}"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground mt-0.5",
                                                    "Opt-in self-custodial BIP-44 L1 Bitcoin Cash wallet for sub-cent Nostr tips (NBIP-05) and Marketplace checkout."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2.5 shrink-0",
                                            Link {
                                                to: Route::WalletHub {
                                                    asset: Some("bch".to_string()),
                                                    wallet: None,
                                                    tab: None,
                                                    uri: None,
                                                },
                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                "Open BCH Wallet"
                                                ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                            }
                                            label { class: "relative inline-flex items-center cursor-pointer",
                                                input {
                                                    r#type: "checkbox",
                                                    class: "sr-only peer",
                                                    checked: payments.enabled && bch_enabled,
                                                    disabled: !payments.enabled,
                                                    onchange: move |evt| {
                                                        let next = evt.checked();
                                                        if !next {
                                                            asset_rail_memory
                                                                .write()
                                                                .insert(PaymentAssetKind::BchSats, bch_rails_for_toggle.clone());
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::BchSats,
                                                                    false,
                                                                    None,
                                                                )
                                                                .await;
                                                            });
                                                        } else {
                                                            let saved = asset_rail_memory
                                                                .peek()
                                                                .get(&PaymentAssetKind::BchSats)
                                                                .cloned();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::BchSats,
                                                                    true,
                                                                    saved,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    },
                                                }
                                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 gap-2.5",
                                        RailToggleTile {
                                            title: "Bitcoin Cash On-Chain (L1)",
                                            subtitle: "Self-custodial BIP-44 P2PKH wallet powered by your Funding Key with 0-conf DSProof & SPV verification.",
                                            enabled: bch_onchain_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::BCH_ONCHAIN, on).await;
                                                });
                                            },
                                        }
                                    }

                                    // Profile BCH Tip Readiness Bar
                                    div { class: "rounded-xl border border-border/70 bg-background/70 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5",
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-xs font-semibold text-foreground",
                                                    "Profile BCH Tip Readiness"
                                                }
                                                if published_for_view.is_some() {
                                                    span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "Synced"
                                                    }
                                                } else {
                                                    span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                        "Not published"
                                                    }
                                                }
                                            }
                                            if let Some(ref pub_addr) = published_for_view {
                                                p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                    "{pub_addr}"
                                                }
                                            } else {
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Publish your CashAddr to NIP-A3 (kind:10133) + legacy kind:30078 & kind:0 so anyone can tip you in BCH."
                                                }
                                            }
                                        }
                                        if has_signer {
                                            button {
                                                r#type: "button",
                                                disabled: *bch_publish_busy.read(),
                                                class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 disabled:opacity-50 transition cursor-pointer shrink-0",
                                                onclick: move |_| {
                                                    let addr_opt = recv_for_publish.clone().or_else(|| {
                                                        onboarding::load_funds_mnemonic().and_then(|phrase| {
                                                            nostrblue_protocol::bch_types::derive_first_receive_address(
                                                                &phrase,
                                                                nostrblue_protocol::bch_types::BchNetwork::Mainnet,
                                                            )
                                                            .ok()
                                                        })
                                                    });
                                                    let Some(addr) = addr_opt else {
                                                        bch_publish_status.set(Some(Err(
                                                            "Set up your Funding Key or open Wallet → Bitcoin Cash first to derive a receive address.".to_string(),
                                                        )));
                                                        return;
                                                    };
                                                    bch_publish_busy.set(true);
                                                    bch_publish_status.set(None);
                                                    spawn(async move {
                                                        let res = crate::stores::bch::publish_my_bch_address(&addr, None).await;
                                                        bch_publish_status.set(Some(res));
                                                        bch_publish_busy.set(false);
                                                    });
                                                },
                                                if *bch_publish_busy.read() {
                                                    "Publishing..."
                                                } else if published_for_view.is_some() {
                                                    "Re-sync Address"
                                                } else {
                                                    "Publish BCH Address"
                                                }
                                            }
                                        }
                                    }
                                    if let Some(ref res) = *bch_publish_status.read() {
                                        match res {
                                            Ok(published) => rsx! {
                                                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                    "Published {published}"
                                                }
                                            },
                                            Err(err) => rsx! {
                                                p { class: "text-[11px] text-destructive",
                                                    "{err}"
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "bch"))]
                        {
                            rsx! {}
                        }
                    }
                }

                // ── 3. Cross-Asset & Checkout Options ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Cross-Asset & Checkout Options"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Controls that apply across currencies during zaps and Marketplace checkout."
                        }
                    }

                    RailToggleTile {
                        title: "Multi-Asset Payment Targets (NIP-A3 PayTo)",
                        subtitle: "Display merchants' published Lightning, Bitcoin, Bitcoin Cash, Scruple, BIP-353 & multi-currency payto targets.",
                        enabled: is_effective_rail(rail_ids::NIP_A3_PAYTO),
                        disabled: !payments.enabled,
                        on_toggle: move |on| {
                            spawn(async move {
                                settings_store::toggle_payment_rail(rail_ids::NIP_A3_PAYTO, on).await;
                            });
                        },
                    }

                    div { class: "flex items-center justify-between gap-4 pt-1",
                        div {
                            span { class: "text-sm font-medium text-foreground block",
                                "Always show payment picker before paying"
                            }
                            span { class: "text-xs text-muted-foreground",
                                "Display all enabled providers for the transaction's currency instead of silently firing your top provider."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: payments.ask_before_paying,
                                disabled: !payments.enabled,
                                onchange: move |evt| {
                                    let ask = evt.checked();
                                    spawn(async move {
                                        settings_store::set_payments_ask_before_paying(ask).await;
                                    });
                                },
                            }
                            div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                        }
                    }
                }

                // ── 4. Unified 24-Word BIP-39 Funding Key (omitted on playstore) ──
                {
                    #[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))]
                    {
                        rsx! {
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
                                        class: "shrink-0 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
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
                                        #[cfg(feature = "spark")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Spark Bitcoin Lightning (L2 + LN)" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300", "12 / 24 Words" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::SPARK_BIP32_PATH}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "spark"))]
                                        {
                                            rsx! {}
                                        }
                                    }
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
                                    {
                                        #[cfg(feature = "bch")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Bitcoin Cash (BIP-44)" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "12 / 24 Words" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::BCH_BIP44_PATH}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "bch"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                    #[cfg(not(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark")))]
                    {
                        rsx! {}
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
                                if cfg!(feature = "spark") {
                                    "Claim and publish a hosted Spark Lightning Address in /wallet, set a custom `lud16` in Profile Edit, or publish multi-currency NIP-A3 `payto` targets on your profile."
                                } else {
                                    "Configure your Lightning address (`lud16`) in Profile Edit, or publish multi-currency NIP-A3 `payto` targets on your profile."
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
}

#[component]
fn RailPriorityList(
    #[props(into)] title: String,
    #[props(into)] subtitle: String,
    rails: Vec<String>,
) -> Element {
    let total = rails.len();
    rsx! {
        div { class: "pt-3 border-t border-border/60 space-y-2",
            div {
                span { class: "text-xs font-semibold text-foreground block", "{title}" }
                span { class: "text-[11px] text-muted-foreground", "{subtitle}" }
            }
            div { class: "space-y-1.5",
                for (idx, rail_id) in rails.iter().enumerate() {
                    {
                        let label = find_rail_spec(rail_id)
                            .map(|s| s.label)
                            .unwrap_or(rail_id.as_str());
                        let id_up = rail_id.clone();
                        let id_down = rail_id.clone();
                        rsx! {
                            div {
                                key: "{rail_id}",
                                class: "flex items-center justify-between gap-3 px-3 py-2 rounded-lg border border-border/70 bg-card/85",
                                div { class: "flex items-center gap-2.5 min-w-0",
                                    span { class: "w-5 h-5 rounded-full bg-primary/10 text-primary text-[11px] font-bold flex items-center justify-center shrink-0 tabular-nums",
                                        "{idx + 1}"
                                    }
                                    span { class: "text-xs font-medium text-foreground truncate",
                                        "{label}"
                                    }
                                }
                                div { class: "flex items-center gap-1 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition cursor-pointer",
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
                                        class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition cursor-pointer",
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
