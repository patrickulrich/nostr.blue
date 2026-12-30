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
    let suggested_sats = value_block.suggested_sats();
    let recipient_count = value_block.recipients.len();
    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center gap-2",
                div { class: "flex items-center gap-1.5 px-2 py-1 rounded-full bg-amber-500/10 text-amber-600 text-xs font-medium",
                    icons::ZapIcon { class: "w-3.5 h-3.5".to_string() }
                    "Value 4 Value"
                }
                if let Some(sats) = suggested_sats {
                    span { class: "text-xs text-muted-foreground",
                        "Suggested: {sats} sats/min"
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
/// Compute effective payout percentage (`0.0..=100.0`) for each V4V recipient
/// per the Podcasting 2.0 `<podcast:valueRecipient>` specification:
///
/// 1. Fee recipients (`fee == Some(true)`) take their `split` as a direct
///    percentage off the top BEFORE non-fee recipients divide the remainder.
///    (If total fee splits exceed 100%, fee recipients are normalized to 100%
///    and non-fee recipients receive 0%.)
/// 2. Non-fee recipients divide the remaining pool (`100.0 - fee_total`)
///    proportionally according to their `split` weights.
pub(crate) fn compute_recipient_percentages(recipients: &[ValueRecipient]) -> Vec<f64> {
    if recipients.is_empty() {
        return Vec::new();
    }
    let fee_total: f64 = recipients
        .iter()
        .filter(|r| r.fee.unwrap_or(false))
        .map(|r| r.split as f64)
        .sum();
    let non_fee_total: f64 = recipients
        .iter()
        .filter(|r| !r.fee.unwrap_or(false))
        .map(|r| r.split as f64)
        .sum();
    let remaining_pool = (100.0 - fee_total).max(0.0);

    recipients
        .iter()
        .map(|r| {
            if r.fee.unwrap_or(false) {
                if fee_total > 100.0 {
                    (r.split as f64 / fee_total) * 100.0
                } else {
                    (r.split as f64).clamp(0.0, 100.0)
                }
            } else if non_fee_total > 0.0 && remaining_pool > 0.0 {
                (r.split as f64 / non_fee_total) * remaining_pool
            } else {
                0.0
            }
        })
        .collect()
}

/// Display V4V payment recipients with their splits
#[component]
pub fn V4VRecipientList(props: V4VRecipientListProps) -> Element {
    if props.recipients.is_empty() {
        return rsx! {};
    }
    let percentages = compute_recipient_percentages(&props.recipients);
    rsx! {
        div { class: "space-y-2",
            div { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                "Payment Recipients"
            }
            div { class: "space-y-1",
                for (idx , (recipient , pct)) in props.recipients.iter().zip(percentages.iter()).enumerate() {
                    RecipientRow {
                        key: "{idx}",
                        recipient: recipient.clone(),
                        percentage: *pct,
                    }
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct RecipientRowProps {
    recipient: ValueRecipient,
    percentage: f64,
}
#[component]
fn RecipientRow(props: RecipientRowProps) -> Element {
    let recipient = &props.recipient;
    let clamped_pct = props.percentage.clamp(0.0, 100.0);
    let percentage_label = if clamped_pct > 0.0 && clamped_pct < 1.0 {
        format!("{:.1}%", clamped_pct)
    } else {
        format!("{}%", clamped_pct.round() as u32)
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
                        style: "width: {clamped_pct:.1}%",
                    }
                }
                span { class: "text-xs text-muted-foreground font-mono w-10 text-right",
                    "{percentage_label}"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipient(name: &str, split: u32, fee: bool) -> ValueRecipient {
        ValueRecipient {
            name: Some(name.to_string()),
            recipient_type: "node".to_string(),
            address: "03abc".to_string(),
            split,
            custom_key: None,
            custom_value: None,
            fee: Some(fee),
        }
    }

    #[test]
    fn fee_recipients_taken_off_top_before_non_fee_proportional_split() {
        // Two equal hosts with split=1 each, plus a 2% fee app recipient.
        // Spec: fee gets 2%, hosts split remaining 98% -> 49% each (NOT 50%/25%/25%).
        let recipients = vec![
            recipient("Host A", 1, false),
            recipient("Host B", 1, false),
            recipient("App Fee", 2, true),
        ];
        let pcts = compute_recipient_percentages(&recipients);
        assert!((pcts[0] - 49.0).abs() < 1e-6);
        assert!((pcts[1] - 49.0).abs() < 1e-6);
        assert!((pcts[2] - 2.0).abs() < 1e-6);

        // 5% + 1% fees = 6% off top; 90/10 split of remaining 94% = 84.6% / 9.4%.
        let recipients2 = vec![
            recipient("Host", 90, false),
            recipient("Producer", 10, false),
            recipient("Hosting", 5, true),
            recipient("Index", 1, true),
        ];
        let pcts2 = compute_recipient_percentages(&recipients2);
        assert!((pcts2[0] - 84.6).abs() < 1e-6);
        assert!((pcts2[1] - 9.4).abs() < 1e-6);
        assert!((pcts2[2] - 5.0).abs() < 1e-6);
        assert!((pcts2[3] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn excessive_fees_normalize_and_never_exceed_100_percent() {
        let recipients = vec![
            recipient("Host", 100, false),
            recipient("Fee A", 60, true),
            recipient("Fee B", 60, true),
        ];
        let pcts = compute_recipient_percentages(&recipients);
        assert_eq!(pcts[0], 0.0);
        assert!((pcts[1] - 50.0).abs() < 1e-6);
        assert!((pcts[2] - 50.0).abs() < 1e-6);
    }
}
