//! ReviewCard component — displays a NIP-99 / Kind-31555 product review
//! with normalized 0..=5 star ratings, reviewer identity, and semantic badges.

use crate::components::icons::{
    CheckCircleIcon, StarFilledIcon, StarIcon, UserIcon, XCircleIcon,
};
use crate::components::{Nip05Badge, WotAuthorCue};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nip99::ProductReview;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ReviewCardProps {
    pub review: ProductReview,
}

/// Product review card displaying 0..=5 stars and aspect breakdowns (`score * 5.0`).
#[component]
pub fn ReviewCard(props: ReviewCardProps) -> Element {
    let review = &props.review;
    let visibility = crate::stores::social::content_policy::use_metadata_visibility(
        review.event_id.clone(),
        review.reviewer_pubkey.clone(),
        review.created_at,
        review.content.clone(),
    );
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let profile = profiles::get_profile_tracked(&review.reviewer_pubkey);
    let reviewer_name = profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&review.reviewer_pubkey));
    let reviewer_avatar = profile.as_ref().and_then(|p| p.picture.clone());
    let reviewer_nip05 = profile.as_ref().and_then(|p| p.nip05.clone());

    let avg_rating = review.as_stars();
    let full_stars = avg_rating.round().clamp(0.0, 5.0) as usize;
    let recommended = review.thumb_rating >= 0.5;
    let date_str = {
        let secs = review.created_at as i64;
        chrono::DateTime::from_timestamp(secs, 0)
            .map(|d| d.format("%b %d, %Y").to_string())
            .unwrap_or_else(|| "Unknown".to_string())
    };

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl p-4 space-y-3",
            div { class: "flex items-start justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    if let Some(ref pic) = reviewer_avatar {
                        img {
                            src: "{pic}",
                            alt: "{reviewer_name}",
                            class: "w-9 h-9 rounded-full object-cover shrink-0 bg-muted border border-border/60",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-9 h-9 rounded-full bg-muted flex items-center justify-center text-muted-foreground shrink-0",
                            UserIcon { class: "w-4.5 h-4.5" }
                        }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            p { class: "text-sm font-semibold text-foreground truncate", "{reviewer_name}" }
                            WotAuthorCue { author_pubkey: review.reviewer_pubkey.clone() }
                            if let Some(ref n05) = reviewer_nip05 {
                                Nip05Badge {
                                    pubkey: review.reviewer_pubkey.clone(),
                                    nip05: n05.clone(),
                                    show_address: false,
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 mt-0.5",
                            div { class: "flex items-center gap-0.5",
                                for i in 0..5 {
                                    if i < full_stars {
                                        StarFilledIcon { key: "st-{i}", class: "w-3.5 h-3.5 text-amber-500" }
                                    } else {
                                        StarIcon { key: "st-{i}", class: "w-3.5 h-3.5 text-muted-foreground/35" }
                                    }
                                }
                            }
                            span { class: "text-xs text-muted-foreground", "{date_str}" }
                        }
                    }
                }
                if recommended {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 shrink-0",
                        CheckCircleIcon { class: "w-3 h-3" }
                        "Recommended"
                    }
                } else {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-destructive/12 text-destructive shrink-0",
                        XCircleIcon { class: "w-3 h-3" }
                        "Not recommended"
                    }
                }
            }

            if !review.content.is_empty() {
                p { class: "text-sm text-foreground/90 whitespace-pre-wrap leading-relaxed",
                    "{review.content}"
                }
            }

            if review.value_rating.is_some()
                || review.quality_rating.is_some()
                || review.delivery_rating.is_some()
                || review.communication_rating.is_some()
            {
                div { class: "flex flex-wrap gap-1.5 pt-1",
                    if let Some(value) = review.value_rating {
                        span { class: "text-[11px] font-medium bg-muted/70 text-foreground px-2 py-0.5 rounded-lg tabular-nums",
                            {format!("Value: {:.1}/5", (value * 5.0).clamp(0.0, 5.0))}
                        }
                    }
                    if let Some(quality) = review.quality_rating {
                        span { class: "text-[11px] font-medium bg-muted/70 text-foreground px-2 py-0.5 rounded-lg tabular-nums",
                            {format!("Quality: {:.1}/5", (quality * 5.0).clamp(0.0, 5.0))}
                        }
                    }
                    if let Some(delivery) = review.delivery_rating {
                        span { class: "text-[11px] font-medium bg-muted/70 text-foreground px-2 py-0.5 rounded-lg tabular-nums",
                            {format!("Delivery: {:.1}/5", (delivery * 5.0).clamp(0.0, 5.0))}
                        }
                    }
                    if let Some(communication) = review.communication_rating {
                        span { class: "text-[11px] font-medium bg-muted/70 text-foreground px-2 py-0.5 rounded-lg tabular-nums",
                            {format!("Communication: {:.1}/5", (communication * 5.0).clamp(0.0, 5.0))}
                        }
                    }
                }
            }
        }
    }
}
