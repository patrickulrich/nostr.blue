//! Step 3 of `/welcome`: Asset-First Currencies, Payment Providers & Unified
//! 24-Word Funding Key setup.

use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::{
    any_rail_requires_funding_key, asset_for_rail, rail_ids, PaymentAssetKind,
};

#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
use crate::components::icons::{ArrowLeftIcon, BitcoinIcon, GlobeIcon};
use crate::stores::onboarding;
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::{self, PaymentPreferences};
use crate::utils::zeroize_string::ZeroizeString;

use super::funds_phrase_card::FundsPhraseCard;
use super::state::{funding_key_targets_label, WelcomeFlowState, WelcomeStep};

/// Step 3: Currencies & Payment Providers + conditional 24-word Funding Key.
#[component]
pub(super) fn WelcomeFundsStep(state: WelcomeFlowState) -> Element {
    let mut step = state.step;
    let was_new_signup = state.was_new_signup;
    let discovery = state.discovery;
    let mut welcome_payments_enabled = state.welcome_payments_enabled;
    let welcome_selected_rails = state.welcome_selected_rails;
    let mut welcome_payments_hydrated = state.welcome_payments_hydrated;
    let welcome_asset_memory = state.welcome_asset_memory;
    let funds_mode = state.funds_mode;
    let mut generated_funds_phrase = state.generated_funds_phrase;
    let mut import_funds_input = state.import_funds_input;
    let mut revealed_saved_phrase = state.revealed_saved_phrase;
    let mut funds_vault_flush_pending = state.funds_vault_flush_pending;
    let mut funds_backup_checked = state.funds_backup_checked;
    let funds_unverified_override = state.funds_unverified_override;
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    let mut enabled_hubs = state.enabled_hubs;
    #[cfg(feature = "bch")]
    let mut welcome_publish_bch_address = state.welcome_publish_bch_address;
    #[cfg(feature = "bch")]
    let mut quick_profile_bch_address = state.quick_profile_bch_address;

    let mut show_welcome_nwc_modal = use_signal(|| false);
    let mut funds_busy = use_signal(|| false);
    let mut funds_error = use_signal(|| Option::<String>::None);

    // Clear transient Funding Key error once a synced Funding Key finishes
    // restoring (unless a local vault flush is still pending).
    use_effect(move || {
        let key_ready = *onboarding::FUNDS_KEY_READY.read();
        let flush_pending = *funds_vault_flush_pending.peek();
        if key_ready && !flush_pending {
            funds_error.set(None);
        }
    });

    let payments_on = *welcome_payments_enabled.read();
    let selected_rails_snap = welcome_selected_rails.read().clone();
    // Strictly tied to selected rails (never forces a dead BIP-39 phrase on playstore/non-cashu builds)
    let needs_funding_key = payments_on && any_rail_requires_funding_key(&selected_rails_snap);
    let funds_key_already_ready = *onboarding::FUNDS_KEY_READY.read();
    let existing_word_count = if funds_key_already_ready {
        onboarding::funds_mnemonic_word_count().unwrap_or(24)
    } else {
        24
    };
    let prefs_state = crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
    let returning_prefs_unverified = !*was_new_signup.read()
        && !funds_key_already_ready
        && !matches!(
            prefs_state,
            crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
                | crate::stores::ui::sidebar_store::Nip78LoadState::LoadedDefaults
        );
    let nwc_connected = crate::stores::nwc_store::is_connected();

    let selected_btc_rails: Vec<String> = selected_rails_snap
        .iter()
        .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::BtcSats))
        .cloned()
        .collect();
    let btc_on = !selected_btc_rails.is_empty();
    #[cfg(feature = "scruple")]
    let selected_scruple_rails: Vec<String> = selected_rails_snap
        .iter()
        .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::ScrupleGrains))
        .cloned()
        .collect();
    #[cfg(feature = "scruple")]
    let scruple_on = !selected_scruple_rails.is_empty();
    #[cfg(feature = "bch")]
    let selected_bch_rails: Vec<String> = selected_rails_snap
        .iter()
        .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::BchSats))
        .cloned()
        .collect();
    #[cfg(feature = "bch")]
    let bch_on = !selected_bch_rails.is_empty();

    let funding_key_targets = funding_key_targets_label(&selected_rails_snap);

    let toggle_welcome_rail = move |rail: &'static str| {
        let mut hydrated = welcome_payments_hydrated;
        hydrated.set(true);
        let mut sig = welcome_selected_rails;
        let mut list = sig.write();
        if list.iter().any(|r| r == rail) {
            list.retain(|r| r != rail);
        } else {
            list.push(rail.to_string());
        }
    };
    let toggle_welcome_asset = move |asset: PaymentAssetKind, turn_on: bool| {
        let mut hydrated = welcome_payments_hydrated;
        hydrated.set(true);
        let mut mem = welcome_asset_memory;
        let mut sig = welcome_selected_rails;
        let mut list = sig.write();
        if !turn_on {
            let current: Vec<String> = list
                .iter()
                .filter(|r| asset_for_rail(r) == Some(asset))
                .cloned()
                .collect();
            if !current.is_empty() {
                mem.write().insert(asset, current);
            }
            list.retain(|r| asset_for_rail(r) != Some(asset));
        } else {
            let saved = mem.peek().get(&asset).cloned().unwrap_or_default();
            let restore = if saved.is_empty() {
                PaymentPreferences::default_build_rails_for_asset(asset)
            } else {
                saved
            };
            for id in restore {
                if !list.contains(&id) {
                    list.push(id);
                }
            }
        }
    };
    let skip_to_next = move || {
        let mut s = step;
        let follow_count = discovery.peek().follow_count;
        s.set(WelcomeStep::next_after_funds(follow_count));
    };

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-6 space-y-4",
            div { class: "flex items-start justify-between gap-3",
                div { class: "space-y-1",
                    h2 { class: "text-lg font-bold",
                        "Currencies & Payment Providers"
                    }
                    p { class: "text-xs text-muted-foreground",
                        if cfg!(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark")) {
                            "Choose which currencies to use and how you want to send and receive payments. Enable any combination of providers or turn payments off."
                        } else {
                            "Choose how you want to send Bitcoin Lightning zaps (connect NWC, use QR/copy invoices, or turn payments off)."
                        }
                    }
                }
                label { class: "inline-flex items-center gap-2 text-xs font-semibold shrink-0 cursor-pointer pt-0.5",
                    input {
                        r#type: "checkbox",
                        class: "rounded border-border",
                        checked: payments_on,
                        onchange: move |evt| {
                            welcome_payments_hydrated.set(true);
                            welcome_payments_enabled.set(evt.checked());
                            funds_error.set(None);
                        },
                    }
                    span { if payments_on { "Payments On" } else { "Payments Off" } }
                }
            }

            // Asset-First Currencies -> Nested Providers
            if payments_on {
                div { class: "space-y-3",
                    // ── Bitcoin Asset Container ──
                    div {
                        class: if btc_on {
                            "rounded-xl border border-orange-500/35 bg-muted/15 p-4 space-y-3"
                        } else {
                            "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                        },
                        div { class: "flex items-start justify-between gap-3",
                            div { class: "flex items-start gap-2.5 min-w-0",
                                div { class: "w-9 h-9 rounded-xl bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                    BitcoinIcon { class: "w-4.5 h-4.5 text-orange-500" }
                                }
                                div { class: "min-w-0",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        span { class: "text-sm font-bold text-foreground", "Bitcoin" }
                                        span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                            "BTC · sats"
                                        }
                                        span { class: "text-[10px] font-medium text-muted-foreground",
                                            if btc_on {
                                                "{selected_btc_rails.len()} active"
                                            } else {
                                                "Off"
                                            }
                                        }
                                    }
                                    p { class: "text-[11px] text-muted-foreground mt-0.5",
                                        "Send zaps, pay Lightning invoices, and shop on Marketplace. Choose how you want to interact with Bitcoin:"
                                    }
                                }
                            }
                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                input {
                                    r#type: "checkbox",
                                    class: "sr-only peer",
                                    checked: btc_on,
                                    onchange: move |evt| {
                                        toggle_welcome_asset(PaymentAssetKind::BtcSats, evt.checked());
                                    },
                                }
                                div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                            }
                        }

                        if btc_on {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                {
                                    #[cfg(feature = "spark")]
                                    {
                                        let spark_on = selected_rails_snap.iter().any(|r| r == rail_ids::SPARK);
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                title: "{tr(\"nav.spark_wallet\")}",
                                                class: if spark_on {
                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_welcome_rail(rail_ids::SPARK),
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "Spark Lightning" }
                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                                        if spark_on { "24-word key" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Self-custodial Lightning, hosted address & BTC L1 (import your own key anytime in Wallet → Bitcoin → Spark)" }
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
                                        let cashu_on = selected_rails_snap.iter().any(|r| {
                                            r == rail_ids::CASHU_DIRECT || r == rail_ids::CASHU_LIGHTNING
                                        });
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                title: "{tr(\"nav.cashu\")}",
                                                class: if cashu_on {
                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    welcome_payments_hydrated.set(true);
                                                    let mut rails_sig = welcome_selected_rails;
                                                    let mut list = rails_sig.write();
                                                    if cashu_on {
                                                        list.retain(|r| {
                                                            r != rail_ids::CASHU_DIRECT
                                                                && r != rail_ids::CASHU_LIGHTNING
                                                        });
                                                    } else {
                                                        if !list.iter().any(|r| r == rail_ids::CASHU_DIRECT) {
                                                            list.push(rail_ids::CASHU_DIRECT.to_string());
                                                        }
                                                        if !list.iter().any(|r| r == rail_ids::CASHU_LIGHTNING) {
                                                            list.push(rail_ids::CASHU_LIGHTNING.to_string());
                                                        }
                                                    }
                                                },
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "Cashu eCash" }
                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        if cashu_on { "24-word key" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Direct ecash, nutzaps & Lightning melt" }
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                {
                                    let nwc_on = selected_rails_snap.iter().any(|r| r == rail_ids::NWC);
                                    rsx! {
                                        div {
                                            class: if nwc_on {
                                                "p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition"
                                            } else {
                                                "p-3 rounded-xl border border-border bg-background space-y-1 transition"
                                            },
                                            div { class: "flex items-center justify-between gap-2",
                                                button {
                                                    r#type: "button",
                                                    class: "text-left text-xs font-semibold text-foreground flex-1 cursor-pointer",
                                                    onclick: move |_| toggle_welcome_rail(rail_ids::NWC),
                                                    "Nostr Wallet Connect (NIP-47)"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "text-[10px] font-semibold px-2 py-0.5 rounded bg-muted hover:bg-accent text-foreground cursor-pointer",
                                                    onclick: move |_| show_welcome_nwc_modal.set(true),
                                                    if nwc_connected { "Connected" } else { "Connect" }
                                                }
                                            }
                                            p { class: "text-[11px] text-muted-foreground", "Connect Alby, Coinos, Primal, Zeus, or your node" }
                                        }
                                    }
                                }
                                {
                                    #[cfg(feature = "web")]
                                    {
                                        let webln_on = selected_rails_snap.iter().any(|r| r == rail_ids::WEBLN);
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: if webln_on {
                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_welcome_rail(rail_ids::WEBLN),
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "WebLN Extension" }
                                                    span { class: "text-[10px] font-medium text-primary",
                                                        if webln_on { "Enabled" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Pay via browser wallet extension" }
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "web"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                {
                                    let qr_on = selected_rails_snap.iter().any(|r| r == rail_ids::EXTERNAL_QR);
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: if qr_on {
                                                "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                            } else {
                                                "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                            },
                                            onclick: move |_| toggle_welcome_rail(rail_ids::EXTERNAL_QR),
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-xs font-semibold text-foreground", "External Wallet (QR / Copy)" }
                                                span { class: "text-[10px] font-medium text-primary",
                                                    if qr_on { "Enabled" } else { "Off" }
                                                }
                                            }
                                            p { class: "text-[11px] text-muted-foreground",
                                                if cfg!(feature = "external_payment_uris") {
                                                    "Scan QR, copy BOLT11 invoice, or open wallet app"
                                                } else {
                                                    "Scan QR code or copy BOLT11 invoice manually"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // ── Scruple Asset Container (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "scruple")]
                        {
                            let ecash_on = selected_rails_snap.iter().any(|r| r == rail_ids::SCRUPLE_ECASH);
                            let onchain_on = selected_rails_snap.iter().any(|r| r == rail_ids::SCRUPLE_ONCHAIN);
                            rsx! {
                                div {
                                    class: if scruple_on {
                                        "rounded-xl border border-teal-500/35 bg-muted/15 p-4 space-y-3"
                                    } else {
                                        "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                                    },
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-9 h-9 rounded-xl bg-teal-500/12 border border-teal-500/25 flex items-center justify-center shrink-0",
                                                ScrupleIcon { class: "w-4.5 h-4.5 text-teal-600 dark:text-teal-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    span { class: "text-sm font-bold text-foreground", title: "{tr(\"nav.scruple_wallet\")}", "Scruple" }
                                                    span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        "XSL · ℈"
                                                    }
                                                    span { class: "text-[10px] font-medium text-muted-foreground",
                                                        if scruple_on {
                                                            "{selected_scruple_rails.len()} active"
                                                        } else {
                                                            "Opt-in"
                                                        }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground mt-0.5",
                                                    "Opt-in post-quantum currency. Enable to configure Scruple eCash & L1 on-chain:"
                                                }
                                            }
                                        }
                                        label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                            input {
                                                r#type: "checkbox",
                                                class: "sr-only peer",
                                                checked: scruple_on,
                                                onchange: move |evt| {
                                                    toggle_welcome_asset(PaymentAssetKind::ScrupleGrains, evt.checked());
                                                },
                                            }
                                            div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                                        }
                                    }

                                    if scruple_on {
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                            button {
                                                r#type: "button",
                                                class: if ecash_on {
                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_welcome_rail(rail_ids::SCRUPLE_ECASH),
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "Scruple eCash (SIP-0002)" }
                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        if ecash_on { "24-word key" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Instant private tips & Marketplace checkout" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: if onchain_on {
                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_welcome_rail(rail_ids::SCRUPLE_ONCHAIN),
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "Scruple On-Chain (L1)" }
                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        if onchain_on { "24-word key" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Self-custodial post-quantum L1 wallet" }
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

                    // ── Bitcoin Cash Asset Container (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "bch")]
                        {
                            let bch_onchain_on = selected_rails_snap.iter().any(|r| r == rail_ids::BCH_ONCHAIN);
                            let disc_bch = discovery.read().discovered_bch_address.clone();
                            let publish_bch_checked = *welcome_publish_bch_address.read();
                            rsx! {
                                div {
                                    class: if bch_on {
                                        "rounded-xl border border-emerald-500/35 bg-muted/15 p-4 space-y-3"
                                    } else {
                                        "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                                    },
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-9 h-9 rounded-xl bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                BchIcon { class: "w-4.5 h-4.5 text-emerald-600 dark:text-emerald-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    span { class: "text-sm font-bold text-foreground", "{tr(\"nav.bch_wallet\")}" }
                                                    span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "BCH · sats"
                                                    }
                                                    span { class: "text-[10px] font-medium text-muted-foreground",
                                                        if bch_on {
                                                            "{selected_bch_rails.len()} active"
                                                        } else {
                                                            "Opt-in"
                                                        }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground mt-0.5",
                                                    "Opt-in peer-to-peer L1 electronic cash. Enable for self-custodial Bitcoin Cash in /wallet & sub-cent Nostr tips:"
                                                }
                                            }
                                        }
                                        label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                            input {
                                                r#type: "checkbox",
                                                class: "sr-only peer",
                                                checked: bch_on,
                                                onchange: move |evt| {
                                                    toggle_welcome_asset(PaymentAssetKind::BchSats, evt.checked());
                                                },
                                            }
                                            div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                                        }
                                    }

                                    if bch_on {
                                        div { class: "space-y-2.5 pt-1",
                                            button {
                                                r#type: "button",
                                                class: if bch_onchain_on {
                                                    "w-full text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                } else {
                                                    "w-full text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_welcome_rail(rail_ids::BCH_ONCHAIN),
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-xs font-semibold text-foreground", "Bitcoin Cash Wallet (L1)" }
                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        if bch_onchain_on { "12 / 24-word key" } else { "Off" }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "Self-custodial BIP-44 L1 wallet & sub-cent Nostr tips" }
                                            }
                                            if let Some(ref existing_addr) = disc_bch {
                                                div { class: "p-2.5 rounded-lg border border-emerald-500/25 bg-emerald-500/5 space-y-1.5 text-[11px]",
                                                    p { class: "text-emerald-700 dark:text-emerald-300 font-medium truncate",
                                                        "Keeping existing BCH address: {existing_addr}"
                                                    }
                                                    label { class: "flex items-center gap-2 text-muted-foreground cursor-pointer",
                                                        input {
                                                            r#type: "checkbox",
                                                            class: "rounded border-border",
                                                            checked: publish_bch_checked,
                                                            onchange: move |evt| welcome_publish_bch_address.set(evt.checked()),
                                                        }
                                                        span { "Replace with my new BCH wallet address on Step 5" }
                                                    }
                                                }
                                            } else {
                                                label { class: "flex items-start gap-2 px-2.5 py-2 rounded-lg border border-border/70 bg-background/70 text-[11px] text-foreground cursor-pointer",
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "mt-0.5 rounded border-border shrink-0",
                                                        checked: publish_bch_checked,
                                                        onchange: move |evt| welcome_publish_bch_address.set(evt.checked()),
                                                    }
                                                    span {
                                                        "Publish my BCH receiving address so others can tip me right away (NIP-A3 + legacy kind:30078 & kind:0)"
                                                    }
                                                }
                                            }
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

                    // ── Cross-Asset Multi-Asset PayTo Row ──
                    {
                        let payto_on = selected_rails_snap.iter().any(|r| r == rail_ids::NIP_A3_PAYTO);
                        rsx! {
                            label { class: "flex items-center justify-between gap-3 px-3.5 py-2.5 rounded-xl border border-border/80 bg-background/60 cursor-pointer",
                                div { class: "flex items-center gap-2.5 min-w-0",
                                    GlobeIcon { class: "w-4 h-4 text-sky-500 shrink-0" }
                                    div { class: "min-w-0",
                                        span { class: "text-xs font-semibold text-foreground block",
                                            "Multi-Asset Payment Targets (NIP-A3 PayTo)"
                                        }
                                        span { class: "text-[11px] text-muted-foreground block",
                                            if cfg!(any(feature = "bch", feature = "scruple")) {
                                                "Display merchants' published Lightning, Bitcoin, Bitcoin Cash, Scruple & BIP-353 payto targets."
                                            } else {
                                                "Display merchants' published Lightning, Bitcoin & BIP-353 payment targets."
                                            }
                                        }
                                    }
                                }
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border shrink-0",
                                    checked: payto_on,
                                    onchange: move |_| toggle_welcome_rail(rail_ids::NIP_A3_PAYTO),
                                }
                            }
                        }
                    }
                }
            }

            if needs_funding_key {
                FundsPhraseCard {
                    state,
                    funding_key_targets,
                    funds_key_already_ready,
                    existing_word_count,
                    returning_prefs_unverified,
                    funds_error,
                }
            } else {
                div { class: "p-3 rounded-xl bg-muted/40 border border-border/70 text-xs text-muted-foreground",
                    if cfg!(any(
                        feature = "cashu",
                        feature = "scruple",
                        feature = "bch",
                        feature = "spark"
                    )) {
                        if payments_on {
                            "External / BYO providers don't require a built-in recovery phrase. You can adjust currencies and providers anytime in Settings → Payments & Wallets."
                        } else {
                            "Payments are off. You can browse freely and enable Bitcoin or Scruple providers anytime in Settings → Payments & Wallets."
                        }
                    } else if payments_on {
                        "External NWC connections and QR codes don't store funds in the app. You can adjust payment preferences anytime in Settings → Payments."
                    } else {
                        "Payments are off. You can browse freely and configure NWC or QR payment options anytime in Settings → Payments."
                    }
                }
            }

            if let Some(err) = funds_error.read().as_ref() {
                div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                    "{err}"
                }
            }

            div { class: "flex items-center justify-between pt-2",
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                        onclick: move |_| step.set(WelcomeStep::Auth),
                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                        "{tr(\"common.back\")}"
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| skip_to_next(),
                        "{tr(\"welcome.skip_for_now\")}"
                    }
                }
                button {
                    r#type: "button",
                    "data-testid": "welcome-funds-continue-btn",
                    class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                    disabled: *funds_busy.read(),
                    onclick: move |_| {
                        let rails_to_save = welcome_selected_rails.peek().clone();
                        let pay_on = *welcome_payments_enabled.peek();
                        let already_ready = *onboarding::FUNDS_KEY_READY.peek();
                        let flush_pending = *funds_vault_flush_pending.peek();
                        let must_save_key = needs_funding_key && !already_ready;
                        let phrase = if must_save_key {
                            if *funds_mode.peek() == "generate" {
                                if returning_prefs_unverified && !*funds_unverified_override.peek() {
                                    funds_error.set(Some(
                                        "Check your encrypted backup, import your existing words, or confirm generating a new phrase."
                                            .to_string(),
                                    ));
                                    return;
                                }
                                let phrase_empty =
                                    generated_funds_phrase.peek().trim().is_empty();
                                if phrase_empty {
                                    if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                        generated_funds_phrase.set(fresh);
                                        funds_backup_checked.set(false);
                                    }
                                    funds_error.set(Some(
                                        "A fresh 24-word phrase was generated — please back it up and confirm before continuing."
                                            .to_string(),
                                    ));
                                    return;
                                }
                                if !*funds_backup_checked.peek() {
                                    funds_error.set(Some("Please confirm you backed up your 24 words.".to_string()));
                                    return;
                                }
                                Some(generated_funds_phrase.peek().clone())
                            } else {
                                Some(import_funds_input.peek().clone())
                            }
                        } else {
                            None
                        };
                        funds_busy.set(true);
                        funds_error.set(None);
                        spawn(async move {
                            let had_phrase = phrase.is_some();
                            let mut need_vault_flush = flush_pending;
                            if let Some(phrase) = phrase {
                                // Guard against a concurrent `UserPrefsBlob` restore landing
                                // in the same tick before overwriting local secure storage,
                                // and fail closed on storage read errors.
                                match onboarding::try_load_funds_mnemonic() {
                                    Ok(Some(_)) => {
                                        onboarding::init_for_active_account();
                                    }
                                    Ok(None) => {
                                        if let Err(e) = onboarding::store_funds_mnemonic(&phrase) {
                                            funds_error.set(Some(e));
                                            funds_busy.set(false);
                                            return;
                                        }
                                        let target_schema = onboarding::schema_version_for_phrase(&phrase);
                                        onboarding::set_funds_schema_version(target_schema);
                                        funds_vault_flush_pending.set(true);
                                        need_vault_flush = true;
                                    }
                                    Err(e) => {
                                        funds_error.set(Some(format!(
                                            "Could not verify Funding Key storage ({e}). Please retry before continuing."
                                        )));
                                        funds_busy.set(false);
                                        return;
                                    }
                                }
                            }
                            if need_vault_flush {
                                if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
                                    log::error!("Welcome Step 3: web vault flush failed: {e}");
                                    funds_error.set(Some(format!(
                                        "Failed to persist your Funding Key to secure vault ({e}). Please retry before continuing."
                                    )));
                                    funds_busy.set(false);
                                    return;
                                }
                                funds_vault_flush_pending.set(false);
                            }
                            if had_phrase {
                                generated_funds_phrase.set(ZeroizeString::default());
                                import_funds_input.set(ZeroizeString::default());
                            }
                            let has_revealed = !revealed_saved_phrase.peek().is_empty();
                            if has_revealed {
                                revealed_saved_phrase.set(ZeroizeString::default());
                            }
                            // Sync Step 5 Feature Hubs to match Step 3 provider selections.
                            {
                                #[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
                                {
                                    let mut hubs = enabled_hubs.write();
                                    let has_any_wallet_rail = pay_on
                                        && rails_to_save.iter().any(|r| {
                                            r == rail_ids::SPARK
                                                || r == rail_ids::CASHU_DIRECT
                                                || r == rail_ids::CASHU_LIGHTNING
                                                || r == rail_ids::SCRUPLE_ECASH
                                                || r == rail_ids::SCRUPLE_ONCHAIN
                                                || r == rail_ids::BCH_ONCHAIN
                                        });
                                    if has_any_wallet_rail {
                                        hubs.insert("wallet".to_string());
                                    } else {
                                        hubs.remove("wallet");
                                    }
                                }
                                #[cfg(feature = "bch")]
                                {
                                    let has_bch = pay_on
                                        && rails_to_save
                                            .iter()
                                            .any(|r| r == rail_ids::BCH_ONCHAIN);
                                    let want_publish_bch = *welcome_publish_bch_address.peek();
                                    let bch_addr_empty =
                                        quick_profile_bch_address.peek().trim().is_empty();
                                    if has_bch
                                        && want_publish_bch
                                        && bch_addr_empty
                                        && let Some(active_phrase) = onboarding::load_funds_mnemonic()
                                        && let Ok(first_addr) = nostrblue_protocol::bch_types::derive_first_receive_address(
                                            &active_phrase,
                                            nostrblue_protocol::bch_types::BchNetwork::Mainnet,
                                        )
                                    {
                                        quick_profile_bch_address.set(first_addr);
                                    }
                                }
                            }
                            settings_store::merge_welcome_payment_selection(
                                pay_on,
                                rails_to_save,
                            )
                            .await;
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "welcome_publish_payments",
                                async move {
                                    let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                },
                            );
                            funds_busy.set(false);
                            let follow_count = discovery.peek().follow_count;
                            step.set(WelcomeStep::next_after_funds(follow_count));
                        });
                    },
                    if *funds_busy.read() { "Saving..." } else { "{tr(\"common.save\")} & {tr(\"common.continue\")} →" }
                }
            }
        }
        if *show_welcome_nwc_modal.read() {
            crate::components::NwcSetupModal {
                on_close: move |_| show_welcome_nwc_modal.set(false),
            }
        }
    }
}
