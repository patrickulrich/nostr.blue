//! Subtle, dismissible flat top bar surfacing urgent active Mostro trades
//! that need user action while the user is browsing other parts of the app.

use crate::components::icons::{AlertTriangleIcon, ArrowRightLineIcon, XIcon};
use crate::stores::mostro::trade_store::{self, Trade};
use dioxus::prelude::*;

pub(crate) fn is_urgent_for_user(trade: &Trade) -> Option<String> {
    let now = crate::platform::timestamp::now_secs() as i64;
    let requires_payer = if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::mostro::node_config::resolve_daemon_for_trade(trade)
            .ok()
            .and_then(|d| d.config.payer_declaration_required)
            .unwrap_or(false)
    } else {
        false
    };
    let step = trade.next_step(now, requires_payer);
    step.is_urgent().then(|| step.short_label())
}

#[component]
pub fn MostroUrgentTradeBanner() -> Element {
    let route_path = router().full_route_string();
    let mut dismissed_keys = use_signal(std::collections::HashSet::<String>::new);
    let mut tick = use_signal(|| 0u64);

    // Periodic 30s tick so time-sensitive deadlines (bond claims, hold-invoice
    // urgency) re-evaluate while the banner stays mounted.
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(30)).await;
            let next = tick.peek().wrapping_add(1);
            tick.set(next);
        }
    });
    let _ = *tick.read();

    // Already on My Trades where urgent trades lead the page.
    let path_only = route_path.split('?').next().unwrap_or(&route_path);
    if path_only == "/mostro/trades" || path_only == "/p2p/trades" {
        return rsx! {};
    }

    let current_open_order = path_only
        .strip_prefix("/mostro/trade/")
        .or_else(|| path_only.strip_prefix("/p2p/trade/"))
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());

    let all_urgent: Vec<(Trade, String, String)> = trade_store::all_trades()
        .into_iter()
        .filter_map(|t| {
            let prompt = is_urgent_for_user(&t)?;
            let key = format!(
                "{}:{:?}:{}:{}:{:?}",
                t.order_id, t.status, t.needs_bond_payout, t.payer_declared_by_me, t.cancel_initiator
            );
            Some((t, prompt, key))
        })
        .filter(|(t, _, key)| {
            current_open_order.as_deref() != Some(t.order_id.as_str())
                && !dismissed_keys.read().contains(key)
        })
        .collect();

    let Some((trade, prompt, key)) = all_urgent.first().cloned() else {
        return rsx! {};
    };
    let extra_count = all_urgent.len().saturating_sub(1);

    let nav = navigator();
    let target_order_id = trade.order_id.clone();

    rsx! {
        div { class: "border-b border-amber-500/30 bg-background/95 shadow-sm lg:shadow-none backdrop-blur-md text-xs",
            div { class: "bg-amber-500/10 px-3 sm:px-4 py-2 flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0 flex-1",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                    div { class: "min-w-0 flex flex-wrap items-baseline gap-x-1.5 gap-y-0.5",
                        span { class: "font-semibold text-amber-800 dark:text-amber-300 shrink-0",
                            if extra_count > 0 {
                                {format!("Active Trades (+{extra_count})")}
                            } else {
                                "Active Trade"
                            }
                        }
                        span { class: "text-foreground truncate",
                            "{prompt} · {trade.fiat_amount} {trade.fiat_code}"
                        }
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-600 hover:bg-amber-700 text-white font-medium transition cursor-pointer",
                        onclick: move |_| {
                            let _ = nav.push(crate::route_paths::mostro_trade_detail(&(target_order_id.clone())));
                        },
                        span { "Open" }
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    button {
                        r#type: "button",
                        class: "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        title: "Dismiss",
                        "aria-label": "Dismiss active trade banner",
                        onclick: move |_| {
                            dismissed_keys.write().insert(key.clone());
                        },
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::mostro::trade_store::{CancelInitiator, TradeRole, TradeStatus};

    fn sample_trade(role: TradeRole, status: TradeStatus) -> Trade {
        let mut t = Trade::new_pending_at(
            1_700_000_000,
            "11111111-1111-1111-1111-111111111111".to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            role,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            0.0,
            vec!["Strike".to_string()],
            Some(1),
        );
        t.status = status;
        t
    }

    #[test]
    fn urgent_banner_gates_bonds_by_role_and_surfaces_unclaimed_bond_payouts() {
        assert!(is_urgent_for_user(&sample_trade(TradeRole::Maker, TradeStatus::WaitingMakerBond)).is_some());
        assert!(is_urgent_for_user(&sample_trade(TradeRole::Taker, TradeStatus::WaitingMakerBond)).is_none());
        assert!(is_urgent_for_user(&sample_trade(TradeRole::Taker, TradeStatus::WaitingTakerBond)).is_some());
        assert!(is_urgent_for_user(&sample_trade(TradeRole::Maker, TradeStatus::WaitingTakerBond)).is_none());

        let mut terminal_bond = sample_trade(TradeRole::Taker, TradeStatus::CanceledByAdmin);
        terminal_bond.needs_bond_payout = true;
        assert!(is_urgent_for_user(&terminal_bond).is_some());
        terminal_bond.bond_payout_accepted = true;
        assert!(is_urgent_for_user(&terminal_bond).is_none());

        let mut cancel_self = sample_trade(TradeRole::Maker, TradeStatus::CancelPending);
        cancel_self.cancel_initiator = Some(CancelInitiator::User);
        assert!(is_urgent_for_user(&cancel_self).is_none());
        cancel_self.cancel_initiator = Some(CancelInitiator::Peer);
        assert!(is_urgent_for_user(&cancel_self).is_some());
    }
}
