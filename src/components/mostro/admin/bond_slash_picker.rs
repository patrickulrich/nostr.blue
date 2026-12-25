//! Bond slash picker modal for admin/solver dispute finalization.
//!
//! When a solver settles or cancels a dispute, they can optionally direct
//! the daemon to slash the losing party's anti-abuse bond. This modal
//! provides a 3-way choice: no slash, slash seller, or slash buyer.

use dioxus::prelude::*;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;

/// The slash decision chosen by the solver.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BondSlashChoice {
    None,
    SlashSeller,
    SlashBuyer,
    SlashBoth,
}

impl BondSlashChoice {
}

#[derive(Props, Clone, PartialEq)]
pub struct BondSlashPickerProps {
    pub show: bool,
    pub is_settle: bool,
    /// Optional live escrow & bond status lines from `Action::AdminOrderInfo`
    /// surfaced right inside the confirmation modal before finalization.
    #[props(default)]
    pub live_summary: Option<Vec<String>>,
    pub on_confirm: EventHandler<(bool, bool)>,
    pub on_cancel: EventHandler<()>,
}

/// Modal that lets the solver choose whether to slash bonds before
/// finalizing a dispute.
#[component]
pub fn BondSlashPicker(props: BondSlashPickerProps) -> Element {
    let open = use_signal(|| true);
    let mut choice = use_signal(|| BondSlashChoice::None);
    let mut slash_confirmed = use_signal(|| false);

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

    let bond_enabled = crate::stores::mostro::MOSTRO_NODE_CONFIG
        .read()
        .as_ref()
        .is_some_and(|c| c.bond_enabled);

    let current_choice = if bond_enabled {
        *choice.read()
    } else {
        BondSlashChoice::None
    };
    let requires_confirm = bond_enabled && current_choice != BondSlashChoice::None;
    let can_execute = !requires_confirm || *slash_confirmed.read();

    let action_label = if props.is_settle { "Settle" } else { "Cancel" };
    let action_gerund = if props.is_settle {
        "settling"
    } else {
        "canceling"
    };
    let action_cls = if props.is_settle {
        "bg-green-600 text-white disabled:opacity-50"
    } else {
        "bg-red-600 text-white disabled:opacity-50"
    };

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Sm,
            class: "p-6 mx-4 space-y-4".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                choice.set(BondSlashChoice::None);
                slash_confirmed.set(false);
                props.on_cancel.call(());
            })),
            DialogTitle { class: "text-lg font-semibold",
                if bond_enabled { "Bond Resolution" } else { "{action_label} Dispute" }
            }
            if let Some(ref summary) = props.live_summary {
                if !summary.is_empty() {
                    div { class: "p-3 rounded-xl bg-muted/50 border border-border/70 space-y-1 text-xs tabular-nums",
                        p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Live Escrow & Bond Snapshot"
                        }
                        for line in summary {
                            p { class: "text-foreground", "{line}" }
                        }
                    }
                }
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
                        "Slash seller's bond",
                        BondSlashChoice::SlashSeller,
                        choice,
                        slash_confirmed,
                    )}
                    { render_slash_option(
                        "Slash buyer's bond",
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
                label { class: "flex items-start gap-2 p-2.5 rounded-lg border border-red-500/30 bg-red-500/10 text-xs text-red-700 dark:text-red-300 cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "mt-0.5 accent-red-600",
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
                    class: "flex-1 px-4 py-2 border border-border rounded-lg text-sm",
                    onclick: move |_| {
                        choice.set(BondSlashChoice::None);
                        slash_confirmed.set(false);
                        props.on_cancel.call(());
                    },
                    "Back"
                }
                button {
                    class: "flex-1 px-4 py-2 {action_cls} rounded-lg text-sm font-medium",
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
/// slash option is selected. Helps the solver understand the economic
/// implications: the daemon keeps `bond_slash_node_share_pct` of the
/// slashed amount, and the rest goes to the winning counterparty.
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
