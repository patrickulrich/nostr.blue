//! Read- and write-side card for experimental zap polls (kind 6969) with
//! NIP-57-verified tallies and Lightning-only voting via [`ZapModal`].

use crate::components::{AuthorHeader, RichContent, SensitiveGuard, ZapModal};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_zap_poll_votes, invalidate_zap_poll_cache, InteractionCounts, ZapPollVoteReport,
};
use crate::services::payments::lnurl::{self, LnurlPubkeyLookup, LNURL_PUBKEY_VERSION};
use crate::utils::format::{
    format_relative_time_or, msats_to_sats_string, truncate_pubkey,
};
use crate::utils::nips::{nip36, zap_poll::ZapPoll};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostr_sdk::prelude::{Event, EventId, Tag};
use std::time::Duration;

fn bounds_hint(min: Option<u64>, max: Option<u64>) -> String {
    match (min, max) {
        (Some(min), Some(max)) if min == max => format!("Zap {min} sats"),
        (Some(min), Some(max)) => format!("Zap between {min} and {max} sats"),
        (Some(min), None) => format!("Zap at least {min} sats"),
        (None, Some(max)) => format!("Zap at most {max} sats"),
        (None, None) => "Zap any amount".to_string(),
    }
}

fn format_tally_sats(msats: u64, truncated: bool) -> String {
    let sats = msats_to_sats_string(msats);
    if truncated {
        format!("at least {sats} sats")
    } else {
        format!("{sats} sats")
    }
}

