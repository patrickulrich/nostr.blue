//! Nutzap Inbox Component
//!
//! Displays pending and received nutzaps with redemption controls.
use crate::components::icons::{RefreshIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::utils::{format::format_npub_short, shorten_url};
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, format_cashu_amount_short, normalize_cashu_unit,
};
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::BTreeMap;
use std::time::Duration;
#[component]
pub fn NutzapInbox(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let nutzap_enabled = *cashu::NUTZAP_ENABLED.read();
    let mut redeeming_ids = use_signal(std::collections::HashSet::<String>::new);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut success_message = use_signal(|| Option::<String>::None);
    let mut is_redeeming_all = use_signal(|| false);
    let mut is_refreshing = use_signal(|| false);
    let toast = consume_toast();
    let on_refresh = move |_| {
        if *is_refreshing.read() {
            return;
        }
        is_refreshing.set(true);
        error_message.set(None);
        success_message.set(None);
        spawn(async move {
            match cashu::fetch_pending_nutzaps().await {
                Ok(count) => {
                    if count > 0 {
                        success_message.set(Some(format!("Found {} new nutzaps", count)));
                    } else {
                        success_message.set(Some("No new nutzaps found".to_string()));
                    }
                }
                Err(e) => {
                    error_message.set(Some(format!("Refresh failed: {}", e)));
                }
            }
            is_refreshing.set(false);
        });
    };
    let mut on_redeem = move |event_id: String, unit: String| {
        let event_id_clone = event_id.clone();
        let norm_unit = normalize_cashu_unit(&unit);
        redeeming_ids.write().insert(event_id.clone());
        error_message.set(None);
        success_message.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_redeem_nutzap", async move {
            let outcome = cashu::redeem_nutzap(&event_id_clone).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(result) => {
                    let msg = format!("Redeemed {}!", format_cashu_amount(result.amount, &norm_unit));
                    let mounted = success_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    if !mounted {
                        toast_api.success(msg, ToastOptions::new().duration(Duration::from_secs(4)));
                    }
                }
                Err(e) => {
                    let msg = format!("Redemption failed: {}", e);
                    let mounted = error_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    if !mounted {
                        toast_api.error(msg, ToastOptions::new().duration(Duration::from_secs(5)));
                    }
                }
            }
            if let Ok(mut w) = redeeming_ids.try_write() {
                w.remove(&event_id_clone);
            }
        });
    };
    let on_redeem_all = move |_| {
        if *is_redeeming_all.peek() {
            return;
        }
        // Include retryable Failed entries alongside Pending entries so users can
        // recover transient network failures in one click.
        let redeemable: Vec<(String, String)> = cashu::PENDING_NUTZAPS
            .read()
            .iter()
            .filter(|n| {
                matches!(
                    n.status,
                    cashu::NutzapStatus::Pending | cashu::NutzapStatus::Failed(_)
                )
            })
            .map(|n| (n.event_id.clone(), normalize_cashu_unit(&n.unit)))
            .collect();
        if redeemable.is_empty() {
            return;
        }
        error_message.set(None);
        success_message.set(None);
        is_redeeming_all.set(true);
        for (event_id, _) in &redeemable {
            redeeming_ids.write().insert(event_id.clone());
        }
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_redeem_all_nutzaps", async move {
            let mut success_count = 0u32;
            let mut error_count = 0u32;
            let mut redeemed_by_unit: BTreeMap<String, u64> = BTreeMap::new();
            for (event_id, unit) in redeemable {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match cashu::redeem_nutzap(&event_id).await {
                    Ok(result) => {
                        success_count += 1;
                        let entry = redeemed_by_unit.entry(unit).or_insert(0);
                        *entry = entry.saturating_add(result.amount);
                    }
                    Err(e) => {
                        log::error!("Failed to redeem {}: {}", event_id, e);
                        error_count += 1;
                    }
                }
                if let Ok(mut w) = redeeming_ids.try_write() {
                    w.remove(&event_id);
                }
                crate::platform::timer::sleep_ms(100).await;
            }
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            let summary_totals = format_unit_totals(&redeemed_by_unit);
            if error_count == 0 {
                let msg = format!(
                    "Redeemed {} nutzaps ({} total)",
                    success_count, summary_totals,
                );
                let mounted = success_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                if !mounted {
                    toast_api.success(msg, ToastOptions::new().duration(Duration::from_secs(4)));
                }
            } else {
                let msg = format!(
                    "Redeemed {}/{} nutzaps ({}). {} failed.",
                    success_count,
                    success_count + error_count,
                    summary_totals,
                    error_count,
                );
                let mounted = error_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                if !mounted {
                    toast_api.warning(msg, ToastOptions::new().duration(Duration::from_secs(5)));
                }
            }
            if let Ok(mut w) = is_redeeming_all.try_write() {
                *w = false;
            }
        });
    };
    let pending_nutzaps = cashu::PENDING_NUTZAPS.read().clone();
    let pending_totals_by_unit = cashu::pending_nutzap_totals_by_unit();
    let pending_totals_str = if pending_totals_by_unit.is_empty() {
        "0 sats".to_string()
    } else {
        pending_totals_by_unit
            .iter()
            .map(|(u, amt)| format_cashu_amount(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let pending_count = pending_nutzaps
        .iter()
        .filter(|n| matches!(n.status, cashu::NutzapStatus::Pending))
        .count();
    let redeemable_count = pending_nutzaps
        .iter()
        .filter(|n| {
            matches!(
                n.status,
                cashu::NutzapStatus::Pending | cashu::NutzapStatus::Failed(_)
            )
        })
        .count();
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[80vh] overflow-hidden flex flex-col".to_string(),
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                div {
                    DialogTitle { class: "text-xl font-bold", "Nutzap Inbox" }
                    if pending_count > 0 {
                        p { class: "text-sm text-muted-foreground font-mono tabular-nums",
                            "{pending_count} pending ({pending_totals_str})"
                        }
                    }
                }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-accent rounded-full transition cursor-pointer disabled:opacity-50",
                        disabled: *is_refreshing.read(),
                        onclick: on_refresh,
                        aria_label: "Refresh nutzaps",
                        title: "Refresh",
                        RefreshIcon {
                            class: if *is_refreshing.read() {
                                "w-4 h-4 animate-spin".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close",
                        class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            div { class: "flex-1 overflow-y-auto scrollbar-styled p-6 space-y-4",
                if !nutzap_enabled {
                    div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-4 text-center",
                        p { class: "text-sm font-medium text-amber-700 dark:text-amber-300 mb-1",
                            "Nutzap receiving is not enabled"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Enable nutzaps in settings to receive tips."
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-3",
                        p { class: "text-sm text-destructive", "{msg}" }
                    }
                }
                if let Some(msg) = success_message.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-3",
                        p { class: "text-sm text-emerald-700 dark:text-emerald-300",
                            "{msg}"
                        }
                    }
                }
                if pending_nutzaps.is_empty() {
                    div { class: "text-center py-12 text-muted-foreground",
                        p { class: "text-lg mb-2", "No nutzaps yet" }
                        p { class: "text-sm",
                            "When someone sends you a nutzap, it will appear here"
                        }
                    }
                }
                for nutzap in pending_nutzaps.iter() {
                    {
                        let is_redeeming = redeeming_ids.read().contains(&nutzap.event_id);
                        let event_id = nutzap.event_id.clone();
                        let nutzap_unit = normalize_cashu_unit(&nutzap.unit);
                        // Redeem is offered for Pending AND Failed entries:
                        // `redeem_nutzap` works on any `PENDING_NUTZAPS`
                        // entry regardless of status, and a Failed nutzap
                        // (transient network error, misclassified error)
                        // previously had no retry path — just a dead red
                        // badge.
                        let can_redeem = matches!(
                            nutzap.status,
                            cashu::NutzapStatus::Pending | cashu::NutzapStatus::Failed(_)
                        );
                        rsx! {
                            div { key: "{nutzap.event_id}", class: "bg-accent/50 rounded-lg p-4 space-y-3",
                                div { class: "flex items-center justify-between",
                                    div { class: "flex items-center gap-2",
                                        span { class: "text-2xl font-bold text-orange-500 font-mono tabular-nums",
                                            "{format_cashu_amount(nutzap.amount, &nutzap_unit)}"
                                        }
                                    }
                                    match &nutzap.status {
                                        cashu::NutzapStatus::Pending => rsx! {
                                            span { class: "px-2 py-0.5 bg-amber-500/12 border border-amber-500/20 text-amber-700 dark:text-amber-300 rounded-full text-xs font-medium",
                                                "Pending"
                                            }
                                        },
                                        cashu::NutzapStatus::Redeeming => rsx! {
                                            span { class: "px-2 py-0.5 bg-blue-500/12 border border-blue-500/20 text-blue-600 dark:text-blue-400 rounded-full text-xs font-medium animate-pulse",
                                                "Redeeming..."
                                            }
                                        },
                                        cashu::NutzapStatus::Redeemed => rsx! {
                                            span { class: "px-2 py-0.5 bg-emerald-500/12 border border-emerald-500/20 text-emerald-700 dark:text-emerald-300 rounded-full text-xs font-medium",
                                                "Redeemed"
                                            }
                                        },
                                        cashu::NutzapStatus::Failed(err) => rsx! {
                                            span {
                                                class: "px-2 py-0.5 bg-destructive/12 border border-destructive/20 text-destructive rounded-full text-xs font-medium",
                                                title: "{err}",
                                                "Failed"
                                            }
                                        },
                                    }
                                }
                                div { class: "text-sm space-y-1",
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "From:" }
                                        span { class: "font-mono text-xs", {format_npub_short(&nutzap.sender_pubkey)} }
                                    }
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Mint:" }
                                        span { class: "font-mono text-xs", {shorten_url(&nutzap.mint_url, 25)} }
                                    }
                                    if let Some(comment) = &nutzap.comment {
                                        div { class: "pt-2 border-t border-border/50",
                                            p { class: "text-sm italic text-muted-foreground", "\"{comment}\"" }
                                        }
                                    }
                                    if let Some(target_id) = &nutzap.target_event_id {
                                        div { class: "text-xs text-muted-foreground font-mono", "Nutzap for: {crate::utils::format::safe_slice(target_id, 12)}…" }
                                    }
                                }
                                if can_redeem {
                                    button {
                                        class: if is_redeeming { "w-full px-4 py-2 bg-orange-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "w-full px-4 py-2 bg-orange-500 hover:bg-orange-600 text-white font-semibold rounded-lg transition" },
                                        disabled: is_redeeming,
                                        onclick: move |_| on_redeem(event_id.clone(), nutzap_unit.clone()),
                                        if is_redeeming {
                                            "Redeeming..."
                                        } else {
                                            "Redeem"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| on_close.call(()),
                    "Close"
                }
                if redeemable_count > 1 {
                    button {
                        class: if *is_redeeming_all.read() { "flex-1 px-4 py-3 bg-orange-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-orange-500 hover:bg-orange-600 text-white font-semibold rounded-lg transition" },
                        disabled: *is_redeeming_all.read(),
                        onclick: on_redeem_all,
                        if *is_redeeming_all.read() {
                            "Redeeming All..."
                        } else {
                            "Redeem All ({redeemable_count})"
                        }
                    }
                }
            }
        }
    }
}
/// Format a map of `(unit -> minor_amount)` canonically without cross-unit addition.
fn format_unit_totals(by_unit: &BTreeMap<String, u64>) -> String {
    let mut entries: Vec<(String, u64)> = by_unit
        .iter()
        .filter(|(_, amt)| **amt > 0)
        .map(|(u, amt)| (u.clone(), *amt))
        .collect();
    entries.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    if entries.is_empty() {
        "0 sats".to_string()
    } else {
        entries
            .iter()
            .map(|(u, amt)| format_cashu_amount(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Small badge component for showing nutzap count in wallet UI
///
/// Accepts optional pre-fetched count/value to avoid redundant signal reads.
#[component]
pub fn NutzapBadge(
    /// Pre-fetched nutzap count (if None, fetches from signal)
    count: Option<usize>,
    /// Pre-fetched nutzap value (if None, fetches multi-unit totals from signal)
    value: Option<u64>,
) -> Element {
    let count = count.unwrap_or_else(cashu::pending_nutzap_count);
    if count == 0 {
        return rsx! {};
    }
    let summary_label = if let Some(v) = value {
        format_cashu_amount_short(v, "sat")
    } else {
        let by_unit = cashu::pending_nutzap_totals_by_unit();
        if by_unit.is_empty() {
            format_cashu_amount_short(cashu::pending_nutzap_value(), "sat")
        } else {
            by_unit
                .iter()
                .map(|(u, amt)| format_cashu_amount_short(*amt, u))
                .collect::<Vec<_>>()
                .join(" · ")
        }
    };
    rsx! {
        div { class: "inline-flex items-center gap-1 px-2 py-0.5 bg-orange-500/12 border border-orange-500/20 text-orange-700 dark:text-orange-300 rounded-full text-xs font-medium",
            span {
                if count != 1 {
                    "{count} nutzaps"
                } else {
                    "{count} nutzap"
                }
            }
            span { class: "text-orange-500 font-mono tabular-nums", "({summary_label})" }
        }
    }
}
