//! Bond slash picker & live finalization audit modal for solver dispute resolution.
//!
//! Automatically inspects live [`mostro_core::order_info::OrderInfo`] via
//! [`nostrblue_mostro::order_info_audit::audit_for_finalization`] right inside
//! the confirmation dialog, displays satoshi bond stakes per party, and guards
//! irreversible bond slashing behind an explicit confirmation checkbox.

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, SpinnerIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::Modal;
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use mostro_core::order_info::OrderInfo;
use mostro_core::prelude::BondResolution;
use nostrblue_mostro::order_info_audit::{
    audit_for_finalization, bond_stake_for_party, human_bond_state, human_hold_invoice_state,
    human_payout_state, FinalizationAction, WarningLevel,
};

/// Live background `AdminOrderInfo` state tracked by `MostroAdminDisputeDetail`
/// for the finalization confirmation dialog.
#[derive(Clone, Debug, PartialEq)]
pub enum FinalizationCheckState {
    Loading,
    Ready(Box<OrderInfo>),
    Failed(String),
}

/// The slash decision chosen by the solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BondSlashChoice {
    None,
    SlashSeller,
    SlashBuyer,
    SlashBoth,
}

impl BondSlashChoice {
    fn to_resolution(self) -> Option<BondResolution> {
        match self {
            Self::None => None,
            Self::SlashSeller => Some(BondResolution {
                slash_seller: true,
                slash_buyer: false,
            }),
            Self::SlashBuyer => Some(BondResolution {
                slash_seller: false,
                slash_buyer: true,
            }),
            Self::SlashBoth => Some(BondResolution {
                slash_seller: true,
                slash_buyer: true,
            }),
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct BondSlashPickerProps {
    pub show: bool,
    pub is_settle: bool,
    /// Live `AdminOrderInfo` audit check state for this finalization dialog.
    #[props(default)]
    pub order_check: Option<FinalizationCheckState>,
    pub on_confirm: EventHandler<(bool, bool)>,
    pub on_cancel: EventHandler<()>,
}

/// Modal that lets the solver review live daemon/Lightning contradictions and
/// choose whether to slash bonds before finalizing a dispute.
#[component]
pub fn BondSlashPicker(props: BondSlashPickerProps) -> Element {
    let open = use_signal(|| true);
    let mut choice = use_signal(|| BondSlashChoice::None);
    let mut slash_confirmed = use_signal(|| false);

    // Register with mobile hardware back navigation (unconditional before early return).
    use_mostro_back_dismiss(
        props.show,
        EventHandler::new(move |_| {
            choice.set(BondSlashChoice::None);
            slash_confirmed.set(false);
            props.on_cancel.call(());
        }),
    );

    // Reset choice & irreversible-slash confirmation whenever the modal opens/closes.
    let show_flag = props.show;
    use_effect(use_reactive!(|show_flag| {
        if show_flag {
            choice.set(BondSlashChoice::None);
            slash_confirmed.set(false);
        }
    }));

    if !props.show {
        return rsx! {};
    }

    let live_info: Option<&OrderInfo> = match props.order_check.as_ref() {
        Some(FinalizationCheckState::Ready(oi)) => Some(oi.as_ref()),
        _ => None,
    };

    let bond_enabled = crate::stores::mostro::MOSTRO_NODE_CONFIG
        .read()
        .as_ref()
        .is_some_and(|c| c.bond_enabled)
        || live_info.is_some_and(|oi| !oi.bonds.is_empty());

    let current_choice = if bond_enabled {
        *choice.read()
    } else {
        BondSlashChoice::None
    };
    let requires_confirm = bond_enabled && current_choice != BondSlashChoice::None;
    let can_execute = !requires_confirm || *slash_confirmed.read();

    let fin_action = if props.is_settle {
        FinalizationAction::Settle
    } else {
        FinalizationAction::Cancel
    };
    let action_label = if props.is_settle { "Settle" } else { "Cancel" };
    let action_gerund = if props.is_settle {
        "settling"
    } else {
        "canceling"
    };
    let action_cls = if props.is_settle {
        "bg-emerald-600 hover:bg-emerald-700 text-white disabled:opacity-50"
    } else {
        "bg-destructive hover:bg-destructive/90 text-destructive-foreground disabled:opacity-50"
    };
    let seller_stake_suffix = live_info
        .and_then(|oi| bond_stake_for_party(oi, true))
        .map(|(amt, st)| {
            format!(
                " ({} sats · {})",
                format_sats_with_separator(amt.max(0) as u64),
                human_bond_state(st)
            )
        })
        .unwrap_or_default();
    let buyer_stake_suffix = live_info
        .and_then(|oi| bond_stake_for_party(oi, false))
        .map(|(amt, st)| {
            format!(
                " ({} sats · {})",
                format_sats_with_separator(amt.max(0) as u64),
                human_bond_state(st)
            )
        })
        .unwrap_or_default();

    let finalization_warnings = live_info.map(|oi| {
        let res = current_choice.to_resolution();
        audit_for_finalization(oi, fin_action, res.as_ref())
    });

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "p-6 mx-4 space-y-4 max-h-[85vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                choice.set(BondSlashChoice::None);
                slash_confirmed.set(false);
                props.on_cancel.call(());
            })),
            DialogTitle { class: "text-lg font-semibold",
                if bond_enabled {
                    "{action_label} Dispute & Bond Resolution"
                } else {
                    "{action_label} Dispute"
                }
            }

