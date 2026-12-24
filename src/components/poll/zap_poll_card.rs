//! Read- and write-side card for experimental zap polls (kind 6969) with
//! NIP-57-verified tallies, Lightning-only voting via [`ZapModal`], full
//! interactive action bar, and WoT-ordered `PollResultsSheet` breakdown.

use super::results_sheet::{
    PollResultsOption, PollResultsSheet, PollTallyIntegrity, PollVoterEntry,
};
use crate::components::icons::{
    BarChartIcon, BookmarkIcon, CheckIcon, MessageCircleIcon, Repeat2Icon, ShareIcon, ZapIcon,
};
use crate::components::{
    AuthorHeader, ConfirmModal, NoteFollowReportBanner, NoteMenu, ReactionButton, ReplyComposer,
    RichContent, SensitiveGuard, UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_author_metadata, use_reaction, use_stale_guard};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_zap_poll_votes, invalidate_zap_poll_cache, InteractionCounts, ZapPollVoteReport,
};
use crate::services::payments::lnurl::{self, LnurlPubkeyLookup, LNURL_PUBKEY_VERSION};
use crate::stores::nostr_client::{delete_repost, publish_repost, HAS_SIGNER};
use crate::stores::{bookmarks, profiles};
use crate::utils::format::{
    format_relative_time_or, msats_to_sats_string, truncate_pubkey,
};
use crate::utils::nips::{nip36, zap_poll::ZapPoll};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::nips::nip19::Nip19Event;
use nostr_sdk::prelude::{Event, EventId, Tag, ToBech32};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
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
    #[props(default = false)] managed_tally: bool,
    #[props(default = false)] managed_tally_failed: bool,
    #[props(default = None)] replies_count: Option<usize>,
    #[props(default = None)] on_comment_created: Option<EventHandler<Event>>,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = false)] show_report_banner: bool,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let author_pubkey = event.pubkey.to_hex();
    let event_id = event.id;
    let event_id_str = event.id.to_hex();
    let event_arc = Arc::new(event.clone());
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
        &event_id_str,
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
    let mut show_results_sheet = use_signal(|| false);

    // Interactive action bar state (matching PollCard)
    let has_signer = *HAS_SIGNER.read();
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut is_reposted = use_signal(|| false);
    let mut is_reposting = use_signal(|| false);
    let mut user_repost_id = use_signal(|| None::<String>);
    let mut show_repost_menu = use_signal(|| false);
    let mut show_undo_repost_confirm = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);
    let is_bookmarked = bookmarks::is_bookmarked(&event_id_str);
    let reaction = use_reaction(
        event_id_str.clone(),
        author_pubkey.clone(),
        precomputed_counts.as_ref(),
    );

    use_effect(use_reactive(&precomputed_counts, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies.min(501));
            repost_count.set(counts.reposts.min(501));
            is_reposted.set(counts.user_reposted.unwrap_or(false));
            user_repost_id.set(counts.user_repost_id.clone());
        }
    }));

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
            (Some((rev_id, rev_report)), None) if *rev_id == event.id => Some(rev_report.clone()),
            (_, base) => base,
        }
    };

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

    // Deduplicated votes that pass the exact same rules as `ZapPoll::tally`
    // (declared option, within bounds, and at or before `closed_at`).
    let counted_votes: Vec<crate::utils::nips::zap_poll::ZapPollVote> = parsed_poll
        .as_ref()
        .zip(active_report.as_ref())
        .map(|(poll, report)| {
            let mut seen_receipts: HashSet<EventId> = HashSet::new();
            report
                .votes
                .iter()
                .filter(|vote| seen_receipts.insert(vote.receipt_id) && poll.counts_vote(vote))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    // Aggregate verified zap voters for avatar stack + PollResultsSheet
    let zap_voters: Vec<PollVoterEntry> = active_report
        .as_ref()
        .map(|report| {
            let mut by_sender: HashMap<String, (Vec<String>, u64, u64)> = HashMap::new();
            for vote in &counted_votes {
                if let Some((pk, ts)) = report.vote_senders.get(&vote.receipt_id) {
                    let entry = by_sender
                        .entry(pk.clone())
                        .or_insert_with(|| (Vec::new(), 0, 0));
                    let opt_str = vote.option.to_string();
                    if !entry.0.contains(&opt_str) {
                        entry.0.push(opt_str);
                    }
                    entry.1 = entry.1.saturating_add(vote.amount_msats / 1000);
                    entry.2 = entry.2.max(*ts);
                }
            }
            by_sender
                .into_iter()
                .map(|(pk, (option_ids, sats, created_at))| PollVoterEntry {
                    pubkey_hex: pk,
                    option_ids,
                    sats: Some(sats),
                    created_at,
                })
                .collect()
        })
        .unwrap_or_default();

    let voter_avatars: Vec<(String, String, Option<String>)> = zap_voters
        .iter()
        .take(4)
        .map(|v| {
            let prof = profiles::get_profile(&v.pubkey_hex);
            let name = prof
                .as_ref()
                .and_then(profiles::display_name_or_name)
                .unwrap_or_else(|| truncate_pubkey(&v.pubkey_hex));
            let pic = prof.and_then(|m| m.picture);
            (v.pubkey_hex.clone(), name, pic)
        })
        .collect();

    let event_for_vote_refresh = event.clone();
    let on_vote_success = move |_| {
        let ev = event_for_vote_refresh.clone();
        invalidate_zap_poll_cache(&ev.id);
        let stamp = tally_stale.bump();
        spawn(async move {
            crate::platform::timer::sleep_ms(1500).await;
            if tally_stale.is_stale(stamp) {
                return;
            }
            if let Ok(report) = fetch_zap_poll_votes(&ev, Duration::from_secs(10)).await
                && !tally_stale.is_stale(stamp)
            {
                reverified_tally.set(Some((ev.id, report)));
            }
        });
    };

    let author_pubkey_for_modal = author_pubkey.clone();
    let author_name_for_modal = author_name.clone();
    let poll_min = parsed_poll.as_ref().and_then(|p| p.value_minimum);
    let poll_max = parsed_poll.as_ref().and_then(|p| p.value_maximum);
    let event_id_repost = event_id_str.clone();
    let event_id_bookmark = event_id_str.clone();

    let repost_button_class = if *is_reposted.read() {
        "flex items-center text-green-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-green-500 transition"
    };
    let bookmark_button_class = if is_bookmarked {
        "flex items-center text-blue-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-blue-500 transition"
    };

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    rsx! {
        div {
            role: "link",
            tabindex: "0",
            "data-card-root": "",
            class: "p-4 hover:bg-accent/30 transition border-b border-border cursor-pointer",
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
            if show_report_banner {
                NoteFollowReportBanner { event_id: event_id_str.clone() }
            }
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey.clone(),
                    name: author_name,
                    picture: author_picture,
                    avatar_class: "w-9 h-9 rounded-full".to_string(),
                    badge: show_wot_cue.then(|| rsx! {
                        WotAuthorCue { author_pubkey: author_pubkey.clone() }
                    }),
                    subtitle: Some(rsx! {
                        span { class: "text-xs text-muted-foreground", "{time_ago}" }
                    }),
                    div {
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        NoteMenu {
                            author_pubkey: author_pubkey.clone(),
                            event_id: event_id_str.clone(),
                            event: event_arc.clone(),
                        }
                    }
                }
            }
            SensitiveGuard { reason: content_warning,
                match parsed_poll.as_ref() {
                    Some(poll) => {
                        let is_closed = !poll.is_open(now_secs);
                        let can_vote = !is_closed && has_lightning_address;
                        let hint = bounds_hint(poll.value_minimum, poll.value_maximum);
                        let max_msats = computed_tally
                            .as_ref()
                            .and_then(|t| t.options.iter().map(|o| o.amount_msats).max())
                            .unwrap_or(0);
                        rsx! {
                            div { class: "mb-3",
                                div { class: "text-[16px] leading-snug font-medium mb-2.5 break-words",
                                    RichContent {
                                        content: event.content.clone(),
                                        tags: event.tags.iter().cloned().collect(),
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-semibold",
                                        ZapIcon { class: "w-3 h-3".to_string(), filled: true }
                                        "Zap Poll"
                                    }
                                    span { "{hint}" }
                                    if is_closed {
                                        span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground font-medium",
                                            "Closed"
                                        }
                                    } else if can_vote {
                                        span { class: "text-amber-600 dark:text-amber-400",
                                            "Tap an option to zap-vote"
                                        }
                                    } else if metadata_loaded {
                                        span { "Author has no Lightning address for voting" }
                                    }
                                }
                            }
                            if tally_loading {
                                p { class: "text-xs text-muted-foreground mb-2", "Counting verified zaps..." }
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
                                            Some(pct) => format!("{pct:.0}%"),
                                            None => "0%".to_string(),
                                        };
                                        let reached = computed_tally
                                            .as_ref()
                                            .and_then(|t| poll.reached_threshold(t, option.index))
                                            == Some(true);
                                        let truncated = computed_tally
                                            .as_ref()
                                            .is_some_and(|t| t.truncated);
                                        let is_winner = is_closed && max_msats > 0 && opt_msats == max_msats;
                                        let sats_label = format_tally_sats(opt_msats, truncated);
                                        let opt_index = option.index;
                                        let opt_label = option.label.clone();
                                        let bar_cls = if is_winner {
                                            "bg-emerald-500/20"
                                        } else {
                                            "bg-amber-500/15"
                                        };
                                        let border_cls = if is_winner {
                                            "border-emerald-500/50 bg-emerald-500/5"
                                        } else {
                                            "border-border/80 bg-card/50"
                                        };
                                        if can_vote {
                                            rsx! {
                                                button {
                                                    key: "{option.index}",
                                                    r#type: "button",
                                                    class: "relative w-full text-left overflow-hidden px-3.5 py-2.5 rounded-xl border hover:border-amber-500/60 hover:bg-amber-500/5 transition cursor-pointer {border_cls}",
                                                    onclick: move |evt: MouseEvent| {
                                                        evt.stop_propagation();
                                                        voting_option.set(Some((opt_index, opt_label.clone())));
                                                    },
                                                    if computed_tally.is_some() && pct_width > 0.0 {
                                                        div {
                                                            class: "absolute inset-y-0 left-0 pointer-events-none {bar_cls}",
                                                            style: "width: {pct_width:.2}%;",
                                                        }
                                                    }
                                                    div { class: "relative flex items-center justify-between gap-3",
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                                "#{option.index}"
                                                            }
                                                            span { class: "text-sm font-medium break-words", "{option.label}" }
                                                            if reached {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                                    "reached"
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex items-center gap-2 shrink-0",
                                                            if computed_tally.is_some() {
                                                                span { class: "text-xs text-muted-foreground font-medium tabular-nums",
                                                                    "{sats_label} ({pct_text})"
                                                                }
                                                            }
                                                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-xs font-semibold",
                                                                ZapIcon { class: "w-3 h-3".to_string(), filled: true }
                                                                "Vote"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {
                                                div {
                                                    key: "{option.index}",
                                                    class: "relative overflow-hidden px-3.5 py-2.5 rounded-xl border {border_cls}",
                                                    if computed_tally.is_some() && pct_width > 0.0 {
                                                        div {
                                                            class: "absolute inset-y-0 left-0 pointer-events-none {bar_cls}",
                                                            style: "width: {pct_width:.2}%;",
                                                        }
                                                    }
                                                    div { class: "relative flex items-center justify-between gap-3",
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            if is_winner {
                                                                CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                                            } else {
                                                                span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                                    "#{option.index}"
                                                                }
                                                            }
                                                            span { class: "text-sm font-medium break-words", "{option.label}" }
                                                            if reached {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                                    "reached"
                                                                }
                                                            }
                                                        }
                                                        if computed_tally.is_some() {
                                                            div { class: "text-xs text-muted-foreground font-semibold shrink-0 tabular-nums",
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

            // Tally summary + voter avatar stack + Breakdown trigger
            div { class: "flex items-center justify-between gap-2 pt-1 text-xs text-muted-foreground",
                div { class: "flex items-center gap-2 min-w-0",
                    if !voter_avatars.is_empty() {
                        div { class: "flex -space-x-1.5 shrink-0",
                            for (pk, name, pic) in voter_avatars.iter() {
                                UserAvatar {
                                    key: "zva-{pk}",
                                    picture: pic.clone(),
                                    name: name.clone(),
                                    class: "w-5 h-5 rounded-full ring-2 ring-background".to_string(),
                                }
                            }
                        }
                    }
                    if let Some(ref tally) = computed_tally {
                        span { class: "truncate",
                            "{format_tally_sats(tally.total_msats, tally.truncated)}"
                            if tally.pending > 0 {
                                " · {tally.pending} pending"
                            }
                        }
                    } else if tally_loading {
                        span { "Counting votes..." }
                    } else if tally_failed {
                        span { "Tallies unavailable" }
                    } else {
                        span { "0 sats" }
                    }
                }
                if active_report.as_ref().is_some_and(|r| !r.votes.is_empty() || r.pending > 0) {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs font-medium text-blue-500 hover:underline shrink-0 cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_results_sheet.set(true);
                        },
                        BarChartIcon { class: "w-3.5 h-3.5".to_string() }
                        "Breakdown"
                    }
                }
            }

            // Full interactive action bar
            div { class: "flex items-center justify-between max-w-md mt-2.5 -ml-2",
                button {
                    r#type: "button",
                    aria_label: "Comment",
                    class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded text-muted-foreground cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_comment_composer.set(true);
                    },
                    MessageCircleIcon { class: "h-4 w-4".to_string(), filled: false }
                    span { class: "text-xs",
                        {
                            let count = replies_count.unwrap_or(*reply_count.read());
                            if count > 500 {
                                "500+".to_string()
                            } else if count > 0 {
                                count.to_string()
                            } else {
                                "".to_string()
                            }
                        }
                    }
                }
                div { class: "relative",
                    button {
                        r#type: "button",
                        aria_label: "Repost",
                        class: "{repost_button_class} hover:bg-green-500/10 gap-1 px-2 py-1.5 rounded cursor-pointer",
                        disabled: !has_signer || *is_reposting.read(),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            if has_signer && !*is_reposting.read() {
                                show_repost_menu.toggle();
                            }
                        },
                        Repeat2Icon { class: "h-4 w-4".to_string(), filled: false }
                        span { class: "text-xs",
                            {
                                let count = *repost_count.read();
                                if count > 500 {
                                    "500+".to_string()
                                } else if count > 0 {
                                    count.to_string()
                                } else {
                                    "".to_string()
                                }
                            }
                        }
                    }
                    if *show_repost_menu.read() {
                        crate::components::ActionMenuPanel {
                            label: "Repost options".to_string(),
                            is_open: show_repost_menu,
                            class: Some("absolute bottom-full left-0 mb-1 bg-card border border-border rounded-lg shadow-lg py-1 min-w-[120px] z-50".to_string()),
                            button {
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    if *is_reposted.read() {
                                        show_undo_repost_confirm.set(true);
                                    } else {
                                        let eid = event_id_repost.clone();
                                        is_reposting.set(true);
                                        spawn(async move {
                                            match publish_repost(eid, None).await {
                                                Ok(repost_id) => {
                                                    is_reposted.set(true);
                                                    user_repost_id.set(Some(repost_id));
                                                    let cur = *repost_count.peek();
                                                    repost_count.set((cur + 1).min(501));
                                                }
                                                Err(err) => log::error!("Failed to repost zap poll: {err}"),
                                            }
                                            is_reposting.set(false);
                                        });
                                    }
                                },
                                Repeat2Icon { class: "h-4 w-4".to_string(), filled: false }
                                if *is_reposted.read() { "Undo Repost" } else { "Repost" }
                            }
                            button {
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    let nevent = Nip19Event::new(event.id).author(event.pubkey);
                                    if let Ok(nevent_str) = nevent.to_bech32() {
                                        nav.push(Route::NoteNew {
                                            quote: Some(nevent_str),
                                        });
                                    }
                                },
                                crate::components::icons::ChatDotsIcon { class: "h-4 w-4".to_string() }
                                "Quote"
                            }
                        }
                    }
                }
                ReactionButton { reaction: reaction.clone(), has_signer }
                button {
                    r#type: "button",
                    aria_label: "Bookmark",
                    class: "{bookmark_button_class} hover:bg-blue-500/10 px-2 py-1.5 rounded cursor-pointer",
                    disabled: !has_signer || *is_bookmarking.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if !has_signer || *is_bookmarking.read() {
                            return;
                        }
                        let eid = event_id_bookmark.clone();
                        let cur = bookmarks::is_bookmarked(&eid);
                        is_bookmarking.set(true);
                        spawn(async move {
                            let res = if cur {
                                bookmarks::unbookmark_event(eid).await
                            } else {
                                bookmarks::bookmark_event(eid).await
                            };
                            if let Err(err) = res {
                                log::error!("Failed to toggle zap poll bookmark: {err}");
                            }
                            is_bookmarking.set(false);
                        });
                    },
                    BookmarkIcon { class: "h-4 w-4".to_string(), filled: is_bookmarked }
                }
                button {
                    r#type: "button",
                    aria_label: "Share",
                    class: "flex items-center text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let nevent = Nip19Event::new(event_id).author(event.pubkey);
                        if let Ok(nevent_str) = nevent.to_bech32() {
                            let share_url = format!("https://njump.me/{nevent_str}");
                            spawn(async move {
                                if copy_to_clipboard(&share_url).await.is_ok() {
                                    toast.success("Link copied".to_string(), ToastOptions::new());
                                } else {
                                    toast.error("Copy failed".to_string(), ToastOptions::new());
                                }
                            });
                        }
                    },
                    ShareIcon { class: "h-4 w-4".to_string(), filled: false }
                }
                {
                    #[cfg(feature = "ai_chat")]
                    {
                        let poll_q = event.content.clone();
                        let opts_snap: Vec<(String, u64)> = parsed_poll
                            .as_ref()
                            .map(|p| {
                                p.options
                                    .iter()
                                    .map(|o| {
                                        let msats = computed_tally
                                            .as_ref()
                                            .and_then(|t| t.options.iter().find(|to| to.index == o.index))
                                            .map_or(0, |to| to.amount_msats);
                                        (o.label.clone(), msats / 1000)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let total_sats = computed_tally
                            .as_ref()
                            .map_or(0, |t| t.total_msats / 1000);
                        let note_id_snap = event_id.to_bech32().unwrap_or_else(|_| event_id.to_hex());
                        rsx! {
                            button {
                                r#type: "button",
                                aria_label: "Ask AI about this zap poll",
                                title: "Ask AI about this zap poll",
                                class: "flex items-center text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    let options_block = opts_snap
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, (lbl, sats))| format!("{}. {} ({} sats)", idx + 1, lbl, sats))
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    let system_context = format!(
                                        "Nostr Zap Poll (NIP-69 / kind 6969)\nTotal verified sats: {total_sats}\n\nQuestion:\n{poll_q}\n\nOptions & zap tallies:\n{options_block}"
                                    );
                                    let excerpt = if poll_q.chars().count() > 240 {
                                        format!("{}…", poll_q.chars().take(240).collect::<String>())
                                    } else {
                                        poll_q.clone()
                                    };
                                    crate::stores::ai_chat_seed_store::open_quick_ai(
                                        crate::stores::ai_chat_seed_store::AiContextPayload {
                                            kind: crate::stores::ai_chat_seed_store::AiContextKind::Poll,
                                            title: "Zap Poll".to_string(),
                                            subtitle: Some(format!("{total_sats} sats tallied")),
                                            excerpt,
                                            system_context,
                                            source_route: Some(Route::Note {
                                                note_id: note_id_snap.clone(),
                                                from_voice: None,
                                            }),
                                            suggested_prompts: vec![
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Analyze options",
                                                    "Compare the trade-offs between each option in this zap poll neutrally.",
                                                ),
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Pros & cons",
                                                    "List the main pros and cons for the options in this poll.",
                                                ),
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Missing nuances",
                                                    "What important context or nuance should voters consider?",
                                                ),
                                            ],
                                            auto_prompt: None,
                                        },
                                    );
                                },
                                crate::components::icons::SparklesIcon { class: "h-4 w-4".to_string() }
                            }
                        }
                    }
                    #[cfg(not(feature = "ai_chat"))]
                    {
                        rsx! {}
                    }
                }
            }
        }

        if *show_results_sheet.read()
            && let Some(ref poll) = parsed_poll
            && let Some(ref report) = active_report
        {
            {
                let sheet_options: Vec<PollResultsOption> = poll
                    .options
                    .iter()
                    .map(|opt| {
                        let opt_msats = computed_tally
                            .as_ref()
                            .and_then(|t| t.options.iter().find(|o| o.index == opt.index))
                            .map_or(0, |o| o.amount_msats);
                        let pct = computed_tally
                            .as_ref()
                            .and_then(|t| poll.share_percent(t, opt.index))
                            .unwrap_or(0.0) as f32;
                        let count = counted_votes.iter().filter(|v| v.option == opt.index).count();
                        PollResultsOption {
                            id: opt.index.to_string(),
                            label: opt.label.clone(),
                            vote_count: count,
                            sats: Some(opt_msats / 1000),
                            percentage: pct,
                        }
                    })
                    .collect();
                let unique_set: HashSet<&str> =
                    zap_voters.iter().map(|v| v.pubkey_hex.as_str()).collect();
                rsx! {
                    PollResultsSheet {
                        title: event.content.clone(),
                        options: sheet_options,
                        voters: zap_voters.clone(),
                        integrity: PollTallyIntegrity {
                            verified_votes: counted_votes.len(),
                            unique_voters: unique_set.len(),
                            pending: report.pending,
                            rejected: report.rejected,
                            truncated: report.truncated,
                            is_zap_poll: true,
                        },
                        on_close: move |_| show_results_sheet.set(false),
                    }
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

        if *show_comment_composer.read() {
            ReplyComposer {
                target: event.clone(),
                root_event: None,
                on_close: move |_| show_comment_composer.set(false),
                on_success: move |comment_event: Event| {
                    if on_comment_created.is_none() {
                        let cur = *reply_count.read();
                        reply_count.set((cur + 1).min(501));
                    }
                    if let Some(handler) = on_comment_created.as_ref() {
                        handler.call(comment_event);
                    }
                    show_comment_composer.set(false);
                },
            }
        }

        if *show_undo_repost_confirm.read() {
            ConfirmModal {
                title: "Undo Repost".to_string(),
                message: "Are you sure you want to undo this repost?".to_string(),
                confirm_text: Some("Undo".to_string()),
                cancel_text: None,
                on_confirm: move |_| {
                    show_undo_repost_confirm.set(false);
                    if let Some(repost_id) = user_repost_id.peek().clone() {
                        is_reposting.set(true);
                        spawn(async move {
                            match delete_repost(repost_id).await {
                                Ok(_) => {
                                    is_reposted.set(false);
                                    user_repost_id.set(None);
                                    let cur = *repost_count.peek();
                                    if cur > 0 {
                                        repost_count.set(cur - 1);
                                    }
                                }
                                Err(err) => log::error!("Failed to undo repost: {err}"),
                            }
                            is_reposting.set(false);
                        });
                    }
                },
                on_cancel: move |_| show_undo_repost_confirm.set(false),
            }
        }
    }
}
