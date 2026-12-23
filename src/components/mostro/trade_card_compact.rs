use crate::components::icons::{
    AlertTriangleIcon, ArrowRightLineIcon, BitcoinIcon, BoltIcon, CheckCircleIcon, ClockIcon,
    MessageCircleIcon,
};
use crate::components::mostro::trade_status_badge::TradeStatusBadge;
use crate::stores::mostro::{
    chat_log, chat_read_state,
    trade_store::{Trade, TradeRole},
};
use crate::utils::format::format_sats_with_separator;
use crate::utils::time::format_time_ago;
use dioxus::prelude::*;
use nostrblue_mostro::next_step::NextStepTone;

#[derive(Props, Clone, PartialEq)]
pub struct TradeCardCompactProps {
    pub trade: Trade,
    #[props(default = false)]
    pub requires_payer_declaration: bool,
    #[props(default = false)]
    pub show_daemon_badge: bool,
    pub on_click: EventHandler<String>,
}

#[component]
pub fn TradeCardCompact(props: TradeCardCompactProps) -> Element {
    let t = &props.trade;
    let is_buyer = t.is_buyer();
    let (side_cls, side_label) = if is_buyer {
        (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "BUYING BTC",
        )
    } else {
        (
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "SELLING BTC",
        )
    };
    let role_label = match t.role {
        TradeRole::Taker => "Taker",
        TradeRole::Maker => "Maker",
    };

    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let step = t.next_step(now_secs, props.requires_payer_declaration);
    let step_label = step.short_label();
    let is_action = step.is_user_action();
    let step_pill_cls = match step.tone() {
        NextStepTone::ActionRequired => "bg-primary/12 text-primary border-primary/30",
        NextStepTone::Urgent => {
            "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/35"
        }
        NextStepTone::Dispute => "bg-destructive/12 text-destructive border-destructive/30",
        NextStepTone::Completed => {
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/25"
        }
        NextStepTone::Waiting | NextStepTone::Closed => {
            "bg-muted/70 text-muted-foreground border-border/70"
        }
    };

    let unread_chat = {
        let msgs = chat_log::load_chat_messages(&t.order_id);
        let mut total = chat_read_state::unread_count(&t.order_id, chat_read_state::PEER, &msgs);
        if let Some(ref did) = t.dispute_id {
            let dmsgs: Vec<chat_log::ChatMsg> = chat_log::load_dispute_chat_messages(did)
                .into_iter()
                .map(chat_log::DisputeChatMsg::into_chat_msg)
                .collect();
            total += chat_read_state::unread_count(did, chat_read_state::DISPUTE, &dmsgs);
        }
        total
    };

    let amount_label = if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
        nostrblue_mostro::scruple::format_xsl_display(&t.fiat_amount)
    } else {
        format!("{} {}", t.fiat_amount, t.fiat_code)
    };

    let card_border = if step.is_urgent() {
        "border-amber-500/45 hover:border-amber-500/70"
    } else if is_action {
        "border-primary/40 hover:border-primary/70"
    } else {
        "border-border hover:border-primary/40"
    };

    rsx! {
        button {
            r#type: "button",
            class: "w-full text-left p-4 bg-card border {card_border} rounded-2xl hover:bg-accent/35 transition space-y-2.5 cursor-pointer",
            onclick: {
                let order_id = t.order_id.clone();
                move |_| (props.on_click)(order_id.clone())
            },
            // Row 1: Side, Amount, Status & Timestamp
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2 min-w-0 flex-wrap",
                    span { class: "px-2 py-0.5 text-[10px] font-bold rounded-full {side_cls}",
                        "{side_label}"
                    }
                    span { class: "text-sm font-bold text-foreground tabular-nums truncate",
                        "{amount_label}"
                    }
                    span { class: "text-xs text-muted-foreground", "· {role_label}" }
                    if t.parent_order_id.is_some() || t.child_order_id.is_some() {
                        span { class: "px-1.5 py-0.5 text-[10px] font-medium rounded-full bg-muted text-muted-foreground",
                            "Range Slice"
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    if unread_chat > 0 {
                        span {
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-bold bg-primary text-primary-foreground tabular-nums",
                            title: "{unread_chat} unread chat message(s)",
                            MessageCircleIcon { class: "w-3 h-3".to_string() }
                            "{unread_chat}"
                        }
                    }
                    TradeStatusBadge { status: t.status }
                    span { class: "text-[11px] text-muted-foreground tabular-nums",
                        {format_time_ago(t.updated_at as u64)}
                    }
                }
            }

            // Row 2: Next-step guidance pill + sats + payment methods
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-semibold border {step_pill_cls}",
                        match step.tone() {
                            NextStepTone::Urgent | NextStepTone::Dispute => rsx! {
                                AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                            },
                            NextStepTone::ActionRequired => rsx! {
                                BoltIcon { class: "w-3 h-3 shrink-0".to_string() }
                            },
                            NextStepTone::Completed => rsx! {
                                CheckCircleIcon { class: "w-3 h-3 shrink-0".to_string() }
                            },
                            NextStepTone::Waiting | NextStepTone::Closed => rsx! {
                                ClockIcon { class: "w-3 h-3 shrink-0".to_string() }
                            },
                        }
                        "{step_label}"
                    }
                    if let Some(sats) = t.sats_amount.filter(|&s| s > 0) {
                        span { class: "inline-flex items-center gap-1 text-xs font-mono text-muted-foreground tabular-nums",
                            BitcoinIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                            "{format_sats_with_separator(sats as u64)} sats"
                        }
                    }
                    if props.show_daemon_badge && !t.daemon_pubkey.is_empty() {
                        span { class: "px-2 py-0.5 rounded-full bg-muted text-[10px] font-mono text-muted-foreground",
                            "{crate::utils::format::truncate_pubkey(&t.daemon_pubkey)}"
                        }
                    }
                }
                span { class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground",
                    if let Some(pm) = t.payment_methods.first() {
                        span { class: "hidden sm:inline truncate max-w-[140px]", "{pm}" }
                    }
                    ArrowRightLineIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                }
            }
        }
    }
}
