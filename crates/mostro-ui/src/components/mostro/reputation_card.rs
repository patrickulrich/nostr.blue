//! Reputation card component for Mostro counterparty reputation.
//!
//! Phase 8: displays a star rating, total reviews count, and reputation
//! score from the kind 38384 rating event cache (`mostro::ratings::RATINGS`).
//!
//! Mounted on the trade detail page (counterparty reputation) and on the
//! take screen (before committing to a trade).

use crate::components::icons::{ShieldIcon, StarFilledIcon};
use crate::stores::mostro::i18n;
use dioxus::prelude::*;

/// Props for the reputation card.
#[derive(Props, Clone, PartialEq)]
pub struct ReputationCardProps {
    /// Hex master pubkey of the user whose reputation to display.
    pub pubkey_hex: String,
    /// True while a kind-38384 rating fetch is still in flight.
    #[props(default = false)]
    pub loading: bool,
    /// True when the trade runs in Full Privacy Mode (ephemeral key, no persistent history).
    #[props(default = false)]
    pub privacy_mode: bool,
}

/// A compact reputation card showing stars, rating, and review count.
///
/// Reads from `mostro::ratings::RATINGS` (populated by kind 38384
/// subscriptions). Distinguishes loading, Full Privacy, and 0-review states.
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
    } else if props.loading {
        rsx! {
            div { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 bg-muted/40 border border-border/60 rounded-xl",
                span { class: "inline-block w-3 h-3 border-2 border-muted-foreground/40 border-t-primary rounded-full animate-spin" }
                span { class: "text-xs text-muted-foreground", "Checking reputation…" }
            }
        }
    } else if props.privacy_mode {
        rsx! {
            div { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 bg-muted/40 border border-border/60 rounded-xl",
                ShieldIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                span { class: "text-xs text-muted-foreground", "Privacy mode (no public history)" }
            }
        }
    } else {
        rsx! {
            div { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 bg-muted/40 border border-border/60 rounded-xl",
                span { class: "text-xs text-muted-foreground", {i18n::tr("mostro.no_reputation")} }
            }
        }
    }
}

fn reviews_count_word(n: u64) -> &'static str {
    if n == 1 { "review" } else { "reviews" }
}