#[component]
pub fn ZapPollCard(
    event: Event,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = None)] precomputed_tally: Option<ZapPollVoteReport>,
    /// When `true`, the parent page batch-fetches tallies and passes them via
    /// `precomputed_tally`, so this card suppresses its standalone relay fetch
    /// while waiting for the batch to arrive.
    #[props(default = false)] managed_tally: bool,
    /// When `managed_tally` is `true` and the parent's batch fetch failed,
    /// renders `"Tallies unavailable"` instead of staying on `"Counting votes"`.
    #[props(default = false)] managed_tally_failed: bool,
    #[props(default = None)] replies_count: Option<usize>,
) -> Element {
    let nav = use_navigator();
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let author_pubkey = event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let author_lud16 = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud16.clone())
        .filter(|s| !s.trim().is_empty());
    let author_lud06 = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud06.clone())
        .filter(|s| !s.trim().is_empty());
    let has_lightning_address = author_lud16.is_some() || author_lud06.is_some();
    let metadata_loaded = author_metadata.read().is_some();
    let time_ago = format_relative_time_or(event.created_at.as_secs(), "now");

    let address = crate::utils::nips::nip19_urls::note_route_id_with_kind(
        &event.id.to_hex(),
        Some(&author_pubkey),
        Some(event.kind),
    );
    let address_click = address.clone();
    let address_key = address;

    let content_warning = nip36::get_content_warning(&event.tags);
    let parsed_poll = ZapPoll::from_event(&event);
    let now_secs = crate::platform::timestamp::now_secs();

    // Option currently opened in the voting ZapModal: (option_index, option_label).
    let mut voting_option: Signal<Option<(u32, String)>> = use_signal(|| None);

    // Standalone tally fetch (used when mounted outside `/polls`, e.g. `PollViewer`).
    let mut fetched_tally: Signal<Option<Result<ZapPollVoteReport, String>>> = use_signal(|| None);
    let mut loading_tally = use_signal(|| false);
    let mut reverified_tally: Signal<Option<(EventId, ZapPollVoteReport)>> = use_signal(|| None);
    let tally_stale = use_stale_guard();

    let has_precomputed = precomputed_tally.is_some();
    let suppress_standalone = managed_tally || has_precomputed;
    let is_parseable = parsed_poll.is_some();
    let event_for_fetch = event.clone();
    use_effect(use_reactive(
        (&event.id, &suppress_standalone, &is_parseable),
        move |(_id, suppress_standalone, is_parseable)| {
            let stamp = tally_stale.bump();
            reverified_tally.set(None);
            if suppress_standalone || !is_parseable {
                loading_tally.set(false);
                return;
            }
            loading_tally.set(true);
            fetched_tally.set(None);
            let ev = event_for_fetch.clone();
            spawn(async move {
                let result = fetch_zap_poll_votes(&ev, Duration::from_secs(10)).await;
                if tally_stale.is_stale(stamp) {
                    return;
                }
                fetched_tally.set(Some(result));
                loading_tally.set(false);
            });
        },
    ));

    // Resolve the currently displayed report (preferring a fresh post-vote or
    // in-memory reverification when it belongs to this event).
    let base_report: Option<ZapPollVoteReport> = precomputed_tally.clone().or_else(|| {
        fetched_tally
            .read()
            .as_ref()
            .and_then(|res| res.as_ref().ok().cloned())
    });
    let active_report: Option<ZapPollVoteReport> = {
        let rev = reverified_tally.read();
        match (rev.as_ref(), base_report) {
            (Some((rev_id, rev_report)), Some(base)) if *rev_id == event.id => {
                if rev_report.pending < base.pending
                    || rev_report.votes.len() >= base.votes.len()
                {
                    Some(rev_report.clone())
                } else {
                    Some(base)
                }
            }
            (Some((rev_id, rev_report)), None) if *rev_id == event.id => {
                Some(rev_report.clone())
            }
            (_, base) => base,
        }
    };

    // Re-verify pending receipts in memory once the poll author's LNURL
    // provider key resolves (subscribing to `LNURL_PUBKEY_VERSION` only while
    // `pending > 0`).
    let pending_report_slot: std::rc::Rc<std::cell::RefCell<Option<ZapPollVoteReport>>> =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None)));
    *pending_report_slot.borrow_mut() = active_report
        .as_ref()
        .filter(|report| report.pending > 0)
        .cloned();
    let has_pending = pending_report_slot.borrow().is_some();
    let event_for_reverify = event.clone();
    let pending_slot_for_effect = pending_report_slot.clone();
    use_effect(use_reactive(
        (&event.id, &has_pending),
        move |(_id, has_pending)| {
            if !has_pending {
                return;
            }
            let _ = *LNURL_PUBKEY_VERSION.read();
            if !matches!(
                lnurl::cached_lnurl_pubkey(&event_for_reverify.pubkey),
                LnurlPubkeyLookup::Known(_)
            ) {
                return;
            }
            let current = pending_slot_for_effect.borrow().clone();
            if let Some(current) = current {
                let updated = current
                    .pending_receipts
                    .reverify(&event_for_reverify, &current);
                if updated.pending < current.pending || updated.votes.len() != current.votes.len() {
                    reverified_tally.set(Some((event_for_reverify.id, updated)));
                }
            }
        },
    ));

    let tally_failed = if managed_tally {
        is_parseable && !has_precomputed && managed_tally_failed
    } else {
        !has_precomputed && matches!(&*fetched_tally.read(), Some(Err(_)))
    };
    let tally_loading = if managed_tally {
        is_parseable && !has_precomputed && !managed_tally_failed
    } else {
        !has_precomputed && *loading_tally.read()
    };

    let computed_tally = parsed_poll.as_ref().and_then(|poll| {
        active_report.as_ref().map(|report| {
            poll.tally(
                report.votes.iter().cloned(),
                report.rejected,
                report.pending,
                report.truncated,
            )
        })
    });

    let replies =
        replies_count.unwrap_or_else(|| precomputed_counts.as_ref().map_or(0, |c| c.replies));
    let reposts = precomputed_counts.as_ref().map_or(0, |c| c.reposts);

    let event_for_vote_refresh = event.clone();
    let on_vote_success = move |_| {
        let ev = event_for_vote_refresh.clone();
        invalidate_zap_poll_cache(&ev.id);
        let stamp = tally_stale.bump();
        spawn(async move {
            // Give the recipient's LNURL service a brief moment to publish the
            // kind-9735 receipt before pulling a fresh tally.
            crate::platform::timer::sleep_ms(1500).await;
            if tally_stale.is_stale(stamp) {
                return;
            }
            if let Ok(report) = fetch_zap_poll_votes(&ev, Duration::from_secs(10)).await
                && !tally_stale.is_stale(stamp) {
                    reverified_tally.set(Some((ev.id, report)));
                }
        });
    };

    let author_pubkey_for_modal = author_pubkey.clone();
    let author_name_for_modal = author_name.clone();
    let poll_min = parsed_poll.as_ref().and_then(|p| p.value_minimum);
    let poll_max = parsed_poll.as_ref().and_then(|p| p.value_maximum);
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    rsx! {
        div {
            role: "link",
            tabindex: "0",
            "data-card-root": "",
            class: "p-4 hover:bg-accent/50 transition border-b border-border cursor-pointer",
            onclick: move |_evt: MouseEvent| {
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                nav.push(Route::AddressViewer {
                    address: address_click.clone(),
                });
            },
            onkeydown: move |evt: KeyboardEvent| {
                if !matches!(evt.key(), Key::Enter) {
                    return;
                }
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                evt.prevent_default();
                nav.push(Route::AddressViewer {
                    address: address_key.clone(),
                });
            },
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey,
                    name: author_name,
                    picture: author_picture,
                    span { class: "text-muted-foreground text-sm", "{time_ago}" }
                }
            }
            SensitiveGuard { reason: content_warning,
                match parsed_poll {
                    Some(poll) => {
                        let is_closed = !poll.is_open(now_secs);
                        let can_vote = !is_closed && has_lightning_address;
                        let hint = bounds_hint(poll.value_minimum, poll.value_maximum);
                        rsx! {
                            div { class: "mb-3",
                                div { class: "text-lg font-medium mb-2 break-words",
                                    RichContent {
                                        content: event.content.clone(),
                                        tags: event.tags.iter().cloned().collect(),
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                    span { class: "px-2 py-1 rounded bg-amber-500/15 text-amber-600 dark:text-amber-400 font-medium",
                                        "Zap Poll"
                                    }
                                    span { "{hint}" }
                                    if is_closed {
                                        span { class: "px-2 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                                            "Closed"
                                        }
                                    } else if can_vote {
                                        span { class: "text-amber-600 dark:text-amber-400",
                                            "Click an option to zap-vote"
                                        }
                                    } else if metadata_loaded {
                                        span { "Author has no Lightning address for voting" }
                                    }
                                }
                            }
                            if tally_loading {
                                p { class: "text-xs text-muted-foreground mb-2", "Counting votes" }
                            } else if tally_failed {
                                p { class: "text-xs text-muted-foreground mb-2", "Tallies unavailable" }
                            }
                            div { class: "space-y-2 mb-3",
                                for option in poll.options.iter() {
                                    {
                                        let opt_msats = computed_tally
                                            .as_ref()
                                            .and_then(|t| t.options.iter().find(|o| o.index == option.index))
                                            .map_or(0, |o| o.amount_msats);
                                        let share = computed_tally
                                            .as_ref()
                                            .and_then(|t| poll.share_percent(t, option.index));
                                        let pct_width = share.unwrap_or(0.0).clamp(0.0, 100.0);
                                        let pct_text = match share {
                                            Some(pct) => format!("{pct:.2}%"),
                                            None => "0.00%".to_string(),
                                        };
                                        let reached = computed_tally
                                            .as_ref()
                                            .and_then(|t| poll.reached_threshold(t, option.index))
                                            == Some(true);
                                        let truncated = computed_tally
                                            .as_ref()
                                            .is_some_and(|t| t.truncated);
                                        let sats_label = format_tally_sats(opt_msats, truncated);
                                        let opt_index = option.index;
                                        let opt_label = option.label.clone();
                                        if can_vote {
                                            rsx! {
                                                button {
                                                    key: "{option.index}",
                                                    r#type: "button",
                                                    class: "relative w-full text-left overflow-hidden p-3 rounded-lg border border-border bg-card/50 hover:border-amber-500/60 hover:bg-amber-500/5 transition cursor-pointer",
                                                    onclick: move |evt: MouseEvent| {
                                                        evt.stop_propagation();
                                                        voting_option.set(Some((opt_index, opt_label.clone())));
                                                    },
                                                    if computed_tally.is_some() && pct_width > 0.0 {
                                                        div {
                                                            class: "absolute inset-y-0 left-0 bg-amber-500/15 pointer-events-none",
                                                            style: "width: {pct_width:.2}%;",
                                                        }
                                                    }
                                                    div { class: "relative flex items-center justify-between gap-3",
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                                "#{option.index}"
                                                            }
                                                            span { class: "break-words", "{option.label}" }
                                                            if reached {
                                                                span { class: "px-1.5 py-0.5 rounded bg-green-500/15 text-green-600 dark:text-green-400 text-xs font-medium shrink-0",
                                                                    "reached"
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex items-center gap-2 shrink-0",
                                                            if computed_tally.is_some() {
                                                                span { class: "text-xs text-muted-foreground font-medium text-right",
                                                                    "{sats_label} ({pct_text})"
                                                                }
                                                            }
                                                            span { class: "text-xs font-medium text-amber-600 dark:text-amber-400",
                                                                "⚡ Vote"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {
                                                div {
                                                    key: "{option.index}",
                                                    class: "relative overflow-hidden p-3 rounded-lg border border-border bg-card/50",
                                                    if computed_tally.is_some() && pct_width > 0.0 {
                                                        div {
                                                            class: "absolute inset-y-0 left-0 bg-amber-500/15 pointer-events-none",
                                                            style: "width: {pct_width:.2}%;",
                                                        }
                                                    }
                                                    div { class: "relative flex items-center justify-between gap-3",
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                                "#{option.index}"
                                                            }
                                                            span { class: "break-words", "{option.label}" }
                                                            if reached {
                                                                span { class: "px-1.5 py-0.5 rounded bg-green-500/15 text-green-600 dark:text-green-400 text-xs font-medium shrink-0",
                                                                    "reached"
                                                                }
                                                            }
                                                        }
                                                        if computed_tally.is_some() {
                                                            div { class: "text-xs text-muted-foreground font-medium shrink-0 text-right",
                                                                span { "{sats_label} ({pct_text})" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => rsx! {
                        div { class: "mb-3 space-y-2",
                            p { class: "text-sm text-muted-foreground italic",
                                "This zap poll cannot be read"
                            }
                            if !event.content.is_empty() {
                                div { class: "text-base break-words",
                                    RichContent {
                                        content: event.content.clone(),
                                        tags: event.tags.iter().cloned().collect(),
                                    }
                                }
                            }
                        }
                    },
                }
            }
            div { class: "flex flex-wrap items-center gap-4 text-xs text-muted-foreground mt-2",
                span { "{replies} replies" }
                span { "{reposts} reposts" }
                if let Some(ref tally) = computed_tally {
                    span { "{format_tally_sats(tally.total_msats, tally.truncated)}" }
                    if tally.pending > 0 {
                        span { "({tally.pending} pending)" }
                    }
                } else if tally_loading {
                    span { "Counting votes" }
                } else if tally_failed {
                    span { "Tallies unavailable" }
                } else {
                    span { "0 sats" }
                }
            }
        }
        if let Some((opt_idx, opt_label)) = voting_option.read().clone() {
            ZapModal {
                recipient_pubkey: author_pubkey_for_modal,
                recipient_name: author_name_for_modal,
                lud16: author_lud16,
                lud06: author_lud06,
                event_id: Some(event.id.to_hex()),
                initial_amount: poll_min,
                extra_tags: vec![Tag::custom("poll_option", [opt_idx.to_string()])],
                min_amount: poll_min,
                max_amount: poll_max,
                lightning_only: true,
                subtitle: Some(format!("Voting for #{opt_idx}: {opt_label}")),
                on_success: Some(EventHandler::new(on_vote_success)),
                on_close: move |_| voting_option.set(None),
            }
        }
    }
}
