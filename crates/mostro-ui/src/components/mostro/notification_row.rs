//! Single notification row for the Mostro notifications list.

use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, AwardIcon, BellIcon, BoltIcon, CheckCircleIcon,
    ClockIcon, DownloadArrowIcon, FlagIcon, KeyIcon, LockIcon, MessageCircleIcon, ShieldIcon,
    StarFilledIcon, WalletIcon, XCircleIcon,
};
use crate::stores::mostro::notification_store::MostroNotification;
use crate::utils::format;
use dioxus::prelude::*;

/// Styled SVG icon badge keyed on `action_str`. Keeps the Activity feed scannable with zero raw emojis.
fn render_action_badge(action_str: &str) -> Element {
    let (bg_cls, icon) = match action_str {
        "pay-invoice" | "pay-bond-invoice" => (
            "bg-amber-500/12 text-amber-600 dark:text-amber-400",
            rsx! { BoltIcon { class: "w-4 h-4".to_string() } },
        ),
        "add-invoice" | "add-bond-invoice" => (
            "bg-sky-500/12 text-sky-600 dark:text-sky-400",
            rsx! { DownloadArrowIcon { class: "w-4 h-4".to_string() } },
        ),
        "fiat-sent-ok" | "buyer-took-order" => (
            "bg-blue-500/12 text-blue-600 dark:text-blue-400",
            rsx! { ArrowsExchangeIcon { class: "w-4 h-4".to_string() } },
        ),
        "released" | "hold-invoice-payment-settled" | "purchase-completed" => (
            "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
            rsx! { CheckCircleIcon { class: "w-4 h-4".to_string() } },
        ),
        "canceled" | "hold-invoice-payment-canceled" | "admin-canceled" | "bond-slashed" => (
            "bg-destructive/12 text-destructive",
            rsx! { XCircleIcon { class: "w-4 h-4".to_string() } },
        ),
        "cooperative-cancel-initiated-by-you"
        | "cooperative-cancel-initiated-by-peer"
        | "cooperative-cancel-accepted" => (
            "bg-amber-500/12 text-amber-600 dark:text-amber-400",
            rsx! { ClockIcon { class: "w-4 h-4".to_string() } },
        ),
        "dispute-initiated-by-you" | "dispute-initiated-by-peer" | "payment-failed" => (
            "bg-destructive/12 text-destructive",
            rsx! { AlertTriangleIcon { class: "w-4 h-4".to_string() } },
        ),
        "admin-took-dispute" | "admin-settled" | "serbero-handoff" => (
            "bg-amber-500/12 text-amber-600 dark:text-amber-400",
            rsx! { FlagIcon { class: "w-4 h-4".to_string() } },
        ),
        "hold-invoice-payment-accepted" => (
            "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
            rsx! { LockIcon { class: "w-4 h-4".to_string() } },
        ),
        "bond-invoice-accepted"
        | "bond-payout-completed"
        | "cashu-escrow-locked"
        | "cashu-pm-signature" => (
            "bg-purple-500/12 text-purple-600 dark:text-purple-400",
            rsx! { WalletIcon { class: "w-4 h-4".to_string() } },
        ),
        "rate" | "rate-received" => (
            "bg-amber-500/12 text-amber-500",
            rsx! { StarFilledIcon { class: "w-4 h-4".to_string() } },
        ),
        "chat-message" | "ChatMessage" | "dispute-chat-message" | "DisputeChatMessage" => (
            "bg-primary/12 text-primary",
            rsx! { MessageCircleIcon { class: "w-4 h-4".to_string() } },
        ),
        "payer-declared" | "payment-history" => (
            "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
            rsx! { ShieldIcon { class: "w-4 h-4".to_string() } },
        ),
        "reputation-exported" | "reputation-imported" => (
            "bg-primary/12 text-primary",
            rsx! { AwardIcon { class: "w-4 h-4".to_string() } },
        ),
        "trade-pubkey" => (
            "bg-muted text-muted-foreground",
            rsx! { KeyIcon { class: "w-4 h-4".to_string() } },
        ),
        _ => (
            "bg-muted text-muted-foreground",
            rsx! { BellIcon { class: "w-4 h-4".to_string() } },
        ),
    };

    rsx! {
        div { class: "w-9 h-9 rounded-xl flex items-center justify-center shrink-0 {bg_cls}",
            {icon}
        }
    }
}

#[component]
pub fn NotificationRow(n: MostroNotification, on_click: EventHandler<String>) -> Element {
    let unread = n.read_at.is_none();
    let time_label = format::format_relative_time(n.created_at as u64)
        .unwrap_or_else(|| "unknown".to_string());
    let id_for_click = n.id.clone();

    rsx! {
        button {
            r#type: "button",
            class: if unread {
                "w-full text-left p-3.5 rounded-2xl bg-card hover:bg-accent/50 transition flex gap-3 items-start border border-primary/35 cursor-pointer"
            } else {
                "w-full text-left p-3.5 rounded-2xl bg-card/60 hover:bg-accent/50 transition flex gap-3 items-start border border-border/60 cursor-pointer"
            },
            onclick: move |_| on_click.call(id_for_click.clone()),
            {render_action_badge(&n.action_str)}
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        span {
                            class: if unread { "font-semibold text-sm text-foreground truncate" } else { "text-sm font-medium text-foreground/90 truncate" },
                            "{n.title}"
                        }
                        if unread {
                            span { class: "w-2 h-2 rounded-full bg-primary shrink-0", title: "Unread" }
                        }
                    }
                    span { class: "text-[11px] text-muted-foreground shrink-0 tabular-nums",
                        "{time_label}"
                    }
                }
                p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5 leading-relaxed", "{n.body}" }
            }
        }
    }
}