            // Live Mostro OrderInfo Ground-Truth & Contradiction Audit
            match props.order_check.as_ref() {
                Some(FinalizationCheckState::Loading) => rsx! {
                    div { class: "p-3 rounded-xl bg-muted/50 border border-border/70 flex items-center gap-2 text-xs text-muted-foreground",
                        SpinnerIcon { class: "w-4 h-4 animate-spin shrink-0".to_string() }
                        span { "Checking live daemon & Lightning escrow state before finalizing…" }
                    }
                },
                Some(FinalizationCheckState::Failed(msg)) => rsx! {
                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/35 flex items-start gap-2 text-xs text-amber-800 dark:text-amber-300",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        div {
                            p { class: "font-semibold", "Live escrow check unavailable" }
                            p { class: "opacity-90", "{msg}" }
                        }
                    }
                },
                Some(FinalizationCheckState::Ready(oi)) => {
                    let warnings = finalization_warnings.as_deref().unwrap_or(&[]);
                    let hold_text = oi
                        .hold_invoice
                        .as_ref()
                        .map(|h| human_hold_invoice_state(h.state))
                        .unwrap_or("none");
                    let payout_text = oi
                        .payout
                        .as_ref()
                        .map(|p| human_payout_state(p.state))
                        .unwrap_or("none");
                    rsx! {
                        div { class: "space-y-2",
                            div { class: "p-3 rounded-xl bg-muted/50 border border-border/70 space-y-1 text-xs tabular-nums",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Live Daemon Check"
                                    }
                                    if warnings.is_empty() {
                                        span { class: "inline-flex items-center gap-1 text-[11px] font-semibold text-emerald-700 dark:text-emerald-300",
                                            CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Consistent"
                                        }
                                    }
                                }
                                p { class: "text-foreground",
                                    "Status: {oi.status} · {format_sats_with_separator(oi.amount.max(0) as u64)} sats ({oi.fiat_amount} {oi.fiat_code})"
                                }
                                p { class: "text-muted-foreground",
                                    if let Some(ref ce) = oi.cashu_escrow {
                                        if ce.locked_at.is_some() {
                                            "Cashu escrow: Locked · Payout: {payout_text}"
                                        } else {
                                            "Cashu escrow: Unlocked · Payout: {payout_text}"
                                        }
                                    } else {
                                        "Hold invoice: {hold_text} · Payout: {payout_text}"
                                    }
                                }
                            }
                            for w in warnings.iter() {
                                {
                                    let cls = match w.level {
                                        WarningLevel::Danger => {
                                            "p-2.5 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive text-xs space-y-0.5"
                                        }
                                        WarningLevel::Caution => {
                                            "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs space-y-0.5"
                                        }
                                        WarningLevel::Note => {
                                            "p-2.5 rounded-xl border border-border bg-muted/40 text-muted-foreground text-xs space-y-0.5"
                                        }
                                    };
                                    rsx! {
                                        div { key: "{w.code}", class: "{cls}",
                                            div { class: "flex items-center gap-1.5 font-semibold",
                                                AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                span { "{w.headline}" }
                                            }
                                            p { class: "opacity-90 leading-snug", "{w.detail}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                None => rsx! {},
            }

            if bond_enabled {
                p { class: "text-sm text-muted-foreground",
                    "Choose whether to slash the anti-abuse bonds before {action_gerund} this dispute."
                }
                div { class: "space-y-2",
                    { render_slash_option(
                        "No slash (release both bonds)",
                        BondSlashChoice::None,
                        choice,
                        slash_confirmed,
                    )}
                    { render_slash_option(
                        &format!("Slash seller's bond{seller_stake_suffix}"),
                        BondSlashChoice::SlashSeller,
                        choice,
                        slash_confirmed,
                    )}
                    { render_slash_option(
                        &format!("Slash buyer's bond{buyer_stake_suffix}"),
                        BondSlashChoice::SlashBuyer,
                        choice,
                        slash_confirmed,
                    )}
                    { render_slash_option(
                        "Slash both bonds",
                        BondSlashChoice::SlashBoth,
                        choice,
                        slash_confirmed,
                    )}
                }
                {render_node_share_info(current_choice)}
            } else {
                p { class: "text-sm text-muted-foreground",
                    if props.is_settle {
                        "Confirm settling this dispute and releasing escrow funds to the buyer. Anti-abuse bonds are not enabled on this daemon."
                    } else {
                        "Confirm canceling this dispute and refunding escrow funds to the seller. Anti-abuse bonds are not enabled on this daemon."
                    }
                }
            }
            if requires_confirm {
                label { class: "flex items-start gap-2 p-2.5 rounded-xl border border-destructive/35 bg-destructive/10 text-xs text-destructive cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "mt-0.5 accent-destructive",
                        checked: *slash_confirmed.read(),
                        onchange: move |e| slash_confirmed.set(e.checked()),
                    }
                    span {
                        "I understand bond slashing is irreversible and permanently forfeits the selected party's anti-abuse bond."
                    }
                }
            }
            div { class: "flex gap-2 pt-2",
                button {
                    r#type: "button",
                    class: "flex-1 px-4 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        choice.set(BondSlashChoice::None);
                        slash_confirmed.set(false);
                        props.on_cancel.call(());
                    },
                    "Back"
                }
                button {
                    r#type: "button",
                    class: "flex-1 px-4 py-2 {action_cls} rounded-xl text-sm font-semibold transition cursor-pointer disabled:cursor-not-allowed",
                    disabled: !can_execute,
                    onclick: move |_| {
                        let (ss, sb) = if bond_enabled {
                            match *choice.read() {
                                BondSlashChoice::None => (false, false),
                                BondSlashChoice::SlashSeller => (true, false),
                                BondSlashChoice::SlashBuyer => (false, true),
                                BondSlashChoice::SlashBoth => (true, true),
                            }
                        } else {
                            (false, false)
                        };
                        choice.set(BondSlashChoice::None);
                        slash_confirmed.set(false);
                        props.on_confirm.call((ss, sb));
                    },
                    "{action_label}"
                }
            }
        }
    }
}

