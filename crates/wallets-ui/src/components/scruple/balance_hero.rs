//! Dual-Pocket Balance Hero, Quick Actions, and Priority Contextual Banners for `/scruplewallet`.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_uri::explorer_tx_url;
use nostrblue_protocol::scruple_types::{FederationStatus, MAINNET_COINBASE_MATURITY};

use super::{
    federation_display_name, format_scruple_alt, format_scruple_unit, truncate_mid,
    ScruplePrefillAction,
};
use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, CheckCircleIcon, DownloadIcon, ExternalLinkIcon,
    QrCodeIcon, ScrupleIcon, SendIcon, ShieldIcon, XIcon,
};
use crate::stores::scruple::{
    self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::ui::i18n::tr;

#[component]
pub fn ScrupleBalanceHero(
    on_select_spending: EventHandler<()>,
    on_select_saving: EventHandler<()>,
    on_select_settings: EventHandler<()>,
    on_open_qr_scanner: EventHandler<()>,
    on_prefill: EventHandler<ScruplePrefillAction>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let ecash_unspent = *store.ecash_balance_grains().read();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let l1_immature = *store.onchain_immature_grains().read();
    let l1_frozen = *store.onchain_frozen_grains().read();
    let chain_height = *store.l1_chain_height().read();
    let proving = *store.proving_in_progress().read();
    let proving_detail = store.proving_detail().read().clone();
    let active_op = store.active_operation().read().clone();
    let cors_warning = store.cors_warning().read().clone();
    let last_error = store.last_error().read().clone();
    let dsproofs = store.l1_dsproofs().read().clone();
    let feds = store.federations().read().clone();
    let unsent_tips = store.unsent_tips().read().clone();
    let restore_report = store.restore_report().read().clone();
    let utxos = store.l1_utxos().read().clone();
    let active_compartment = store.active_compartment().read().clone();

    let hide_balances = crate::components::wallet_shared::is_balance_hidden();
    let in_flight = store.read().in_flight_funded_grains();
    let total_grains = store.read().total_balance_grains();

    // Find any federation needing attention (soft-cap exceeded, retired notes, migrating/sunset).
    let soft_cap_over = feds
        .iter()
        .find(|f| f.soft_balance_cap_grains > 0 && f.unspent_grains > f.soft_balance_cap_grains)
        .cloned();
    let migrating_fed = feds
        .iter()
        .find(|f| f.retired_tree_note_count > 0 || f.status == FederationStatus::Migrating)
        .cloned();

    // Highest coinbase maturity progress among immature UTXOs (for "x/24" chip).
    let max_immature_confs = utxos
        .iter()
        .filter(|u| u.is_coinbase && u.outpoint.height > 0)
        .map(|u| {
            if chain_height >= u.outpoint.height {
                chain_height.saturating_sub(u.outpoint.height).saturating_add(1)
            } else {
                0
            }
        })
        .filter(|&c| c < MAINNET_COINBASE_MATURITY)
        .max();

    let toggle_unit = move |_| {
        let next = match SCRUPLE_WALLET.resolve().prefs().peek().display_unit {
            ScrupleDisplayUnit::Xsl => ScrupleDisplayUnit::Grains,
            ScrupleDisplayUnit::Grains => ScrupleDisplayUnit::Xsl,
        };
        scruple::update_scruple_prefs(move |p| p.display_unit = next);
    };

    rsx! {
        div { class: "space-y-3",
            // ── Primary Dual-Pocket Hero Card ──
            div { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5",
                div { class: "flex flex-wrap items-start justify-between gap-3",
                    div { class: "space-y-1",
                        div { class: "flex items-center gap-2 text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            ScrupleIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400".to_string() }
                            span { "Total Scruple Balance" }
                        }
                        button {
                            r#type: "button",
                            title: "Click to toggle between XSL and grains",
                            class: "text-left group cursor-pointer focus:outline-hidden",
                            onclick: toggle_unit,
                            div { class: "text-3xl sm:text-4xl font-bold tracking-tight text-foreground font-mono tabular-nums group-hover:text-teal-600 dark:group-hover:text-teal-400 transition-colors",
                                if hide_balances { "••••" } else { "{format_scruple_unit(total_grains, unit)}" }
                            }
                            p { class: "text-xs font-mono text-muted-foreground tabular-nums",
                                if hide_balances { "Balance hidden" } else { "{format_scruple_alt(total_grains, unit)}" }
                            }
                        }
                    }

                    // Independent status chips (never hide each other)
                    div { class: "flex flex-wrap items-center gap-1.5",
                        if active_compartment.is_sub_seed() {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-mono font-semibold border border-amber-500/40 bg-amber-500/15 text-amber-800 dark:text-amber-200",
                                "{active_compartment.short_label()}"
                            }
                        }
                        if chain_height > 0 {
                            span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium border border-border bg-muted/40 text-muted-foreground tabular-nums",
                                ShieldIcon { class: "w-3 h-3 text-teal-500".to_string() }
                                "Block #{chain_height}"
                            }
                        }
                        if in_flight > 0 {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-mono font-medium bg-sky-500/12 text-sky-700 dark:text-sky-300 tabular-nums",
                                "{format_scruple_unit(in_flight, unit)} confirming"
                            }
                        }
                        if l1_immature > 0 {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-mono font-medium bg-amber-500/12 text-amber-700 dark:text-amber-300 tabular-nums",
                                if let Some(confs) = max_immature_confs {
                                    "{format_scruple_unit(l1_immature, unit)} immature ({confs}/{MAINNET_COINBASE_MATURITY})"
                                } else {
                                    "{format_scruple_unit(l1_immature, unit)} immature"
                                }
                            }
                        }
                        if l1_frozen > 0 {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-mono font-medium bg-muted text-muted-foreground tabular-nums",
                                "{format_scruple_unit(l1_frozen, unit)} frozen"
                            }
                        }
                    }
                }

                // Two clickable pockets: Spending (Instant eCash) & Saving (Self-Custodial L1)
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                    button {
                        r#type: "button",
                        class: "text-left rounded-xl border border-teal-500/25 bg-teal-500/[0.06] hover:bg-teal-500/[0.11] p-4 space-y-1 transition cursor-pointer",
                        onclick: move |_| on_select_spending.call(()),
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-teal-700 dark:text-teal-300",
                                "Spending · Instant eCash"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "{feds.len()} mint(s)"
                            }
                        }
                        div { class: "text-xl font-bold font-mono text-foreground tabular-nums",
                            if hide_balances { "••••" } else { "{format_scruple_unit(ecash_unspent, unit)}" }
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Private tips, bearer tokens & instant checkout"
                        }
                    }

                    button {
                        r#type: "button",
                        class: "text-left rounded-xl border border-border bg-muted/25 hover:bg-muted/45 p-4 space-y-1 transition cursor-pointer",
                        onclick: move |_| on_select_saving.call(()),
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Saving · Self-Custodial L1"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Your keys"
                            }
                        }
                        div { class: "text-xl font-bold font-mono text-foreground tabular-nums",
                            if hide_balances { "••••" } else { "{format_scruple_unit(l1_spendable, unit)}" }
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "SQIsign post-quantum HD coins · FSS-RBF"
                        }
                    }
                }

                // 4 Primary Quick Actions
                div { class: "grid grid-cols-4 gap-2",
                    button {
                        r#type: "button",
                        class: "flex items-center justify-center gap-1.5 py-2.5 px-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| on_prefill.call(ScruplePrefillAction::OpenSpendingSend),
                        SendIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { {tr("wallets.send")} }
                    }
                    button {
                        r#type: "button",
                        class: "flex items-center justify-center gap-1.5 py-2.5 px-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| on_prefill.call(ScruplePrefillAction::OpenSpendingReceive),
                        DownloadIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { {tr("wallets.receive")} }
                    }
                    button {
                        r#type: "button",
                        class: "flex items-center justify-center gap-1.5 py-2.5 px-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| on_prefill.call(ScruplePrefillAction::OpenMoveDeposit),
                        ArrowsExchangeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "Move" }
                    }
                    button {
                        r#type: "button",
                        class: "flex items-center justify-center gap-1.5 py-2.5 px-2 rounded-xl border border-teal-500/35 bg-teal-500/10 hover:bg-teal-500/18 text-teal-700 dark:text-teal-300 text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| on_open_qr_scanner.call(()),
                        QrCodeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "Scan QR" }
                    }
                }

                // Active STARK proving / background operation progress indicator
                if proving || active_op.is_some() {
                    div { class: "flex items-center gap-2.5 px-3.5 py-2.5 rounded-xl border border-teal-500/30 bg-teal-500/10 text-xs text-teal-800 dark:text-teal-200",
                        div { class: "w-3.5 h-3.5 rounded-full border-2 border-teal-500 border-t-transparent animate-spin shrink-0" }
                        span { class: "font-medium",
                            if proving {
                                "{proving_detail.as_deref().unwrap_or(\"Generating post-quantum STARK proof (usually ~1–3s)…\")}"
                            } else {
                                "{active_op.as_deref().unwrap_or(\"Working…\")}"
                            }
                        }
                    }
                }
            }

            // ── Priority 1: Wallet-Scoped 0-Conf Double-Spend Fraud Proof Alert ──
            if !dsproofs.is_empty() {
                div { class: "rounded-xl border border-destructive/50 bg-destructive/10 p-4 flex items-start gap-3",
                    AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-1.5 text-xs min-w-0 flex-1",
                        p { class: "font-semibold text-destructive",
                            "Double-Spend Proof Alert ({dsproofs.len()} affecting your wallet)"
                        }
                        for dsp in dsproofs.iter().take(3) {
                            {
                                let tx_url = explorer_tx_url(&dsp.original_txid);
                                rsx! {
                                    div {
                                        key: "{dsp.original_txid}",
                                        class: "flex flex-wrap items-center gap-2 font-mono text-[11px] text-foreground/90",
                                        span {
                                            "Tx {truncate_mid(&dsp.original_txid, 10, 8)} conflicts on {dsp.outpoint.height}:{dsp.outpoint.tx_index}:{dsp.outpoint.out_index}"
                                        }
                                        a {
                                            href: "{tx_url}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-0.5 text-primary hover:underline",
                                            "Explorer"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Priority 2: B12 Stranded Unsent Tips Recovery Banner ──
            if !unsent_tips.is_empty() {
                div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-4 flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0 text-xs",
                        AlertTriangleIcon { class: "w-4.5 h-4.5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-1",
                            p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                "{unsent_tips.len()} tip(s) minted locally but not yet published to Nostr"
                            }
                            p { class: "text-muted-foreground",
                                "Your eCash token was preserved safely before signing/publishing failed. Retry delivery in Settings → Nostr Tips."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold shrink-0 cursor-pointer",
                        onclick: move |_| on_select_settings.call(()),
                        "Recover"
                    }
                }
            }

            // ── Priority 3: Retired Tree / Migrating Federation Warning ──
            if let Some(ref mf) = migrating_fed {
                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3.5 flex flex-wrap items-center justify-between gap-3 text-xs",
                    div { class: "flex items-center gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                        span { class: "text-foreground",
                            "{federation_display_name(mf)} has {mf.retired_tree_note_count} note(s) on a retired tree — upgrade to the active tree before sunset."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 shrink-0 cursor-pointer",
                        onclick: move |_| on_select_settings.call(()),
                        "Upgrade Notes"
                    }
                }
            }

            // ── Priority 4: Soft-Balance Cap Excess Nudge (1-click prefilled Withdraw) ──
            if let Some(ref over) = soft_cap_over {
                {
                    let excess = over.unspent_grains.saturating_sub(over.soft_balance_cap_grains);
                    let fed_id = over.federation_id.clone();
                    let fed_name = federation_display_name(over);
                    rsx! {
                        div { class: "rounded-xl border border-teal-500/35 bg-teal-500/10 p-3.5 flex flex-wrap items-center justify-between gap-3 text-xs",
                            div { class: "min-w-0",
                                p { class: "font-semibold text-foreground",
                                    "Spending balance on {fed_name} is above your {format_scruple_unit(over.soft_balance_cap_grains, unit)} safety limit"
                                }
                                p { class: "text-muted-foreground",
                                    "Move {format_scruple_unit(excess, unit)} to self-custodial Saving (L1) so you hold the keys."
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold shrink-0 cursor-pointer",
                                onclick: move |_| {
                                    on_prefill.call(ScruplePrefillAction::OpenMoveWithdraw {
                                        fed_id: Some(fed_id.clone()),
                                        amount_grains: Some(excess),
                                    });
                                },
                                "Move Excess to Saving"
                            }
                        }
                    }
                }
            }

            // ── Priority 5: Post-Restore Summary Banner ──
            if let Some(ref rep) = restore_report {
                div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-3.5 flex items-start justify-between gap-3 text-xs",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        CheckCircleIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-0.5",
                            p { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                "Wallet Restore Complete"
                            }
                            p { class: "text-muted-foreground tabular-nums",
                                "Scanned {rep.mints_scanned} mint(s): restored {rep.ecash_notes_restored} eCash note(s) ({format_scruple_unit(rep.ecash_grains_restored, unit)}), found {rep.l1_utxos_found} L1 coin(s), claimed {rep.tips_recovered} tip(s)."
                            }
                            if !rep.mints_failed.is_empty() {
                                p { class: "text-amber-700 dark:text-amber-300",
                                    "{rep.mints_failed.len()} mint(s) unreachable during restore."
                                }
                            }
                            if !rep.warnings.is_empty() {
                                div { class: "pt-1 space-y-0.5 text-[11px] text-amber-700 dark:text-amber-300",
                                    for w in rep.warnings.iter().take(4) {
                                        p { "• {w}" }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss restore summary",
                        class: "p-1 rounded-lg hover:bg-accent text-muted-foreground shrink-0 cursor-pointer",
                        onclick: move |_| scruple::clear_restore_report(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            // ── Priority 6: Web WASM CORS Guidance / Transient Error Banner ──
            if let Some(ref cors_msg) = cors_warning {
                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        AlertTriangleIcon { class: "w-4.5 h-4.5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-1.5 text-xs min-w-0",
                            p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                "Browser CORS Blocked Federation / Electrum Request"
                            }
                            p { class: "text-muted-foreground break-words", "{cors_msg}" }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Configure a Global or Per-Federation HTTPS CORS proxy below (Web WASM only), ask the federation operator to add Access-Control-Allow-Origin headers on their reverse proxy, or use the Desktop / Android FOSS app which connects directly without browser CORS restrictions."
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center px-2.5 py-1 rounded-lg bg-amber-500/20 hover:bg-amber-500/30 text-amber-900 dark:text-amber-100 font-medium transition cursor-pointer",
                                onclick: move |_| on_select_settings.call(()),
                                "Configure CORS Proxy & Retry in Settings →"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss CORS warning",
                        class: "p-1 rounded-lg hover:bg-accent text-muted-foreground shrink-0 cursor-pointer",
                        onclick: move |_| scruple::clear_error_banners(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            } else if let Some(ref err_msg) = last_error {
                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0 text-xs",
                        AlertTriangleIcon { class: "w-4 h-4 text-destructive shrink-0 mt-0.5".to_string() }
                        p { class: "text-destructive break-words", "{err_msg}" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss error",
                        class: "p-1 rounded-lg hover:bg-accent text-muted-foreground shrink-0 cursor-pointer",
                        onclick: move |_| scruple::clear_error_banners(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
        }
    }
}
