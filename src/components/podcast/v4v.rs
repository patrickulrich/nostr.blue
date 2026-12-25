//! Podcast Value 4 Value (V4V) Component
//!
//! Handles V4V Lightning payments for podcasts with:
//! - Boost payments with custom amounts
//! - Split payments to multiple recipients
//! - Support for both node pubkeys and Lightning Addresses
use crate::components::icons;
use crate::utils::podcast::{ValueBlock, ValueRecipient};
use dioxus::prelude::*;
#[derive(Props, Clone, PartialEq)]
pub struct V4VInfoProps {
    /// The V4V value block
    pub value_block: ValueBlock,
    /// Show detailed recipient breakdown
    #[props(default = false)]
    pub show_details: bool,
}
/// Display V4V payment info for a podcast
#[component]
pub fn V4VInfo(props: V4VInfoProps) -> Element {
    let value_block = &props.value_block;
    if value_block.recipients.is_empty() {
        return rsx! {};
    }
    let suggested = value_block.suggested.unwrap_or(0.0);
    let recipient_count = value_block.recipients.len();
    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center gap-2",
                div { class: "flex items-center gap-1.5 px-2 py-1 rounded-full bg-amber-500/10 text-amber-600 text-xs font-medium",
                    icons::ZapIcon { class: "w-3.5 h-3.5".to_string() }
                    "Value 4 Value"
                }
                if suggested > 0.0 {
                    span { class: "text-xs text-muted-foreground",
                        "Suggested: {suggested as u64} sats/min"
                    }
                }
            }
            if props.show_details {
                V4VRecipientList { recipients: value_block.recipients.clone() }
            } else {
                {
                    let suffix = if recipient_count != 1 { "s" } else { "" };
                    rsx! {
                        div { class: "text-sm text-muted-foreground",
                            "Support {recipient_count} creator{suffix} directly with Lightning"
                        }
                    }
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
pub struct V4VRecipientListProps {
    /// Recipients to display
    pub recipients: Vec<ValueRecipient>,
}
/// Display V4V payment recipients with their splits
#[component]
pub fn V4VRecipientList(props: V4VRecipientListProps) -> Element {
    if props.recipients.is_empty() {
        return rsx! {};
    }
    let total_split: u64 = props
        .recipients
        .iter()
        .try_fold(0u64, |acc, r| acc.checked_add(r.split as u64))
        .unwrap_or(0);
    rsx! {
        div { class: "space-y-2",
            div { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                "Payment Recipients"
            }
            div { class: "space-y-1",
                for (idx , recipient) in props.recipients.iter().enumerate() {
                    RecipientRow {
                        key: "{idx}",
                        recipient: recipient.clone(),
                        total_split,
                    }
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct RecipientRowProps {
    recipient: ValueRecipient,
    total_split: u64,
}
#[component]
fn RecipientRow(props: RecipientRowProps) -> Element {
    let recipient = &props.recipient;
    let percentage = if props.total_split > 0 {
        (recipient.split as f64 / props.total_split as f64 * 100.0).round() as u32
    } else {
        0
    };
    let name = recipient.name.clone().unwrap_or_else(|| {
        let addr = &recipient.address;
        let char_count = addr.chars().count();
        if char_count > 20 {
            let first_8: String = addr.chars().take(8).collect();
            let last_8: String = addr
                .chars()
                .rev()
                .take(8)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            format!("{}...{}", first_8, last_8)
        } else {
            addr.clone()
        }
    });
    let is_lnaddress = recipient.recipient_type == "lnaddress";
    let is_fee = recipient.fee.unwrap_or(false);
    let icon_class = if is_fee {
        "w-4 h-4 text-muted-foreground"
    } else {
        "w-4 h-4 text-amber-500"
    };
    rsx! {
        div { class: "flex items-center gap-2 p-2 rounded-lg bg-muted/50",
            if is_lnaddress {
                icons::AtSignIcon { class: icon_class.to_string() }
            } else {
                icons::ZapIcon { class: icon_class.to_string() }
            }
            div { class: "flex-1 min-w-0",
                span { class: if is_fee { "text-sm text-muted-foreground truncate block" } else { "text-sm font-medium truncate block" },
                    "{name}"
                }
                if is_fee {
                    span { class: "text-xs text-muted-foreground", "(Processing fee)" }
                }
            }
            div { class: "flex items-center gap-1",
                div { class: "w-16 h-1.5 rounded-full bg-muted overflow-hidden",
                    div {
                        class: "h-full bg-amber-500 rounded-full",
                        style: "width: {percentage}%",
                    }
                }
                span { class: "text-xs text-muted-foreground font-mono w-8 text-right",
                    "{percentage}%"
                }
            }
        }
    }
}
