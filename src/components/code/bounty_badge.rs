//! Bounty Badge Component
//!
//! Displays a bounty amount with lightning icon in compact or full format.
use crate::components::icons;
use crate::utils::format::format_sats_with_separator;
use crate::utils::nip34::BountyStatus;
use dioxus::prelude::*;

/// Display a bounty amount badge with lightning bolt
#[component]
pub fn BountyBadge(amount: u64, #[props(default = false)] compact: bool) -> Element {
    rsx! {
        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-400 text-xs font-medium",
            icons::BoltIcon { class: "w-3 h-3 shrink-0".to_string() }
            if compact {
                "{format_bounty_amount(amount)}"
            } else {
                "{format_sats_with_separator(amount)} sats bounty"
            }
        }
    }
}

#[allow(dead_code)]
fn format_bounty_amount(amount: u64) -> String {
    if amount >= 1_000_000 {
        let val = format!("{:.1}", amount as f64 / 1_000_000.0);
        let val = val.trim_end_matches(".0");
        format!("{val}M")
    } else if amount >= 1_000 {
        let raw = amount as f64 / 1_000.0;
        if raw >= 999.95 {
            let val = format!("{:.1}", amount as f64 / 1_000_000.0);
            let val = val.trim_end_matches(".0");
            format!("{val}M")
        } else {
            let val = format!("{:.1}", raw);
            let val = val.trim_end_matches(".0");
            format!("{val}K")
        }
    } else {
        amount.to_string()
    }
}

/// Display a bounty amount badge with status indicator
#[component]
pub fn BountyStatusBadge(amount: u64, status: BountyStatus) -> Element {
    let (bg_class, text_class) = match status {
        BountyStatus::Pending => ("bg-amber-500/15", "text-amber-700 dark:text-amber-400"),
        BountyStatus::Claimed => ("bg-blue-500/15", "text-blue-700 dark:text-blue-400"),
        BountyStatus::Paying => ("bg-purple-500/15", "text-purple-700 dark:text-purple-400"),
        BountyStatus::Paid => ("bg-emerald-500/15", "text-emerald-700 dark:text-emerald-400"),
        BountyStatus::Cancelled => ("bg-muted", "text-muted-foreground"),
    };
    let label = status.label();
    rsx! {
        span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full {bg_class} {text_class} text-xs font-medium",
            icons::BoltIcon { class: "w-3 h-3 shrink-0".to_string() }
            "{format_sats_with_separator(amount)} sats"
            span { class: "opacity-60", "·" }
            "{label}"
        }
    }
}
