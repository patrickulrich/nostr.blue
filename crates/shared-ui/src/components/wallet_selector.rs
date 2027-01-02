#![cfg_attr(not(any(feature = "marketplace", feature = "mostro")), allow(dead_code))]
//! Reusable Multi-Rail Wallet Picker (`WalletRailPicker`).
//!
//! Displays EVERY user-enabled payment rail compatible with the current
//! transaction so users are never locked into a single wallet — they can use
//! Cashu Direct, Cashu → Lightning, NWC, WebLN, QR / External Wallet, NIP-A3
//! PayTo, or Pay Later depending on what they turned on in `/settings/payments`.

use crate::components::icons::{
    BchIcon, BitcoinIcon, BoltIcon, CheckCircleIcon, ClockIcon, GlobeIcon, KeyIcon, ScrupleIcon,
    SettingsIcon, WalletIcon,
};
use crate::route_paths;
use crate::services::payments::asset::{AssetAmount, PaymentAsset};
use crate::services::payments::coordinator::{AvailableRailOption, RailReadiness};
use crate::stores::settings_store;
use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::{asset_for_rail, rail_ids, PaymentAssetKind};

#[component]
pub fn WalletRailPicker(
    options: Vec<AvailableRailOption>,
    selected_rail: Option<String>,
    on_select: EventHandler<String>,
    #[props(default)] asset: Option<PaymentAsset>,
    #[props(default = true)] show_manage_link: bool,
    #[props(default)] compact: bool,
) -> Element {
    let payments_enabled = settings_store::SETTINGS.read().payments.enabled;
    let resolved_asset = asset.or_else(|| {
        for opt in &options {
            match asset_for_rail(&opt.rail_id) {
                Some(PaymentAssetKind::ScrupleGrains) => return Some(PaymentAsset::ScrupleGrains),
                Some(PaymentAssetKind::BchSats) => return Some(PaymentAsset::BchSats),
                Some(PaymentAssetKind::BtcSats) => return Some(PaymentAsset::BtcSats),
                _ => {}
            }
        }
        None
    });

    if !payments_enabled && options.is_empty() {
        let disabled_msg = match resolved_asset {
            Some(PaymentAsset::BtcSats) => {
                if cfg!(feature = "spark") {
                    "Turn payments on and choose your preferred Bitcoin providers (Spark, Cashu, NWC, WebLN, or QR / external wallet) in Payments & Wallets."
                } else {
                    "Turn payments on and choose your preferred Bitcoin providers (Cashu, NWC, WebLN, or QR / external wallet) in Payments & Wallets."
                }
            }
            Some(PaymentAsset::ScrupleGrains) => {
                "Turn payments on and enable Scruple (eCash or L1 on-chain) anytime in Payments & Wallets."
            }
            Some(PaymentAsset::BchSats) => {
                "Turn payments on and enable Bitcoin Cash (BCH) anytime in Payments & Wallets."
            }
            None => {
                "You can turn payments on and enable Bitcoin, Bitcoin Cash, or Scruple providers anytime in Payments & Wallets."
            }
        };
        return rsx! {
            div { class: "rounded-xl border border-border/80 bg-muted/30 p-4 space-y-2.5",
                div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                    WalletIcon { class: "w-4 h-4 text-muted-foreground" }
                    span { "Payments are turned off" }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "{disabled_msg}"
                }
                Link {
                    to: route_paths::settings_payments(),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                    SettingsIcon { class: "w-3.5 h-3.5" }
                    "Open Payments Portal"
                }
            }
        };
    }

    let empty_msg = match resolved_asset {
        Some(PaymentAsset::BtcSats) => {
            "None of your enabled Bitcoin providers match this recipient's payment options."
        }
        Some(PaymentAsset::ScrupleGrains) => {
            "None of your enabled Scruple providers match this recipient's payment options."
        }
        Some(PaymentAsset::BchSats) => {
            "None of your enabled Bitcoin Cash providers match this recipient's payment options."
        }
        None => "None of your enabled payment providers match this recipient's payment options.",
    };

    rsx! {
        div { class: "space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "inline-flex items-center gap-1.5",
                    match resolved_asset {
                        Some(PaymentAsset::BtcSats) => rsx! {
                            BitcoinIcon { class: "w-3.5 h-3.5 text-orange-500 shrink-0" }
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Pay with Bitcoin"
                            }
                        },
                        Some(PaymentAsset::ScrupleGrains) => rsx! {
                            ScrupleIcon { class: "w-3.5 h-3.5 text-teal-500 shrink-0" }
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Pay with Scruple (℈ / XSL)"
                            }
                        },
                        Some(PaymentAsset::BchSats) => rsx! {
                            BchIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0" }
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Pay with Bitcoin Cash (BCH)"
                            }
                        },
                        None => rsx! {
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Choose Payment Provider"
                            }
                        },
                    }
                }
                if show_manage_link {
                    Link {
                        to: route_paths::settings_payments(),
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                        SettingsIcon { class: "w-3.5 h-3.5" }
                        "Manage Providers"
                    }
                }
            }

            if options.is_empty() {
                div { class: "rounded-xl border border-border bg-muted/30 p-3.5 text-xs text-muted-foreground space-y-2",
                    p { "{empty_msg}" }
                    Link {
                        to: route_paths::settings_payments(),
                        class: "inline-flex items-center gap-1 text-primary font-medium hover:underline",
                        "Configure providers in Payments Settings →"
                    }
                }
            } else {
                div { class: if compact { "grid grid-cols-1 gap-1.5" } else { "grid grid-cols-1 gap-2" },
                    for opt in options.iter() {
                        {
                            let rail_id = opt.rail_id.clone();
                            let is_selected = selected_rail.as_deref() == Some(opt.rail_id.as_str());
                            let is_ready = opt.readiness.is_ready();
                            let (badge_text, badge_cls, subtitle) = match &opt.readiness {
                                RailReadiness::Ready { balance, subtitle } => {
                                    let b = balance
                                        .map(AssetAmount::format_exact)
                                        .unwrap_or_else(|| "Ready".to_string());
                                    (
                                        b,
                                        "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/25",
                                        subtitle.clone(),
                                    )
                                }
                                RailReadiness::InsufficientBalance { subtitle, .. } => (
                                    "Low balance".to_string(),
                                    "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25",
                                    subtitle.clone(),
                                ),
                                RailReadiness::NeedsSetup { action_label, subtitle } => (
                                    action_label.clone(),
                                    "bg-muted text-muted-foreground border-border",
                                    subtitle.clone(),
                                ),
                                RailReadiness::Incompatible { reason } => (
                                    "Unavailable".to_string(),
                                    "bg-muted text-muted-foreground border-border",
                                    reason.clone(),
                                ),
                            };
                            let card_cls = if is_selected {
                                "w-full text-left rounded-xl border-2 border-primary bg-primary/5 p-3 transition flex items-start gap-3"
                            } else if is_ready {
                                "w-full text-left rounded-xl border border-border bg-card hover:border-primary/45 hover:bg-accent/35 p-3 transition flex items-start gap-3"
                            } else {
                                "w-full text-left rounded-xl border border-border/70 bg-muted/20 p-3 transition flex items-start gap-3 opacity-75 hover:opacity-95"
                            };
                            rsx! {
                                button {
                                    key: "{opt.rail_id}",
                                    r#type: "button",
                                    class: "{card_cls}",
                                    onclick: move |_| on_select.call(rail_id.clone()),
                                    div { class: "mt-0.5 shrink-0 w-8 h-8 rounded-lg bg-muted/70 border border-border/60 flex items-center justify-center text-foreground",
                                        {render_rail_icon(&opt.rail_id)}
                                    }
                                    div { class: "flex-1 min-w-0",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-sm font-semibold text-foreground truncate",
                                                "{opt.short_label}"
                                            }
                                            span { class: "shrink-0 inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium border {badge_cls}",
                                                if is_selected && is_ready {
                                                    CheckCircleIcon { class: "w-3 h-3" }
                                                }
                                                "{badge_text}"
                                            }
                                        }
                                        p { class: "text-xs text-muted-foreground mt-0.5 line-clamp-1",
                                            "{subtitle}"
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

fn render_rail_icon(rail_id: &str) -> Element {
    match rail_id {
        rail_ids::CASHU_DIRECT | rail_ids::CASHU_LIGHTNING => rsx! {
            WalletIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
        },
        rail_ids::SCRUPLE_ECASH | rail_ids::SCRUPLE_ONCHAIN => rsx! {
            ScrupleIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400" }
        },
        rail_ids::BCH_ONCHAIN => rsx! {
            BchIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
        },
        rail_ids::SPARK => rsx! {
            BoltIcon { class: "w-4 h-4 text-orange-500" }
        },
        rail_ids::NWC | rail_ids::WEBLN => rsx! {
            BoltIcon { class: "w-4 h-4 text-amber-500" }
        },
        rail_ids::EXTERNAL_QR => rsx! {
            BitcoinIcon { class: "w-4 h-4 text-orange-500" }
        },
        rail_ids::NIP_A3_PAYTO => rsx! {
            GlobeIcon { class: "w-4 h-4 text-sky-500" }
        },
        rail_ids::PAY_LATER => rsx! {
            ClockIcon { class: "w-4 h-4 text-muted-foreground" }
        },
        _ => rsx! {
            KeyIcon { class: "w-4 h-4 text-muted-foreground" }
        },
    }
}
