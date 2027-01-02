//! Wallet Health Indicator Component
//!
//! Displays a badge when there are stuck/pending proofs or unswept legacy-seed
//! sats (carried over at zero fee during wallet upgrade) and exposes a per-mint
//! "Sweep now (X sats fee)" panel alongside the stuck-proofs modal trigger.
use crate::components::icons::{AlertTriangleIcon, RefreshIcon};
use crate::stores::cashu::{migration, proof_recovery};
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{format_cashu_amount, format_cashu_amount_short};
/// Inline wallet health indicator shown in the wallet card.
///
/// Shows pending balance, stuck proofs badge (if any), and any remaining
/// legacy-seed carryover balance with an on-demand per-mint sweep action.
#[component]
pub fn WalletHealthIndicator(on_open_modal: EventHandler<()>) -> Element {
    let mut show_sweep_panel = use_signal(|| false);
    let mut sweep_estimates = use_signal(Vec::<migration::MintSweepEstimate>::new);
    let mut sweeping_mint = use_signal(|| Option::<String>::None);
    let mut sweep_feedback = use_signal(|| Option::<String>::None);

    let stats = use_memo(move || {
        let _ = crate::stores::cashu_cdk_bridge::WALLET_BALANCES.read();
        let _ = crate::stores::cashu::WALLET_TOKENS.read();
        proof_recovery::get_wallet_health_stats()
    });
    let unswept = use_memo(move || {
        let _ = crate::stores::cashu::WALLET_TOKENS.read();
        let _ = crate::stores::onboarding::UNSWEPT_LEGACY_SECRETS.read();
        migration::unswept_legacy_stats()
    });
    let unswept_by_unit = use_memo(move || {
        let _ = crate::stores::cashu::WALLET_TOKENS.read();
        let _ = crate::stores::onboarding::UNSWEPT_LEGACY_SECRETS.read();
        migration::unswept_legacy_totals_by_unit()
    });
    let health = stats.read().clone();
    let (unswept_count, unswept_sats) = *unswept.read();
    let unswept_units = unswept_by_unit.read().clone();
    let has_unswept = unswept_count > 0 || unswept_sats > 0 || !unswept_units.is_empty();
    if health.stuck_count == 0 && health.pending_count == 0 && !has_unswept {
        return rsx! {};
    }
    let pending_label = if !health.pending_by_unit.is_empty() {
        health
            .pending_by_unit
            .iter()
            .map(|(u, amt)| format_cashu_amount_short(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        format_cashu_amount_short(health.pending_balance, "sat")
    };
    let unswept_label = if !unswept_units.is_empty() {
        unswept_units
            .iter()
            .map(|(u, amt)| format_cashu_amount(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        format_cashu_amount(unswept_sats, "sat")
    };
    rsx! {
        div { class: "mt-2 space-y-2",
            div { class: "flex flex-wrap items-center gap-2 text-sm",
                if health.pending_count > 0 {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 bg-amber-500/20 hover:bg-amber-500/30 text-yellow-200 rounded-full text-xs font-medium transition cursor-pointer",
                        aria_label: "Open wallet health modal for pending proofs",
                        onclick: move |_| on_open_modal.call(()),
                        span { class: "animate-pulse", aria_hidden: "true", "..." }
                        span { class: "font-mono tabular-nums", "{pending_label} pending" }
                        span { class: "sr-only", "pending balance: {pending_label}" }
                    }
                }
                if health.stuck_count > 0 {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 bg-destructive/25 text-white rounded-full text-xs font-medium hover:bg-destructive/35 transition cursor-pointer",
                        aria_label: "Open stuck proofs modal",
                        onclick: move |_| on_open_modal.call(()),
                        AlertTriangleIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "{health.stuck_count} stuck" }
                    }
                }
                if has_unswept {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 bg-white/15 hover:bg-white/25 text-white rounded-full text-xs transition cursor-pointer",
                        onclick: move |_| {
                            let next = !*show_sweep_panel.peek();
                            show_sweep_panel.set(next);
                            if next {
                                spawn(async move {
                                    let est = migration::estimate_unswept_mint_fees().await;
                                    sweep_estimates.set(est);
                                });
                            }
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "font-mono tabular-nums", "{unswept_label} on legacy seed (rolls on spend)" }
                    }
                }
            }
            if *show_sweep_panel.read() && has_unswept {
                div { class: "rounded-lg bg-black/25 border border-white/15 p-3 space-y-2 text-xs text-white",
                    p { class: "text-white/80",
                        "These proofs carry over at 0 fee and automatically move onto your unified recovery phrase as you spend them. You can also sweep any mint now:"
                    }
                    for est in sweep_estimates.read().iter() {
                        {
                            let mint = est.mint_url.clone();
                            let fee = est.estimated_fee_sats;
                            let bal = est.balance_sats;
                            let is_busy = sweeping_mint.read().as_deref() == Some(mint.as_str());
                            rsx! {
                                div {
                                    key: "{mint}",
                                    class: "flex items-center justify-between gap-2 bg-white/10 rounded px-2.5 py-1.5",
                                    span { class: "truncate", "{mint} ({bal} sats)" }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 rounded bg-white/20 hover:bg-white/30 font-medium shrink-0 disabled:opacity-50",
                                        disabled: is_busy,
                                        onclick: move |_| {
                                            let m = mint.clone();
                                            sweeping_mint.set(Some(m.clone()));
                                            sweep_feedback.set(None);
                                            spawn(async move {
                                                match migration::sweep_legacy_mint_now(&m).await {
                                                    Ok(r) => {
                                                        sweep_feedback.set(Some(format!(
                                                            "Swept {} sats (fee: {} sats)",
                                                            r.output_amount, r.fee_paid
                                                        )));
                                                        let refreshed = migration::estimate_unswept_mint_fees().await;
                                                        sweep_estimates.set(refreshed);
                                                    }
                                                    Err(e) => sweep_feedback.set(Some(format!("Sweep failed: {e}"))),
                                                }
                                                sweeping_mint.set(None);
                                            });
                                        },
                                        if is_busy {
                                            "Sweeping..."
                                        } else if let Some(fee_sats) = fee {
                                            "Sweep now ({fee_sats} sats fee)"
                                        } else {
                                            "Sweep now (fee unknown)"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(msg) = sweep_feedback.read().as_ref() {
                        p { class: "text-white/90", "{msg}" }
                    }
                }
            }
        }
    }
}
