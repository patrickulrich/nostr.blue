//! Bounty Badge Component
//!
//! Displays a bounty amount with lightning icon in compact or full format.
use crate::components::icons;
use crate::utils::format::format_sats_with_separator;
use crate::utils::nip34::BountyStatus;
use dioxus::prelude::*;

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
