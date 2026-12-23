#![cfg_attr(not(any(feature = "marketplace", feature = "mostro")), allow(dead_code))]
//! Reusable Multi-Rail Wallet Picker (`WalletRailPicker`).
//!
//! Displays EVERY user-enabled payment rail compatible with the current
//! transaction so users are never locked into a single wallet — they can use
//! Cashu Direct, Cashu → Lightning, NWC, WebLN, QR / External Wallet, NIP-A3
//! PayTo, or Pay Later depending on what they turned on in `/settings/payments`.

use crate::components::icons::{
    BitcoinIcon, BoltIcon, CheckCircleIcon, ClockIcon, GlobeIcon, KeyIcon, ScrupleIcon,
    SettingsIcon, WalletIcon,
};
use crate::routes::Route;
use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{AvailableRailOption, RailReadiness};
use crate::stores::settings_store;
use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::rail_ids;

#[component]
pub fn WalletRailPicker(
    options: Vec<AvailableRailOption>,
    selected_rail: Option<String>,
    on_select: EventHandler<String>,
    #[props(default = true)] show_manage_link: bool,
    #[props(default)] compact: bool,
) -> Element {
    let payments_enabled = settings_store::SETTINGS.read().payments.enabled;

    if !payments_enabled && options.is_empty() {
        return rsx! {
            div { class: "rounded-xl border border-border/80 bg-muted/30 p-4 space-y-2.5",
                div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                    WalletIcon { class: "w-4 h-4 text-muted-foreground" }
                    span { "Payments are turned off" }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "You can turn payments on and pick one or more wallets (Cashu, NWC, WebLN, QR / external wallets) anytime in the Payments portal."
                }
                Link {
                    to: Route::SettingsPayments {},
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                    SettingsIcon { class: "w-3.5 h-3.5" }
                    "Open Payments Portal"
                }
            }
        };
    }

    rsx! {
        div { class: "space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "Choose Wallet / Payment Rail"
                }
                if show_manage_link {
                    Link {
                        to: Route::SettingsPayments {},
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                        SettingsIcon { class: "w-3.5 h-3.5" }
                        "Manage Wallets"
                    }
                }
            }

            if options.is_empty() {
                div { class: "rounded-xl border border-border bg-muted/30 p-3.5 text-xs text-muted-foreground space-y-2",
                    p { "None of your enabled wallets match this recipient's payment options." }
                    Link {
                        to: Route::SettingsPayments {},
                        class: "inline-flex items-center gap-1 text-primary font-medium hover:underline",
                        "Enable more payment rails in Payments Settings →"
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
