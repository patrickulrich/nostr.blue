//! Wallet Health Modal Component
//!
//! Shows detailed wallet health info and recovery options for stuck proofs.
use crate::components::icons::{AlertTriangleIcon, ClockIcon, InfoIcon};
use crate::components::modal::{Modal, ModalBody, ModalFooter, ModalHeader};
use crate::stores::cashu::proof_recovery::{
    self, StuckProofInfo, UrgencyLevel, WalletHealthStats, PENDING_SPENT_TIMEOUT_DEFAULT,
    RESERVED_TIMEOUT_SECS,
};
use crate::stores::cashu::types::ProofState;
use crate::stores::cashu_cdk_bridge::WALLET_BALANCES;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{format_cashu_amount, normalize_cashu_unit};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;
/// A group of stuck proofs from the same mint, unit, and transaction
struct ProofGroup {
    mint_url: String,
    unit: String,
    transaction_id: Option<u64>,
    proofs: Vec<StuckProofInfo>,
}

fn format_unit_summary(by_unit: &[(String, u64)], sat_fallback: u64) -> String {
    if !by_unit.is_empty() {
        by_unit
            .iter()
            .map(|(u, amt)| format_cashu_amount(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        format_cashu_amount(sat_fallback, "sat")
    }
}
/// Format a duration in seconds as a human-readable string
fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins > 0 {
            format!("{}h {}m", hours, mins)
        } else {
            format!("{}h", hours)
        }
    } else {
        let days = secs / 86400;
        let hours = (secs % 86400) / 3600;
        if hours > 0 {
            format!("{}d {}h", days, hours)
        } else {
            format!("{}d", days)
        }
    }
}
/// Group stuck proofs by `(mint_url, unit, transaction_id)` so proofs in
/// different currency units are never summed together.
fn group_by_transaction(proofs: &[StuckProofInfo]) -> Vec<ProofGroup> {
    let mut groups: HashMap<(String, String, Option<u64>), Vec<StuckProofInfo>> = HashMap::new();
    for proof in proofs {
        groups
            .entry((
                proof.mint_url.clone(),
                normalize_cashu_unit(&proof.unit),
                proof.transaction_id,
            ))
            .or_default()
            .push(proof.clone());
    }
    let mut result: Vec<_> = groups
        .into_iter()
        .map(|((mint_url, unit, transaction_id), proofs)| ProofGroup {
            mint_url,
            unit,
            transaction_id,
            proofs,
        })
        .collect();
    result.sort_compact_by(|a, b| {
        let a_max_urgency = a
            .proofs
            .iter()
            .map(|p| p.urgency)
            .max()
            .unwrap_or(UrgencyLevel::Normal);
        let b_max_urgency = b
            .proofs
            .iter()
            .map(|p| p.urgency)
            .max()
            .unwrap_or(UrgencyLevel::Normal);
        b_max_urgency.cmp(&a_max_urgency)
    });
    result
}
/// Get urgency color class
fn urgency_color_class(urgency: UrgencyLevel) -> &'static str {
    match urgency {
        UrgencyLevel::Critical => "text-destructive",
        UrgencyLevel::High => "text-orange-500",
        UrgencyLevel::Warning => "text-amber-500",
        UrgencyLevel::Normal => "text-emerald-500",
    }
}
/// Calculate the remaining seconds until a group becomes eligible for recovery
/// Returns the EARLIEST (minimum) time when any proof in the group can be recovered
fn remaining_until_recovery(proofs: &[StuckProofInfo]) -> Option<u64> {
    proofs
        .iter()
        .filter_map(|p| {
            let timeout = match p.state {
                ProofState::Reserved => RESERVED_TIMEOUT_SECS,
                ProofState::PendingSpent => PENDING_SPENT_TIMEOUT_DEFAULT,
                _ => return None,
            };
            timeout.checked_sub(p.stuck_duration_secs)
        })
        .min()
}
/// Transaction group within the modal
#[component]
fn TransactionGroup(
    unit: String,
    transaction_id: Option<u64>,
    proofs: Vec<StuckProofInfo>,
) -> Element {
    let total: u64 = proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let urgency = proofs
        .iter()
        .map(|p| p.urgency)
        .max()
        .unwrap_or(UrgencyLevel::Normal);
    let can_recover = proofs.iter().any(|p| p.can_recover);
    let icon_color = urgency_color_class(urgency);
    rsx! {
        div { class: "border border-border rounded-xl p-3 bg-muted/30",
            div { class: "flex items-center justify-between mb-2",
                div { class: "flex items-center gap-2",
                    span { class: "{icon_color} inline-flex items-center shrink-0",
                        match urgency {
                            UrgencyLevel::Critical | UrgencyLevel::High => rsx! {
                                AlertTriangleIcon { class: "w-4 h-4".to_string() }
                            },
                            UrgencyLevel::Warning => rsx! {
                                InfoIcon { class: "w-4 h-4".to_string() }
                            },
                            UrgencyLevel::Normal => rsx! {
                                ClockIcon { class: "w-4 h-4".to_string() }
                            },
                        }
                    }
                    span { class: "font-medium text-foreground",
                        if let Some(id) = transaction_id {
                            "Transaction #{id}"
                        } else {
                            "Unknown Transaction"
                        }
                    }
                }
                span { class: "font-mono text-sm tabular-nums", "{format_cashu_amount(total, &unit)}" }
            }
            div { class: "space-y-1 text-sm text-muted-foreground",
                for proof in proofs.iter() {
                    div {
                        key: "{proof.hashed_id}",
                        class: "flex justify-between pl-4",
                        span { class: "font-mono tabular-nums", "{format_cashu_amount(proof.amount, &proof.unit)} - {proof.state:?}" }
                        span { "{format_duration(proof.stuck_duration_secs)}" }
                    }
                }
            }
            div { class: "mt-2 text-xs",
                if can_recover {
                    span { class: "text-emerald-600 dark:text-emerald-400 font-medium", "Eligible for recovery" }
                } else {
                    span { class: "text-muted-foreground",
                        if let Some(remaining) = remaining_until_recovery(&proofs) {
                            "Recovery available in {format_duration(remaining)}"
                        } else {
                            "Recovery pending"
                        }
                    }
                }
            }
        }
    }
}
/// Detailed wallet health modal
#[component]
pub fn WalletHealthModal(open: Signal<bool>, on_close: EventHandler<()>) -> Element {
    let mut refresh_counter = use_signal(|| 0u32);
    let mut snapshot = use_signal(proof_recovery::WalletHealthSnapshot::default);
    let mut is_loading = use_signal(|| false);
    let mut is_recovering = use_signal(|| false);
    let mut busy_send_op = use_signal(|| Option::<uuid::Uuid>::None);
    let mut recovery_result = use_signal(|| Option::<String>::None);

    use_effect(move || {
        let is_open = *open.read();
        let _tick = *refresh_counter.read();
        if !is_open {
            return;
        }
        is_loading.set(true);
        spawn(async move {
            let loaded = proof_recovery::load_wallet_health_snapshot().await;
            snapshot.set(loaded);
            is_loading.set(false);
        });
    });

    let snap = snapshot.read().clone();
    let health: WalletHealthStats = snap.stats.clone();
    let pending_sends = snap.pending_sends.clone();
    let incomplete_saga_count = snap.incomplete_saga_count;
    let loading = *is_loading.read();
    let recovering = *is_recovering.read();
    let busy_op = *busy_send_op.read();
    let result_msg = recovery_result.read().clone();
    let grouped = group_by_transaction(&health.stuck_proofs);
    let has_actionable = health.stuck_count > 0
        || health.pending_count > 0
        || !pending_sends.is_empty()
        || incomplete_saga_count > 0;

    let handle_recover_all = move |_| {
        is_recovering.set(true);
        recovery_result.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind("cashu_wallet_health_recover", async move {
            let result = proof_recovery::run_full_recovery().await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            let msg = if result.recovered_count > 0 {
                if !result.recovered_by_unit.is_empty() || result.recovered_value > 0 {
                    format!(
                        "Recovered {} item(s) ({})",
                        result.recovered_count,
                        format_unit_summary(&result.recovered_by_unit, result.recovered_value),
                    )
                } else {
                    format!("Recovered {} item(s)", result.recovered_count)
                }
            } else if result.spent_count > 0 && result.errors.is_empty() {
                format!(
                    "Cleaned {} spent proof(s) ({})",
                    result.spent_count,
                    format_unit_summary(&result.spent_by_unit, result.spent_value),
                )
            } else if !result.errors.is_empty() {
                let display = if result.errors.len() <= 3 {
                    result.errors.join(", ")
                } else {
                    format!(
                        "{} + {} more",
                        result.errors[..3].join(", "),
                        result.errors.len() - 3,
                    )
                };
                format!("Recovery completed with errors: {}", display)
            } else {
                "All checked — no additional proofs eligible for recovery yet".to_string()
            };
            if let Ok(mut w) = recovery_result.try_write() {
                *w = Some(msg);
            }
            if let Ok(mut w) = refresh_counter.try_write() {
                *w = w.wrapping_add(1);
            }
            if let Ok(mut w) = is_recovering.try_write() {
                *w = false;
            }
        });
    };

    rsx! {
        Modal { open,
            ModalHeader {
                title: "Wallet Health".to_string(),
                on_close: move |_| on_close.call(()),
            }
            ModalBody {
                div { class: "min-w-[320px] max-w-md max-h-[65vh] overflow-y-auto scrollbar-styled pr-1",
                    div { class: "space-y-2 mb-6",
                        {
                            let wallet_bals = WALLET_BALANCES.read().clone();
                            let spendable_units: Vec<(String, u64)> = wallet_bals
                                .by_unit
                                .iter()
                                .filter(|b| b.available > 0)
                                .map(|b| (b.unit.clone(), b.available))
                                .collect();
                            let spendable_display =
                                format_unit_summary(&spendable_units, health.spendable_balance);
                            let pending_display = format_unit_summary(
                                &health.pending_by_unit,
                                health.pending_balance,
                            );
                            let stuck_display =
                                format_unit_summary(&health.stuck_by_unit, health.stuck_balance);
                            rsx! {
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Spendable" }
                                    span { class: "font-mono tabular-nums text-right",
                                        "{spendable_display}"
                                    }
                                }
                                if health.pending_count > 0 {
                                    div { class: "flex justify-between gap-2 text-amber-600 dark:text-amber-400",
                                        span { "Pending ({health.pending_count} proofs)" }
                                        span { class: "font-mono tabular-nums text-right",
                                            "{pending_display}"
                                        }
                                    }
                                }
                                if health.stuck_count > 0 {
                                    div { class: "flex justify-between gap-2 text-destructive",
                                        span { "Stuck ({health.stuck_count} proofs)" }
                                        span { class: "font-mono tabular-nums text-right",
                                            "{stuck_display}"
                                        }
                                    }
                                }
                            }
                        }
                        if incomplete_saga_count > 0 {
                            div { class: "flex justify-between text-xs text-muted-foreground",
                                span { "Active CDK operations" }
                                span { class: "font-mono tabular-nums", "{incomplete_saga_count}" }
                            }
                        }
                    }

                    if !pending_sends.is_empty() {
                        div { class: "space-y-3 mb-6",
                            h3 { class: "font-semibold", "Pending Outbound Sends" }
                            for send in pending_sends.iter() {
                                {
                                    let op_id = send.operation_id;
                                    let mint_for_action = send.mint_url.clone();
                                    let is_bearer = send.is_bearer;
                                    let op_busy = busy_op == Some(op_id) || recovering;
                                    let short_mint = crate::utils::shorten_url(&send.mint_url, 32);
                                    rsx! {
                                        div {
                                            key: "{op_id}",
                                            class: "border border-border rounded-xl p-3 bg-muted/30 space-y-2",
                                            div { class: "flex items-center justify-between gap-2",
                                                div { class: "min-w-0",
                                                    div { class: "font-medium text-sm text-foreground truncate",
                                                        if is_bearer {
                                                            "Unclaimed Bearer Send"
                                                        } else {
                                                            "Pending Locked Send (P2PK / Nutzap)"
                                                        }
                                                    }
                                                    div { class: "text-xs text-muted-foreground truncate",
                                                        "{short_mint} · {format_duration(send.age_secs)} ago"
                                                    }
                                                }
                                                span { class: "font-mono text-sm tabular-nums shrink-0",
                                                    "{format_cashu_amount(send.amount_sats, &send.unit)}"
                                                }
                                            }
                                            if let Some(ref memo) = send.memo {
                                                if !memo.is_empty() {
                                                    div { class: "text-xs text-muted-foreground truncate",
                                                        "Memo: {memo}"
                                                    }
                                                }
                                            }
                                            div { class: "flex justify-end",
                                                if is_bearer {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 text-xs font-medium bg-amber-600 hover:bg-amber-700 text-white rounded-lg disabled:opacity-50 cursor-pointer",
                                                        disabled: op_busy,
                                                        onclick: move |_| {
                                                            let mint = mint_for_action.clone();
                                                            busy_send_op.set(Some(op_id));
                                                            recovery_result.set(None);
                                                            let session_gen = crate::stores::auth_store::session_generation();
                                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                                "cashu_reclaim_bearer_send",
                                                                async move {
                                                                    let res = proof_recovery::reclaim_bearer_send_with_unit(&mint, op_id).await;
                                                                    if !crate::stores::auth_store::session_current(session_gen) {
                                                                        return;
                                                                    }
                                                                    let msg = match res {
                                                                        Ok((amount, unit)) => format!(
                                                                            "Reclaimed {} back into your wallet",
                                                                            format_cashu_amount(amount, &unit)
                                                                        ),
                                                                        Err(e) => format!("Reclaim failed: {}", e),
                                                                    };
                                                                    if let Ok(mut w) = recovery_result.try_write() {
                                                                        *w = Some(msg);
                                                                    }
                                                                    if let Ok(mut w) = refresh_counter.try_write() {
                                                                        *w = w.wrapping_add(1);
                                                                    }
                                                                    if let Ok(mut w) = busy_send_op.try_write() {
                                                                        *w = None;
                                                                    }
                                                                },
                                                            );
                                                        },
                                                        if busy_op == Some(op_id) {
                                                            "Reclaiming..."
                                                        } else {
                                                            "Reclaim Unclaimed Send"
                                                        }
                                                    }
                                                } else {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 text-xs font-medium border border-border hover:bg-accent rounded-lg disabled:opacity-50 cursor-pointer",
                                                        disabled: op_busy,
                                                        onclick: move |_| {
                                                            let mint = mint_for_action.clone();
                                                            busy_send_op.set(Some(op_id));
                                                            recovery_result.set(None);
                                                            let session_gen = crate::stores::auth_store::session_generation();
                                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                                "cashu_check_send_status",
                                                                async move {
                                                                    let res = proof_recovery::check_pending_send_claim_status(&mint, op_id).await;
                                                                    if !crate::stores::auth_store::session_current(session_gen) {
                                                                        return;
                                                                    }
                                                                    let msg = match res {
                                                                        Ok(true) => "Send has been claimed by the recipient.".to_string(),
                                                                        Ok(false) => "Still unclaimed by recipient at mint.".to_string(),
                                                                        Err(e) => format!("Status check failed: {}", e),
                                                                    };
                                                                    if let Ok(mut w) = recovery_result.try_write() {
                                                                        *w = Some(msg);
                                                                    }
                                                                    if let Ok(mut w) = refresh_counter.try_write() {
                                                                        *w = w.wrapping_add(1);
                                                                    }
                                                                    if let Ok(mut w) = busy_send_op.try_write() {
                                                                        *w = None;
                                                                    }
                                                                },
                                                            );
                                                        },
                                                        if busy_op == Some(op_id) {
                                                            "Checking..."
                                                        } else {
                                                            "Check Claim Status"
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

                    if loading && health.stuck_count == 0 && pending_sends.is_empty() {
                        div { class: "text-center text-muted-foreground py-4 text-sm",
                            "Loading wallet health..."
                        }
                    } else if health.stuck_count > 0 {
                        div { class: "space-y-4",
                            h3 { class: "font-semibold", "Stuck Proofs" }
                            for (idx , group) in grouped.iter().enumerate() {
                                {
                                    let group_key = match group.transaction_id {
                                        Some(tx_id) => {
                                            format!("{}_{}_tx_{}", group.mint_url, group.unit, tx_id)
                                        }
                                        None => {
                                            format!("{}_{}_idx_{}", group.mint_url, group.unit, idx)
                                        }
                                    };
                                    rsx! {
                                        TransactionGroup {
                                            key: "{group_key}",
                                            unit: group.unit.clone(),
                                            transaction_id: group.transaction_id,
                                            proofs: group.proofs.clone(),
                                        }
                                    }
                                }
                            }
                        }
                    } else if pending_sends.is_empty() {
                        div { class: "text-center text-muted-foreground py-4", "No stuck proofs" }
                    }
                    if let Some(ref msg) = result_msg {
                        div { class: "mt-4 p-3 bg-muted rounded-lg text-sm", "{msg}" }
                    }
                }
            }
            ModalFooter {
                div { class: "flex justify-between w-full",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50",
                        disabled: recovering || busy_op.is_some() || !has_actionable,
                        onclick: handle_recover_all,
                        if recovering {
                            "Recovering..."
                        } else {
                            "Recover All Eligible"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg hover:bg-accent",
                        onclick: move |_| on_close.call(()),
                        "Close"
                    }
                }
            }
        }
    }
}