fn render_slash_option(
    label: &str,
    value: BondSlashChoice,
    mut choice: Signal<BondSlashChoice>,
    mut slash_confirmed: Signal<bool>,
) -> Element {
    let is_selected = *choice.read() == value;
    let cls = if is_selected {
        "w-full p-3 border-2 border-primary rounded-xl text-sm font-medium bg-primary/10 text-left cursor-pointer"
    } else {
        "w-full p-3 border border-border rounded-xl text-sm hover:bg-accent transition text-left cursor-pointer"
    };
    let label = label.to_string();
    rsx! {
        button {
            r#type: "button",
            role: "radio",
            aria_checked: "{is_selected}",
            class: "{cls}",
            onclick: move |_| {
                choice.set(value);
                slash_confirmed.set(false);
            },
            "{label}"
        }
    }
}

/// Show the node's share of the slashed bond (if configured) when a
/// slash option is selected.
fn render_node_share_info(choice: BondSlashChoice) -> Element {
    if choice == BondSlashChoice::None {
        return rsx! {};
    }
    if choice == BondSlashChoice::SlashBoth {
        return rsx! {
            p {
                class: "text-xs text-muted-foreground",
                "Slashing both bonds forfeits 100% of both parties' bonds to the daemon (neither party receives a bond payout)."
            }
        };
    }
    let node_share_pct = crate::stores::mostro::MOSTRO_NODE_CONFIG
        .read()
        .as_ref()
        .and_then(|c| c.bond_slash_node_share_pct);
    if let Some(pct) = node_share_pct {
        let display = format!("{:.1}", pct * 100.0);
        rsx! {
            p {
                class: "text-xs text-muted-foreground",
                "The node keeps {display}% of the slashed bond; the remainder goes to the winning counterparty."
            }
        }
    } else {
        rsx! {}
    }
}
