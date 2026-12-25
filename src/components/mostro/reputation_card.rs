//! Reputation card component for Mostro counterparty reputation.
//!
//! Phase 8: displays a star rating, total reviews count, and reputation
//! score from the kind 38384 rating event cache (`mostro::ratings::RATINGS`).
//!
//! Mounted on the trade detail page (counterparty reputation) and on the
//! take screen (before committing to a trade).

use crate::components::icons::StarFilledIcon;
use dioxus::prelude::*;

/// Props for the reputation card.
#[derive(Props, Clone, PartialEq)]
pub struct ReputationCardProps {
    /// Hex master pubkey of the user whose reputation to display.
    pub pubkey_hex: String,
}

/// A compact reputation card showing stars, rating, and review count.
///
/// Reads from `mostro::ratings::RATINGS` (populated by kind 38384
/// subscriptions). If no rating is cached, renders a neutral "No
/// reputation data" message.
#[component]
pub fn ReputationCard(props: ReputationCardProps) -> Element {
    let rating = crate::stores::mostro::ratings::get_rating_tracked(&props.pubkey_hex);

    if let Some(r) = rating {
        let rating_display = format!("{:.1}", r.total_rating);
        let reviews = r.total_reviews;
        rsx! {
            div { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 bg-accent/40 border border-border/70 rounded-xl",
                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                span { class: "text-xs font-semibold tabular-nums text-foreground", "{rating_display}" }
                span { class: "text-xs text-muted-foreground tabular-nums",
                    "({reviews} {reviews_count_word(reviews)})"
                }
            }
        }
    } else {
        rsx! {
            div { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 bg-muted/40 border border-border/60 rounded-xl",
                span { class: "text-xs text-muted-foreground", "No reputation data yet" }
            }
        }
    }
}

fn reviews_count_word(n: u64) -> &'static str {
    if n == 1 { "review" } else { "reviews" }
}
