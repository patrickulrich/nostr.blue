//! Community & Personal NIP-84 Highlights rail / sheet for `ArticleViewer`.
//!
//! When Web of Trust is active, exposes `All | Network | Mine`, orders `All`
//! highlights by trust tier (`Mine → Direct Follow → 2nd-hop / NIP-85 → Others`),
//! displays quiet `WotAuthorCue` badges, and surfaces follow-authored NIP-56
//! report warnings.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{HighlighterIcon, ShieldIcon};
use crate::components::wot::wot_author_tier;
use crate::components::{NoteFollowReportBanner, UserAvatar, WotAuthorCue};
use crate::hooks::use_author_metadata;
use crate::stores::auth_store;
use crate::stores::social::wot_store;
use crate::utils::nip84::{Highlight, HighlightColor};
use crate::utils::{format_relative_time_or, is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum HighlightsFilter {
    #[default]
    All,
    Network,
    Mine,
}

/// Filter and trust-sort NIP-84 highlights using the viewer's active WoT graph.
pub(super) fn filter_and_sort_highlights(
    highlights: &[Highlight],
    filter: HighlightsFilter,
    my_pubkey: Option<&str>,
    wot_active: bool,
) -> Vec<Highlight> {
    filter_and_sort_highlights_with(
        highlights,
        filter,
        my_pubkey,
        wot_active,
        wot_store::is_known_or_trusted,
        |pk, me| wot_author_tier(pk, None, me),
    )
}

fn filter_and_sort_highlights_with<FKnown, FTier>(
    highlights: &[Highlight],
    filter: HighlightsFilter,
    my_pubkey: Option<&str>,
    wot_active: bool,
    is_known: FKnown,
    author_tier: FTier,
) -> Vec<Highlight>
where
    FKnown: Fn(&str) -> bool,
    FTier: Fn(&str, Option<&str>) -> u8,
{
    let mut out: Vec<Highlight> = match filter {
        HighlightsFilter::All => highlights.to_vec(),
        HighlightsFilter::Network => {
            if !wot_active {
                highlights.to_vec()
            } else {
                highlights
                    .iter()
                    .filter(|h| {
                        my_pubkey.is_some_and(|me| me.eq_ignore_ascii_case(&h.pubkey))
                            || is_known(&h.pubkey)
                    })
                    .cloned()
                    .collect()
            }
        }
        HighlightsFilter::Mine => match my_pubkey {
            Some(pk) => highlights
                .iter()
                .filter(|h| h.pubkey.eq_ignore_ascii_case(pk))
                .cloned()
                .collect(),
            None => Vec::new(),
        },
    };

    if wot_active && out.len() > 1 && matches!(filter, HighlightsFilter::All | HighlightsFilter::Network) {
        out.sort_compact_by(|a, b| {
            let ta = author_tier(&a.pubkey, my_pubkey);
            let tb = author_tier(&b.pubkey, my_pubkey);
            ta.cmp(&tb).then_with(|| b.created_at.cmp(&a.created_at))
        });
    }

    out
}

/// Filter highlights eligible to paint inline spans across the article prose:
/// respects the active rail filter and always excludes follow-reported highlights.
pub(super) fn inline_visible_highlights(
    highlights: &[Highlight],
    filter: HighlightsFilter,
    my_pubkey: Option<&str>,
    wot_active: bool,
) -> Vec<Highlight> {
    let mut list = filter_and_sort_highlights(highlights, filter, my_pubkey, wot_active);
    list.retain(|h| wot_store::follow_reports_for_event(&h.event.id.to_hex()).is_empty());
    list
}

#[component]
pub fn ArticleHighlightsPanel(
    highlights: Vec<Highlight>,
    loading: bool,
    mut filter: Signal<HighlightsFilter>,
    active_highlight_id: Option<String>,
    on_jump_to_highlight: EventHandler<String>,
) -> Element {
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let my_pubkey = auth_store::get_pubkey();
    let current_filter = *filter.read();
    let effective_filter = if current_filter == HighlightsFilter::Network && !wot_active {
        HighlightsFilter::All
    } else {
        current_filter
    };

    let filtered = filter_and_sort_highlights(
        &highlights,
        effective_filter,
        my_pubkey.as_deref(),
        wot_active,
    );

    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center justify-between gap-2 pb-2 border-b border-border/70",
                div { class: "flex items-center gap-1.5",
                    HighlighterIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    h2 { class: "text-[11px] font-bold uppercase tracking-[0.15em] text-muted-foreground",
                        "Highlights"
                    }
                    if !highlights.is_empty() {
                        span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-semibold tabular-nums",
                            "{highlights.len()}"
                        }
                    }
                }
                if (my_pubkey.is_some() || wot_active) && !highlights.is_empty() {
                    div { class: "flex items-center gap-1 text-[11px]",
                        button {
                            r#type: "button",
                            aria_pressed: "{effective_filter == HighlightsFilter::All}",
                            class: if effective_filter == HighlightsFilter::All {
                                "px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-500 font-semibold cursor-pointer"
                            } else {
                                "px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| filter.set(HighlightsFilter::All),
                            "All"
                        }
                        if wot_active {
                            button {
                                r#type: "button",
                                aria_pressed: "{effective_filter == HighlightsFilter::Network}",
                                class: if effective_filter == HighlightsFilter::Network {
                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-semibold cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| filter.set(HighlightsFilter::Network),
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                span { "Network" }
                            }
                        }
                        if my_pubkey.is_some() {
                            button {
                                r#type: "button",
                                aria_pressed: "{effective_filter == HighlightsFilter::Mine}",
                                class: if effective_filter == HighlightsFilter::Mine {
                                    "px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-500 font-semibold cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| filter.set(HighlightsFilter::Mine),
                                "Mine"
                            }
                        }
                    }
                }
            }

            if loading && highlights.is_empty() {
                div { class: "space-y-2.5 animate-pulse",
                    for i in 0..3 {
                        div {
                            key: "hl-skel-{i}",
                            class: "p-3 rounded-xl border border-border space-y-2",
                            div { class: "h-3 w-full bg-muted rounded" }
                            div { class: "h-3 w-4/5 bg-muted rounded" }
                            div { class: "h-2.5 w-24 bg-muted rounded" }
                        }
                    }
                }
            } else if filtered.is_empty() {
                div { class: "p-4 rounded-xl border border-dashed border-border/80 bg-muted/20 text-center space-y-1.5",
                    p { class: "text-xs font-medium text-foreground",
                        match effective_filter {
                            HighlightsFilter::Mine => "You haven't highlighted this essay yet",
                            HighlightsFilter::Network => "No highlights from your network yet",
                            HighlightsFilter::All => "No highlights yet",
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                        if effective_filter == HighlightsFilter::Network && !highlights.is_empty() {
                            "Switch to All to inspect community highlights from outside your Web of Trust."
                        } else {
                            "Select any passage in the article to publish a public NIP-84 highlight."
                        }
                    }
                    if effective_filter == HighlightsFilter::Network && !highlights.is_empty() {
                        button {
                            r#type: "button",
                            class: "mt-1 inline-flex items-center px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| filter.set(HighlightsFilter::All),
                            "Show all highlights"
                        }
                    }
                }
            } else {
                div { class: "space-y-2.5",
                    for hl in filtered {
                        HighlightRailItem {
                            key: "hl-item-{hl.event.id}",
                            highlight: hl.clone(),
                            is_active: active_highlight_id.as_deref() == Some(hl.event.id.to_hex().as_str()),
                            on_jump: on_jump_to_highlight,
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn HighlightRailItem(
    highlight: Highlight,
    is_active: bool,
    on_jump: EventHandler<String>,
) -> Element {
    let meta = use_author_metadata(highlight.pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&highlight.pubkey));
    let picture = meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| !u.trim().is_empty() && is_valid_http_url(u));
    let color = highlight.color.unwrap_or(HighlightColor::Gold);
    let border_cls = color.border_class();
    let hl_id = highlight.event.id.to_hex();
    let hl_id_click = hl_id.clone();
    let time_str = format_relative_time_or(highlight.created_at, "");

    rsx! {
        button {
            r#type: "button",
            class: if is_active {
                "w-full text-left p-3 rounded-xl border border-blue-500/60 bg-blue-500/5 transition space-y-2 cursor-pointer"
            } else {
                "w-full text-left p-3 rounded-xl border border-border/80 bg-card/60 hover:border-blue-500/40 transition space-y-2 cursor-pointer"
            },
            onclick: move |_| on_jump.call(hl_id_click.clone()),
            div { class: "empty:hidden",
                NoteFollowReportBanner { event_id: hl_id }
            }
            div { class: "border-l-3 {border_cls} pl-2.5",
                p { class: "nb-font-editorial italic text-xs text-foreground leading-relaxed line-clamp-4",
                    "“{highlight.content}”"
                }
            }
            if let Some(ref cmt) = highlight.comment {
                p { class: "text-xs text-muted-foreground leading-snug line-clamp-3",
                    "{cmt}"
                }
            }
            div { class: "flex items-center justify-between gap-2 pt-0.5",
                div { class: "flex items-center gap-1.5 min-w-0",
                    UserAvatar {
                        picture,
                        name: name.clone(),
                        class: "w-4 h-4 rounded-full overflow-hidden shrink-0".to_string(),
                        disc_class: "bg-muted text-[9px] font-semibold text-muted-foreground".to_string(),
                        alt: name.clone(),
                    }
                    span { class: "text-[11px] font-medium text-muted-foreground truncate", "{name}" }
                    WotAuthorCue { author_pubkey: highlight.pubkey.clone() }
                }
                span { class: "text-[10px] text-muted-foreground shrink-0", "{time_str}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::wot::tier_for_verdict;
    use crate::stores::social::wot_store::TrustVerdict;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    fn make_highlight(keys: &Keys, text: &str, ts: u64) -> Highlight {
        let ev = EventBuilder::new(Kind::Custom(9802), text)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap();
        crate::utils::nip84::parse_highlight(&ev).unwrap()
    }

    #[test]
    fn highlights_sort_by_trust_tier_and_filter_network_cleanly() {
        let me = Keys::generate();
        let friend = Keys::generate();
        let stranger = Keys::generate();
        let me_hex = me.public_key().to_hex();
        let friend_hex = friend.public_key().to_hex();

        let h_stranger = make_highlight(&stranger, "stranger newer", 3_000);
        let h_friend = make_highlight(&friend, "friend", 2_000);
        let h_me = make_highlight(&me, "mine older", 1_000);

        let all = filter_and_sort_highlights_with(
            &[h_stranger.clone(), h_friend.clone(), h_me.clone()],
            HighlightsFilter::All,
            Some(&me_hex),
            true,
            |pk| pk == friend_hex,
            |pk, me_opt| {
                if me_opt == Some(pk) {
                    tier_for_verdict(&TrustVerdict::SelfUser)
                } else if pk == friend_hex {
                    tier_for_verdict(&TrustVerdict::DirectFollow {
                        mutual_count: 1,
                        nip85_rank: None,
                    })
                } else {
                    tier_for_verdict(&TrustVerdict::OutsideNetwork)
                }
            },
        );
        assert_eq!(all[0].content, "mine older");
        assert_eq!(all[1].content, "friend");
        assert_eq!(all[2].content, "stranger newer");

        let net = filter_and_sort_highlights_with(
            &[h_stranger.clone(), h_friend.clone(), h_me.clone()],
            HighlightsFilter::Network,
            Some(&me_hex),
            true,
            |pk| pk == friend_hex,
            |pk, me_opt| {
                if me_opt == Some(pk) {
                    1
                } else if pk == friend_hex {
                    2
                } else {
                    5
                }
            },
        );
        assert_eq!(net.len(), 2);
        assert_eq!(net[0].content, "mine older");
        assert_eq!(net[1].content, "friend");

        // Inactive WoT passes every highlight through unchanged.
        let inactive = filter_and_sort_highlights_with(
            &[h_stranger, h_friend, h_me],
            HighlightsFilter::Network,
            None,
            false,
            |_| false,
            |_, _| 5,
        );
        assert_eq!(inactive.len(), 3);
    }
}
