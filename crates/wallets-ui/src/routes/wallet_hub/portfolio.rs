//! Multi-currency Portfolio Overview (`?asset=all`) for `/wallet`.
//!
//! - Sums fiat strictly across FX-priced balance-bearing assets (`BTC` + `BCH`),
//!   surfacing Scruple (`XSL`) separately as a non-FX `+ X XSL` pill.
//! - Uses frame-0 cached balances (`CACHED_WALLET_BALANCES`) while engines hydrate.
//! - Renders a fixed-height proportional allocation bar, tap-to-cycle hero
//!   readout, Key Health pill, `UnifiedAttentionStrip`, grouped asset cards,
//!   `★ Default` / `Hide empty` toggles, and `UnifiedActivityFeed`.

use dioxus::prelude::*;
#[cfg(feature = "cashu")]
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, format_cashu_amount_short,
};
use nostrblue_protocol::nip99_commerce::{format_market_price_compact, format_sats_exact};
#[cfg(feature = "cashu")]
use nostrblue_protocol::CompactSortExt;

use super::activity::UnifiedActivityFeed;
use super::btc_hub::BitcoinSubWallet;
use super::WalletAssetTab;
use crate::components::icons::{
    AlertTriangleIcon, BchIcon, BitcoinIcon, ChevronRightIcon, PlusIcon, ScrupleIcon, ShieldIcon,
    StarFilledIcon, StarIcon,
};
use crate::components::wallet_shared::{
    active_fiat_currency_reactive, format_bch_fiat_reactive, format_btc_fiat_reactive,
    is_balance_hidden,
};
use crate::services::payments::btc_price;
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::wallet_balance_cache::{CachedWalletBalancesStoreExt, CACHED_WALLET_BALANCES};
use crate::stores::{clink_store, nwc_store, onboarding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeroDisplayMode {
    Fiat,
    Sats,
    Btc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttentionItem {
    key: String,
    message: String,
    target_asset: WalletAssetTab,
    target_sub: Option<BitcoinSubWallet>,
}

#[component]
pub fn PortfolioOverview(
    on_select_asset: EventHandler<(WalletAssetTab, Option<BitcoinSubWallet>)>,
    on_open_add_wallet: EventHandler<()>,
) -> Element {
    let mut hero_mode = use_signal(|| HeroDisplayMode::Fiat);
    let hide_balances = is_balance_hidden();
    let currency = active_fiat_currency_reactive();

    let pay_prefs = SETTINGS.resolve().payments().read().clone();
    let is_last_default = pay_prefs.wallet_hub_default_view == "last";
    let hide_empty = pay_prefs.wallet_hub_hide_empty;

    let cached = CACHED_WALLET_BALANCES.resolve();

    // ── Live + frame-0 cached balances ──
    #[cfg(feature = "spark")]
    let (spark_ready, spark_loading, spark_sats) = {
        use crate::stores::spark::{SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
        let st = SPARK_WALLET.resolve();
        let status = st.status().read().clone();
        let ready = status == SparkWalletStatus::Ready;
        let loading = status == SparkWalletStatus::Loading;
        let sats = if ready {
            *st.balance_sats().read()
        } else {
            cached.spark_sats().read().unwrap_or(0)
        };
        (ready, loading, sats)
    };
    #[cfg(not(feature = "spark"))]
    let (spark_ready, spark_loading, spark_sats) = (false, false, 0u64);

    #[cfg(feature = "cashu")]
    let (cashu_ready, cashu_loading, cashu_sats, cashu_other_units): (
        bool,
        bool,
        u64,
        Vec<(String, u64)>,
    ) = {
        let status = crate::stores::cashu::WALLET_STATUS.read().clone();
        let has_live = matches!(
            status,
            crate::stores::cashu::WalletStatus::Ready
                | crate::stores::cashu::WalletStatus::Recovering
        );
        let loading = matches!(
            status,
            crate::stores::cashu::WalletStatus::Loading
                | crate::stores::cashu::WalletStatus::Recovering
        );
        if has_live {
            let live = crate::stores::cashu_cdk_bridge::WALLET_BALANCES.read();
            let other: Vec<(String, u64)> = live
                .non_sat_units()
                .filter(|b| b.available > 0)
                .map(|b| (b.unit.clone(), b.available))
                .collect();
            (has_live, loading, live.available, other)
        } else {
            let sats = cached.cashu_sats().read().unwrap_or(0);
            let mut other: Vec<(String, u64)> = cached
                .cashu_other_units()
                .read()
                .iter()
                .filter(|(u, amt)| u.as_str() != "sat" && **amt > 0)
                .map(|(u, amt)| (u.clone(), *amt))
                .collect();
            other.sort_compact_by(|a, b| {
                cashu_unit_sort_key(&a.0)
                    .cmp(&cashu_unit_sort_key(&b.0))
                    .then_with(|| a.0.cmp(&b.0))
            });
            (has_live, loading, sats, other)
        }
    };
    #[cfg(not(feature = "cashu"))]
    let (cashu_ready, cashu_loading, cashu_sats, cashu_other_units): (
        bool,
        bool,
        u64,
        Vec<(String, u64)>,
    ) = (false, false, 0u64, Vec::new());

    let nwc_connected = nwc_store::is_connected();
    let nwc_sats = if nwc_connected {
        (*nwc_store::NWC_BALANCE.read())
            .map(|m| m / 1000)
            .or(*cached.nwc_sats().read())
            .unwrap_or(0)
    } else {
        0
    };
    let clink_active = clink_store::active_debit_entry_tracked();

    #[cfg(feature = "btc")]
    let (btc_onchain_ready, btc_onchain_syncing, btc_onchain_sats) = {
        use crate::stores::btc::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};
        let st = BTC_ONCHAIN_WALLET.resolve();
        let ready = *st.initialized().read();
        let syncing = *st.syncing().read();
        let funding_sats = if ready {
            st.funding_confirmed_sats()
                .read()
                .saturating_add(*st.funding_unconfirmed_sats().read())
        } else {
            cached.btc_onchain_funding_sats().read().unwrap_or(0)
        };
        let nipbc_sats = if ready {
            st.nipbc_confirmed_sats()
                .read()
                .saturating_add(*st.nipbc_unconfirmed_sats().read())
        } else {
            cached.btc_onchain_nipbc_sats().read().unwrap_or(0)
        };
        (ready, syncing, funding_sats.saturating_add(nipbc_sats))
    };
    #[cfg(not(feature = "btc"))]
    let (btc_onchain_ready, btc_onchain_syncing, btc_onchain_sats) = (false, false, 0u64);

    let total_btc_sats = spark_sats
        .saturating_add(cashu_sats)
        .saturating_add(nwc_sats)
        .saturating_add(btc_onchain_sats);

    #[cfg(feature = "bch")]
    let (bch_ready, bch_loading, bch_sats) = {
        use crate::stores::bch::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
        let st = BCH_WALLET.resolve();
        let status = st.status().read().clone();
        let ready = status == BchWalletStatus::Ready;
        let loading = status == BchWalletStatus::Loading;
        let sats = if ready {
            *st.spendable_sats().read()
        } else {
            cached.bch_sats().read().unwrap_or(0)
        };
        (ready, loading, sats)
    };
    #[cfg(not(feature = "bch"))]
    let (_bch_ready, bch_loading, bch_sats) = (false, false, 0u64);

    #[cfg(feature = "scruple")]
    let (scruple_ready, scruple_loading, scruple_subseed_active, scruple_ecash, scruple_l1) = {
        use crate::stores::scruple::{ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
        use nostrblue_protocol::scruple_types::ScrupleCompartmentRef;
        let st = SCRUPLE_WALLET.resolve();
        let status = st.status().read().clone();
        let ready = status == ScrupleWalletStatus::Ready;
        let loading = status == ScrupleWalletStatus::Loading;
        let is_root = matches!(*st.active_compartment().read(), ScrupleCompartmentRef::Root);
        let (ec, l1) = if ready && is_root {
            (
                *st.ecash_balance_grains().read(),
                *st.onchain_spendable_grains().read(),
            )
        } else {
            (
                cached.scruple_ecash_grains().read().unwrap_or(0),
                cached.scruple_l1_grains().read().unwrap_or(0),
            )
        };
        (ready, loading, ready && !is_root, ec, l1)
    };
    #[cfg(not(feature = "scruple"))]
    let (scruple_ready, scruple_loading, _scruple_subseed_active, scruple_ecash, scruple_l1) =
        (false, false, false, 0u64, 0u64);
    let total_scruple_grains = scruple_ecash.saturating_add(scruple_l1);
    let any_syncing =
        spark_loading || cashu_loading || btc_onchain_syncing || bch_loading || scruple_loading;

    // ── Strictly FX-priced total (BTC + BCH only) ──
    let btc_fiat_val = btc_price::sats_to_fiat(total_btc_sats, &currency);
    let bch_fiat_val = btc_price::bch_sats_to_fiat(bch_sats, &currency);
    let combined_fiat: Option<f64> = match (btc_fiat_val, bch_fiat_val) {
        (Some(b), Some(c)) => Some(b + c),
        (Some(b), None) => Some(b),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };

    let (btc_pct, bch_pct) = match (btc_fiat_val.unwrap_or(0.0), bch_fiat_val.unwrap_or(0.0)) {
        (b, c) if b + c > 0.0 => {
            let sum = b + c;
            ((b / sum) * 100.0, (c / sum) * 100.0)
        }
        _ => (0.0, 0.0),
    };

    let hero_primary = if hide_balances {
        "••••".to_string()
    } else {
        match *hero_mode.read() {
            HeroDisplayMode::Fiat => combined_fiat
                .map(|v| format_market_price_compact(v, &currency))
                .unwrap_or_else(|| format_sats_exact(total_btc_sats)),
            HeroDisplayMode::Sats => format_sats_exact(total_btc_sats),
            HeroDisplayMode::Btc => format!("{:.8} BTC", total_btc_sats as f64 / 100_000_000.0),
        }
    };

    // ── Key Health Pill ──
    let funds_ready = *onboarding::FUNDS_KEY_READY.read();
    let funds_schema = *onboarding::FUNDS_SCHEMA_VERSION.read();
    let (key_pill_label, key_pill_cls) = if funds_ready && funds_schema >= onboarding::FUNDS_SCHEMA_V3 {
        (
            "24-Word Funding Key",
            "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
        )
    } else if funds_ready {
        (
            "Upgrade to 24 Words",
            "border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300",
        )
    } else {
        (
            "Set Up Funding Key",
            "border-border bg-muted text-muted-foreground",
        )
    };

    // ── Unified Attention Strip (hidden when empty) ──
    let mut alerts: Vec<AttentionItem> = Vec::new();
    #[cfg(feature = "btc")]
    {
        use crate::stores::btc::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};
        let st = BTC_ONCHAIN_WALLET.resolve();
        if st.ambiguous_txid().read().is_some() {
            alerts.push(AttentionItem {
                key: "btc-onchain-ambiguous".to_string(),
                message: "An on-chain Bitcoin broadcast status is ambiguous; open On-Chain BTC to reconcile spend locks.".to_string(),
                target_asset: WalletAssetTab::Bitcoin,
                target_sub: Some(BitcoinSubWallet::OnChain),
            });
        }
    }
    #[cfg(feature = "spark")]
    {
        use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};
        let st = SPARK_WALLET.resolve();
        let unclaimed = st.unclaimed_deposits().read().len();
        if unclaimed > 0 {
            alerts.push(AttentionItem {
                key: "spark-unclaimed".to_string(),
                message: format!("Spark has {unclaimed} unclaimed L1 deposit(s) ready to claim."),
                target_asset: WalletAssetTab::Bitcoin,
                target_sub: Some(BitcoinSubWallet::Spark),
            });
        }
        if let Some(ref err) = *st.last_sync_error().read() {
            alerts.push(AttentionItem {
                key: "spark-sync-err".to_string(),
                message: format!("Spark sync warning: {err}"),
                target_asset: WalletAssetTab::Bitcoin,
                target_sub: Some(BitcoinSubWallet::Spark),
            });
        }
    }
    #[cfg(feature = "bch")]
    {
        use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
        let st = BCH_WALLET.resolve();
        if !st.dsproofs().read().is_empty() {
            alerts.push(AttentionItem {
                key: "bch-dsproof".to_string(),
                message: "Bitcoin Cash double-spend alert detected on an unconfirmed transaction."
                    .to_string(),
                target_asset: WalletAssetTab::Bch,
                target_sub: None,
            });
        }
        let stranded = st.stranded_receipts().read().len();
        if stranded > 0 {
            alerts.push(AttentionItem {
                key: "bch-stranded".to_string(),
                message: format!("{stranded} Bitcoin Cash tip receipt(s) pending relay retry."),
                target_asset: WalletAssetTab::Bch,
                target_sub: None,
            });
        }
    }
    #[cfg(feature = "scruple")]
    {
        use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
        use nostrblue_protocol::scruple_types::ScrupleCompartmentRef;
        let st = SCRUPLE_WALLET.resolve();
        if matches!(*st.active_compartment().read(), ScrupleCompartmentRef::Root) {
            if !st.l1_dsproofs().read().is_empty() {
                alerts.push(AttentionItem {
                    key: "scruple-dsproof".to_string(),
                    message: "Scruple L1 double-spend proof detected on an incoming transaction."
                        .to_string(),
                    target_asset: WalletAssetTab::Scruple,
                    target_sub: None,
                });
            }
            let unsent = st.unsent_tips().read().len();
            if unsent > 0 {
                alerts.push(AttentionItem {
                    key: "scruple-unsent".to_string(),
                    message: format!("{unsent} Scruple tip(s) waiting to finish delivery."),
                    target_asset: WalletAssetTab::Scruple,
                    target_sub: None,
                });
            }
        }
    }

    rsx! {
        div { class: "space-y-5",
            // ── Portfolio Hero Card ──
            section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-4 shadow-xs",
                div { class: "flex flex-wrap items-start justify-between gap-3",
                    div { class: "space-y-1.5 min-w-0",
                        div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground",
                            span { {tr("wallets.total_balance")} }
                            if any_syncing {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 text-primary text-[10px] font-semibold",
                                    "Syncing…"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "Tap to cycle Fiat / Sats / BTC",
                            class: "text-start group cursor-pointer focus:outline-hidden",
                            onclick: move |_| {
                                let next = match *hero_mode.peek() {
                                    HeroDisplayMode::Fiat => HeroDisplayMode::Sats,
                                    HeroDisplayMode::Sats => HeroDisplayMode::Btc,
                                    HeroDisplayMode::Btc => HeroDisplayMode::Fiat,
                                };
                                hero_mode.set(next);
                            },
                            div { class: "text-3xl sm:text-4xl font-bold tracking-tight text-foreground font-mono tabular-nums group-hover:text-primary transition-colors",
                                "{hero_primary}"
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                            if !hide_balances {
                                span { class: "font-mono tabular-nums",
                                    "{format_sats_exact(total_btc_sats)} BTC"
                                }
                                {
                                    #[cfg(feature = "scruple")]
                                    {
                                        if total_scruple_grains > 0 {
                                            rsx! {
                                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 font-mono text-[11px] font-semibold tabular-nums",
                                                    "+ {nostrblue_protocol::scruple_tips::format_xsl_number(total_scruple_grains)} XSL"
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(feature = "scruple"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                {
                                    #[cfg(feature = "cashu")]
                                    {
                                        rsx! {
                                            for (u, amt) in cashu_other_units.iter() {
                                                span {
                                                    key: "hero-cashu-unit-{u}",
                                                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-700 dark:text-blue-300 font-mono text-[11px] font-semibold tabular-nums",
                                                    "+ {format_cashu_amount(*amt, u)}"
                                                }
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            } else {
                                span { class: "font-mono", "Balances masked" }
                            }
                        }
                    }

                    Link {
                        to: crate::route_paths::settings_payments(),
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-[11px] font-semibold transition hover:opacity-90 shrink-0 {key_pill_cls}",
                        ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                        "{key_pill_label}"
                    }
                }

                // Fixed-height proportional allocation bar (prevents layout jitter)
                div { class: "h-2.5 w-full rounded-full bg-muted overflow-hidden flex",
                    if btc_pct > 0.0 {
                        div {
                            class: "h-full bg-orange-500 transition-all",
                            style: "width: {btc_pct:.2}%",
                            title: format!("{} {:.0}%", tr("wallets.bitcoin"), btc_pct),
                        }
                    }
                    if bch_pct > 0.0 {
                        div {
                            class: "h-full bg-emerald-500 transition-all",
                            style: "width: {bch_pct:.2}%",
                            title: format!("{} {:.0}%", tr("nav.bch_wallet"), bch_pct),
                        }
                    }
                }

                // Hub preference toggles & quick Add Wallet
                div { class: "flex flex-wrap items-center justify-between gap-2 pt-1 text-xs",
                    div { class: "flex flex-wrap items-center gap-2",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            title: "Choose whether /wallet opens on Portfolio Overview or your last-viewed currency",
                            onclick: move |_| {
                                let next = if is_last_default {
                                    "portfolio".to_string()
                                } else {
                                    "last".to_string()
                                };
                                spawn(async move {
                                    settings_store::set_wallet_hub_default_view(next).await;
                                });
                            },
                            if is_last_default {
                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                "Remembers last currency"
                            } else {
                                StarIcon { class: "w-3.5 h-3.5".to_string() }
                                {format!("Default: {}", tr("wallets.overview"))}
                            }
                        }

                        button {
                            r#type: "button",
                            class: if hide_empty {
                                "px-2.5 py-1 rounded-full border border-primary/40 bg-primary/10 text-primary font-medium transition cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let next = !hide_empty;
                                spawn(async move {
                                    settings_store::set_wallet_hub_hide_empty(next).await;
                                });
                            },
                            if hide_empty { "Hiding empty" } else { "Hide empty" }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3 py-1 rounded-full bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| on_open_add_wallet.call(()),
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        {tr("wallets.add_wallet")}
                    }
                }
            }

            // ── Unified Attention Strip (rendered only when actionable alerts exist) ──
            if !alerts.is_empty() {
                div { class: "space-y-2",
                    for alert in alerts {
                        {
                            let t_asset = alert.target_asset;
                            let t_sub = alert.target_sub;
                            rsx! {
                                button {
                                    key: "{alert.key}",
                                    r#type: "button",
                                    class: "w-full rounded-xl border border-amber-500/35 bg-amber-500/10 hover:bg-amber-500/15 px-3.5 py-2.5 flex items-center justify-between gap-2 text-start text-xs text-amber-800 dark:text-amber-200 transition cursor-pointer",
                                    onclick: move |_| on_select_asset.call((t_asset, t_sub)),
                                    div { class: "flex items-center gap-2 min-w-0",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 text-amber-500".to_string() }
                                        span { class: "truncate", "{alert.message}" }
                                    }
                                    ChevronRightIcon { class: "w-4 h-4 shrink-0".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            // ── Grouped Currency Cards ──
            section { class: "space-y-3",
                h2 { class: "text-sm font-bold tracking-tight text-foreground", "Your Currencies" }

                // Bitcoin Grouped Card (On-Chain + Spark + Cashu + NWC + CLINK)
                if !hide_empty
                    || total_btc_sats > 0
                    || !cashu_other_units.is_empty()
                    || btc_onchain_ready
                    || btc_onchain_syncing
                    || spark_ready
                    || spark_loading
                    || cashu_ready
                    || cashu_loading
                    || nwc_connected
                    || clink_active.is_some()
                {
                    div { class: "rounded-2xl border border-border bg-card overflow-hidden shadow-xs",
                        button {
                            r#type: "button",
                            class: "w-full p-4 flex items-center justify-between gap-3 text-start hover:bg-accent/40 transition cursor-pointer",
                            onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview))),
                            div { class: "flex items-center gap-3 min-w-0",
                                div { class: "w-10 h-10 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                    BitcoinIcon { class: "w-5 h-5".to_string() }
                                }
                                div { class: "min-w-0",
                                    div { class: "text-sm font-bold text-foreground", {format!("{} (BTC)", tr("wallets.bitcoin"))} }
                                    div { class: "text-xs text-muted-foreground",
                                        if cfg!(feature = "btc") {
                                            "On-Chain · Spark · Cashu · NWC · CLINK"
                                        } else {
                                            "Spark · Cashu · NWC · CLINK"
                                        }
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2 shrink-0",
                                div { class: "text-end",
                                    div { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                                        if hide_balances { "••••" } else { "{format_sats_exact(total_btc_sats)}" }
                                    }
                                    if !hide_balances
                                        && let Some(fiat) = format_btc_fiat_reactive(total_btc_sats)
                                    {
                                        div { class: "text-xs text-muted-foreground tabular-nums", "≈ {fiat}" }
                                    }
                                }
                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            }
                        }

                        // Compact BTC sub-provider rows
                        div { class: "border-t border-border/60 bg-muted/20 divide-y divide-border/50 text-xs",
                                {
                                    #[cfg(feature = "btc")]
                                    {
                                        if !hide_empty
                                            || btc_onchain_sats > 0
                                            || btc_onchain_ready
                                            || btc_onchain_syncing
                                        {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full px-4 py-2 flex items-center justify-between hover:bg-accent/40 transition cursor-pointer",
                                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain))),
                                                    span { class: "text-muted-foreground", {format!("↳ {} (SegWit + NIP-BC)", tr("wallets.onchain"))} }
                                                    span { class: "font-mono font-medium tabular-nums text-foreground",
                                                        if hide_balances {
                                                            "••••"
                                                        } else if btc_onchain_syncing && btc_onchain_sats == 0 {
                                                            "Syncing…"
                                                        } else {
                                                            "{format_sats_exact(btc_onchain_sats)}"
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(feature = "btc"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                {
                                    #[cfg(feature = "spark")]
                                    {
                                        if !hide_empty || spark_sats > 0 || spark_ready || spark_loading {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full px-4 py-2 flex items-center justify-between hover:bg-accent/40 transition cursor-pointer",
                                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark))),
                                                    span { class: "text-muted-foreground", {format!("↳ {}", tr("nav.spark_wallet"))} }
                                                    span { class: "font-mono font-medium tabular-nums text-foreground",
                                                        if hide_balances {
                                                            "••••"
                                                        } else if spark_loading && spark_sats == 0 {
                                                            "Syncing…"
                                                        } else {
                                                            "{format_sats_exact(spark_sats)}"
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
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
                                        if !hide_empty
                                            || cashu_sats > 0
                                            || !cashu_other_units.is_empty()
                                            || cashu_ready
                                            || cashu_loading
                                        {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full px-4 py-2 flex items-center justify-between gap-2 hover:bg-accent/40 transition cursor-pointer",
                                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu))),
                                                    span { class: "text-muted-foreground shrink-0", {format!("↳ {} eCash", tr("nav.cashu"))} }
                                                    div { class: "flex flex-wrap items-center justify-end gap-1.5 font-mono font-medium tabular-nums text-foreground",
                                                        if hide_balances {
                                                            span { "••••" }
                                                        } else if cashu_loading
                                                            && cashu_sats == 0
                                                            && cashu_other_units.is_empty()
                                                        {
                                                            span { "Syncing…" }
                                                        } else if cashu_sats == 0 && !cashu_other_units.is_empty() {
                                                            if let Some((first_u, first_amt)) = cashu_other_units.first() {
                                                                span { "{format_cashu_amount(*first_amt, first_u)}" }
                                                            }
                                                            for (u, amt) in cashu_other_units.iter().skip(1) {
                                                                span {
                                                                    key: "row-cashu-unit-{u}",
                                                                    class: "px-1.5 py-0.5 rounded-full bg-blue-500/12 text-blue-700 dark:text-blue-300 text-[10px] font-semibold",
                                                                    "+ {format_cashu_amount_short(*amt, u)}"
                                                                }
                                                            }
                                                        } else {
                                                            span { "{format_sats_exact(cashu_sats)}" }
                                                            for (u, amt) in cashu_other_units.iter() {
                                                                span {
                                                                    key: "row-cashu-unit-{u}",
                                                                    class: "px-1.5 py-0.5 rounded-full bg-blue-500/12 text-blue-700 dark:text-blue-300 text-[10px] font-semibold",
                                                                    "+ {format_cashu_amount_short(*amt, u)}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            if !hide_empty || nwc_connected {
                                button {
                                    r#type: "button",
                                    class: "w-full px-4 py-2 flex items-center justify-between hover:bg-accent/40 transition cursor-pointer",
                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc))),
                                    span { class: "text-muted-foreground", "↳ NWC (NIP-47)" }
                                    span { class: "font-mono font-medium tabular-nums text-foreground",
                                        if !nwc_connected {
                                            "Not connected"
                                        } else if hide_balances {
                                            "••••"
                                        } else {
                                            "{format_sats_exact(nwc_sats)}"
                                        }
                                    }
                                }
                            }
                            if let Some(ref debit) = clink_active {
                                button {
                                    r#type: "button",
                                    class: "w-full px-4 py-2 flex items-center justify-between hover:bg-accent/40 transition cursor-pointer",
                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink))),
                                    span { class: "text-muted-foreground", "↳ CLINK Debit ({debit.alias})" }
                                    span { class: "text-[11px] font-medium text-amber-600 dark:text-amber-400",
                                        "Spend-only · Remote balance"
                                    }
                                }
                            }
                        }
                    }
                }

                // Bitcoin Cash Card
                {
                    #[cfg(feature = "bch")]
                    {
                        if !hide_empty || bch_sats > 0 || bch_ready {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer shadow-xs",
                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Bch, None)),
                                    div { class: "flex items-center gap-3 min-w-0",
                                        div { class: "w-10 h-10 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                                            BchIcon { class: "w-5 h-5".to_string() }
                                        }
                                        div { class: "min-w-0",
                                            div { class: "text-sm font-bold text-foreground", {format!("{} (BCH)", tr("nav.bch_wallet"))} }
                                            div { class: "text-xs text-muted-foreground",
                                                if bch_loading {
                                                    "Syncing with Fulcrum…"
                                                } else if bch_ready {
                                                    "Self-custodial L1 · Fulcrum"
                                                } else {
                                                    "Opt-in L1 wallet"
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2 shrink-0",
                                        div { class: "text-end",
                                            div { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                                                if hide_balances {
                                                    "••••"
                                                } else {
                                                    "{nostrblue_protocol::bch_tips::format_bch_number(bch_sats)} BCH"
                                                }
                                            }
                                            if !hide_balances
                                                && let Some(fiat) = format_bch_fiat_reactive(bch_sats)
                                            {
                                                div { class: "text-xs text-muted-foreground tabular-nums", "≈ {fiat}" }
                                            }
                                        }
                                        ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    #[cfg(not(feature = "bch"))]
                    {
                        rsx! {}
                    }
                }

                // Scruple Card
                {
                    #[cfg(feature = "scruple")]
                    {
                        if !hide_empty || total_scruple_grains > 0 || scruple_ready {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer shadow-xs",
                                    onclick: move |_| on_select_asset.call((WalletAssetTab::Scruple, None)),
                                    div { class: "flex items-center gap-3 min-w-0",
                                        div { class: "w-10 h-10 rounded-full bg-teal-500/12 text-teal-600 dark:text-teal-400 flex items-center justify-center shrink-0",
                                            ScrupleIcon { class: "w-5 h-5".to_string() }
                                        }
                                        div { class: "min-w-0",
                                            div { class: "text-sm font-bold text-foreground", {format!("{} (XSL)", tr("nav.scruple_wallet"))} }
                                            div { class: "text-xs text-muted-foreground",
                                                if scruple_loading {
                                                    "Syncing post-quantum wallet…"
                                                } else if scruple_subseed_active {
                                                    "Root balance (sub-seed active)"
                                                } else if scruple_ready {
                                                    "Post-quantum eCash + L1"
                                                } else {
                                                    "Opt-in post-quantum wallet"
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2 shrink-0",
                                        div { class: "text-end",
                                            div { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                                                if hide_balances {
                                                    "••••"
                                                } else {
                                                    "{nostrblue_protocol::scruple_tips::format_xsl_number(total_scruple_grains)} XSL"
                                                }
                                            }
                                            div { class: "text-[11px] text-muted-foreground", "No fiat FX" }
                                        }
                                        ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    #[cfg(not(feature = "scruple"))]
                    {
                        rsx! {}
                    }
                }
            }

            // ── Cross-Asset Unified Activity ──
            UnifiedActivityFeed {}
        }
    }
}
