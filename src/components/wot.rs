//! Shared decentralized Web-of-Trust UI primitives reused across Home, Photos,
//! Articles, ArticleViewer, PhotoCommentsSheet, and CommentThreadSection.

use crate::components::icons::ShieldIcon;
use crate::stores::social::wot_store::{self, TrustVerdict};
use dioxus::prelude::*;

/// Standardized 1-tap `WoT` / `WoT only` filter toggle pill for open discovery
/// and relay-scoped feeds (Design System §10.B.1).
#[component]
pub fn WotTogglePill(
    active: bool,
    #[props(default = false)] compact: bool,
    #[props(default)] extra_class: String,
    on_toggle: EventHandler<()>,
) -> Element {
    let wot_active = wot_store::is_wot_active();
    let title_text = if wot_active {
        "Filter open feed to your Web of Trust"
    } else {
        "Follow accounts or add NIP-85 providers to activate Web of Trust filtering"
    };
    let state_class = if active {
        "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/35 hover:bg-emerald-500/20 font-semibold"
    } else {
        "bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border-transparent font-medium"
    };
    let label_text: &'static str = if active { "WoT only" } else { "WoT" };

    rsx! {
        button {
            r#type: "button",
            aria_pressed: active,
            title: "{title_text}",
            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs border transition shrink-0 cursor-pointer {state_class} {extra_class}",
            onclick: move |_| on_toggle.call(()),
            ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
            if compact {
                span { class: "hidden sm:inline", "{label_text}" }
                span { class: "sm:hidden", "WoT" }
            } else {
                span { "{label_text}" }
            }
        }
    }
}

/// Quiet O(1) reactive Web-of-Trust micro-cue rendered on open discovery cards
/// and comment/highlight rows ONLY for non-followed trusted authors (2nd-hop
/// mutuals or NIP-85 trusted providers).
///
/// Always silent for `Inactive`, `SelfUser`, `DirectFollow`, `BelowThreshold`,
/// and `OutsideNetwork` so open discovery stays calm and positive.
#[component]
pub fn WotAuthorCue(author_pubkey: String) -> Element {
    let snap = wot_store::get_trust_snapshot_tracked(&author_pubkey);
    let verdict = snap.verdict(wot_store::configured_min_score());
    let (color_class, tooltip) = match verdict {
        TrustVerdict::SecondHop {
            mutual_count,
            score,
            ..
        } => {
            let noun = if mutual_count == 1 { "person" } else { "people" };
            (
                "text-emerald-500/85",
                format!(
                    "In your network · Followed by {mutual_count} {noun} you follow · Score {score}"
                ),
            )
        }
        TrustVerdict::Nip85Trusted { rank } => (
            "text-sky-500/85",
            format!("Trusted via NIP-85 · Rank {rank}"),
        ),
        _ => return rsx! {},
    };

    rsx! {
        span {
            class: "inline-flex items-center shrink-0 {color_class}",
            title: "{tooltip}",
            aria_label: "{tooltip}",
            ShieldIcon { class: "w-3.5 h-3.5".to_string() }
        }
    }
}

/// Deterministic trust-tier rank for sorting comments and NIP-84 highlights
/// (lower is higher priority):
/// `0` = OP / content author, `1` = self, `2` = direct follow,
/// `3` = 2nd-hop network, `4` = NIP-85 trusted, `5` = outside network / inactive.
pub fn wot_author_tier(
    pubkey_hex: &str,
    op_pubkey: Option<&str>,
    my_pubkey: Option<&str>,
) -> u8 {
    if op_pubkey.is_some_and(|op| op.eq_ignore_ascii_case(pubkey_hex)) {
        return 0;
    }
    if my_pubkey.is_some_and(|me| me.eq_ignore_ascii_case(pubkey_hex)) {
        return 1;
    }
    let verdict = wot_store::get_trust_snapshot(pubkey_hex).verdict(wot_store::configured_min_score());
    tier_for_verdict(&verdict)
}

/// Pure verdict-to-tier helper (unit-testable without global state).
pub fn tier_for_verdict(verdict: &TrustVerdict) -> u8 {
    match verdict {
        TrustVerdict::SelfUser => 1,
        TrustVerdict::DirectFollow { .. } => 2,
        TrustVerdict::SecondHop { .. } => 3,
        TrustVerdict::Nip85Trusted { .. } => 4,
        TrustVerdict::BelowThreshold { .. }
        | TrustVerdict::OutsideNetwork
        | TrustVerdict::Inactive => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_tiers_order_trust_monotonically() {
        let self_t = tier_for_verdict(&TrustVerdict::SelfUser);
        let direct_t = tier_for_verdict(&TrustVerdict::DirectFollow {
            mutual_count: 2,
            nip85_rank: None,
        });
        let hop2_t = tier_for_verdict(&TrustVerdict::SecondHop {
            mutual_count: 3,
            score: 40,
            nip85_rank: None,
        });
        let nip85_t = tier_for_verdict(&TrustVerdict::Nip85Trusted { rank: 75 });
        let below_t = tier_for_verdict(&TrustVerdict::BelowThreshold { rank: 10 });
        let outside_t = tier_for_verdict(&TrustVerdict::OutsideNetwork);
        let inactive_t = tier_for_verdict(&TrustVerdict::Inactive);

        assert!(self_t < direct_t);
        assert!(direct_t < hop2_t);
        assert!(hop2_t < nip85_t);
        assert!(nip85_t < below_t);
        assert_eq!(below_t, outside_t);
        assert_eq!(outside_t, inactive_t);
    }

    #[test]
    fn op_and_self_always_outrank_everyone_else() {
        assert_eq!(wot_author_tier("aaaa", Some("AAAA"), Some("bbbb")), 0);
        assert_eq!(wot_author_tier("bbbb", Some("aaaa"), Some("BBBB")), 1);
    }
}
