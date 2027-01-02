//! Modal to request a one-time or recurring spending budget (`day`/`week`/`month`)
//! on a connected CLINK Debit (`ndebit1…`) wallet (`kind:21002`).

use dioxus::prelude::*;
use nostrblue_protocol::clink::{DebitFrequency, DebitFrequencyUnit};

use crate::components::icons::CheckCircleIcon;
use crate::components::modal::ModalSize;
use crate::components::wallet_shared::{AmountAsset, WalletAmountInput};
use crate::components::Modal;
use crate::stores::clink_store::{self, ClinkDebitEntry};
use crate::stores::ui::i18n::tr;

#[component]
pub fn ClinkBudgetModal(
    mut open: Signal<bool>,
    entry: Option<ClinkDebitEntry>,
    on_close: EventHandler<()>,
) -> Element {
    let amount_sats = use_signal(|| Option::<u64>::Some(50_000));
    let mut recurring = use_signal(|| true);
    let mut cadence_num = use_signal(|| 1u32);
    let mut cadence_unit = use_signal(|| DebitFrequencyUnit::Month);
    let mut description = use_signal(|| "nostr.blue spending budget".to_string());
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut success_msg = use_signal(|| Option::<String>::None);
    // Keep ALL hooks strictly before the `entry` early return so Dioxus hook
    // ordering never panics on `None -> Some` and `Some(A) -> None -> Some(A)`
    // transitions are always detected cleanly.
    let budget_rpc_guard = crate::hooks::use_stale_guard();
    let is_open = *open.read();
    let entry_id_key = entry.as_ref().map(|e| e.id.clone());
    use_effect(use_reactive(
        (&is_open, &entry_id_key),
        move |(_open_now, _entry_id)| {
            budget_rpc_guard.bump();
            submitting.set(false);
            error_msg.set(None);
            success_msg.set(None);
        },
    ));

    let Some(target_entry) = entry else {
        return rsx! {};
    };
    let entry_for_submit = target_entry.clone();

    rsx! {
        Modal {
            open,
            title: Some(format!("Request Budget · {}", target_entry.alias)),
            size: Some(ModalSize::Md),
            dismissible: !*submitting.read(),
            on_close: Some(on_close),
            div { class: "p-4 sm:p-5 space-y-4",
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Send a signed CLINK budget request (kind 21002) to your wallet so you can zap and pay invoices without manual confirmation up to this allowance."
                }

                WalletAmountInput {
                    asset: AmountAsset::BtcSats,
                    amount_native: amount_sats,
                    label: "Budget Allowance".to_string(),
                    disabled: *submitting.read(),
                }

                div { class: "space-y-2",
                    label { class: "text-xs font-medium text-muted-foreground", "Renewal Schedule" }
                    div { class: "inline-flex rounded-xl border border-border bg-muted/40 p-1",
                        button {
                            r#type: "button",
                            class: if *recurring.read() {
                                "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                            } else {
                                "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                            },
                            onclick: move |_| recurring.set(true),
                            "Recurring"
                        }
                        button {
                            r#type: "button",
                            class: if !*recurring.read() {
                                "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                            } else {
                                "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                            },
                            onclick: move |_| recurring.set(false),
                            "One-time"
                        }
                    }

                    if *recurring.read() {
                        div { class: "flex items-center gap-2 pt-1",
                            span { class: "text-xs text-muted-foreground", "Every" }
                            input {
                                r#type: "number",
                                min: "1",
                                max: "365",
                                aria_label: "Cadence interval",
                                value: "{cadence_num}",
                                class: "w-20 rounded-xl border border-border bg-background px-2.5 py-1.5 text-sm font-mono tabular-nums text-foreground",
                                oninput: move |evt| {
                                    if let Ok(n) = evt.value().trim().parse::<u32>()
                                        && n >= 1
                                    {
                                        cadence_num.set(n.min(365));
                                    }
                                },
                            }
                            div { class: "flex items-center gap-1",
                                for (unit, lbl) in [
                                    (DebitFrequencyUnit::Day, "Day(s)"),
                                    (DebitFrequencyUnit::Week, "Week(s)"),
                                    (DebitFrequencyUnit::Month, "Month(s)"),
                                ] {
                                    {
                                        let active = *cadence_unit.read() == unit;
                                        rsx! {
                                            button {
                                                key: "{lbl}",
                                                r#type: "button",
                                                class: if active {
                                                    "px-2.5 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                } else {
                                                    "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs text-foreground cursor-pointer"
                                                },
                                                onclick: move |_| cadence_unit.set(unit),
                                                "{lbl}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-muted-foreground", "Purpose / Memo" }
                    input {
                        r#type: "text",
                        aria_label: "Budget purpose",
                        value: "{description}",
                        class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                        oninput: move |evt| description.set(evt.value()),
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }
                if let Some(ref ok) = *success_msg.read() {
                    div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "{ok}"
                    }
                }

                div { class: "flex items-center justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        disabled: *submitting.read(),
                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            open.set(false);
                            on_close.call(());
                        },
                        {tr("common.close")}
                    }
                    button {
                        r#type: "button",
                        disabled: *submitting.read() || amount_sats.read().is_none(),
                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            if *submitting.peek() {
                                return;
                            }
                            let Some(sats) = *amount_sats.peek() else {
                                return;
                            };
                            let freq = if *recurring.peek() {
                                Some(DebitFrequency {
                                    number: *cadence_num.peek(),
                                    unit: *cadence_unit.peek(),
                                })
                            } else {
                                None
                            };
                            let desc = description.peek().trim().to_string();
                            let desc_opt = (!desc.is_empty()).then_some(desc);
                            let debit = match entry_for_submit.parse_pointer() {
                                Ok(d) => d,
                                Err(e) => {
                                    error_msg.set(Some(e));
                                    return;
                                }
                            };
                            if debit.is_session() {
                                error_msg.set(Some(
                                    "Single-use CLINK session pointers (k1) do not support budget requests."
                                        .to_string(),
                                ));
                                return;
                            }
                            let stamp = budget_rpc_guard.bump();
                            submitting.set(true);
                            error_msg.set(None);
                            success_msg.set(None);
                            spawn(async move {
                                let res =
                                    clink_store::request_clink_budget(&debit, sats, freq, desc_opt)
                                        .await;
                                if budget_rpc_guard.is_stale(stamp) {
                                    return;
                                }
                                match res {
                                    Ok(()) => {
                                        success_msg.set(Some("Budget request approved by wallet!".to_string()));
                                    }
                                    Err(e) => {
                                        error_msg.set(Some(e));
                                    }
                                }
                                submitting.set(false);
                            });
                        },
                        if *submitting.read() { "Requesting…" } else { "Send Budget Request" }
                    }
                }
            }
        }
    }
}
