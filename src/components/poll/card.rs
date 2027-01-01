use super::results_sheet::{
    PollResultsOption, PollResultsSheet, PollTallyIntegrity, PollVoterEntry,
};
use super::timer::PollTimer;
use crate::components::icons::{
    BarChartIcon, BookmarkIcon, CheckCircleIcon, CheckIcon, EyeIcon, MessageCircleIcon,
    Repeat2Icon, ShareIcon, ZapIcon,
};
use crate::components::{
    AuthorHeader, ConfirmModal, NoteFollowReportBanner, NoteMenu, ReactionButton, ReplyComposer,
    RichContent, SensitiveContent, UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_author_metadata, use_reaction};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::nostr_client::{self, delete_repost, publish_repost, HAS_SIGNER};
use crate::stores::{bookmarks, profiles, subscription_coordinator};
use crate::utils::format::{format_relative_time_or, format_sats_compact};
use crate::utils::nip36;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::nips::nip19::Nip19Event;
use nostr::nips::nip88::{Nip88Tag, Poll, PollResponse, PollType};
use nostr::prelude::{Event as NostrEvent, EventId, ToBech32};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[component]
pub fn PollCard(
    event: NostrEvent,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = None)] replies_count: Option<usize>,
    #[props(default = None)] on_comment_created: Option<EventHandler<NostrEvent>>,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = false)] show_report_banner: bool,
) -> Element {
    let author_pubkey = event.pubkey.to_string();
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let author_pubkey_for_metadata = author_pubkey.clone();
    let author_pubkey_for_display = author_pubkey.clone();
    let event_id = event.id;
    let event_id_str = event_id.to_string();
    let event_id_repost = event_id_str.clone();
    let event_id_bookmark = event_id_str.clone();
    let event_clone = event.clone();
    let event_arc = Arc::new(event.clone());
    let created_at = event.created_at;
    let author_metadata = use_author_metadata(author_pubkey_for_metadata);
    let mut poll_data = use_signal(|| None::<Poll>);
    let mut selected_options = use_signal(Vec::<String>::new);
    let mut show_results = use_signal(|| false);
    let mut changing_vote = use_signal(|| false);
    let mut show_results_sheet = use_signal(|| false);
    let mut is_voting = use_signal(|| false);
    // Interaction bar state
    let mut is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut user_repost_id = use_signal(|| None::<String>);
    let mut show_repost_menu = use_signal(|| false);
    let mut show_undo_repost_confirm = use_signal(|| false);
    let mut is_zapped = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);
    let is_bookmarked = bookmarks::is_bookmarked(&event_id_str);
    let has_signer = *HAS_SIGNER.read();
    let toast = consume_toast();
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let reaction = use_reaction(
        event_id.to_hex(),
        event.pubkey.to_hex(),
        precomputed_counts.as_ref(),
    );
    // Sync precomputed interaction counts
    use_effect(use_reactive(&precomputed_counts, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies.min(501));
            repost_count.set(counts.reposts.min(501));
            zap_amount_sats.set(counts.zap_amount_sats);
            is_reposted.set(counts.user_reposted.unwrap_or(false));
            user_repost_id.set(counts.user_repost_id.clone());
            is_zapped.set(counts.user_zapped.unwrap_or(false));
        }
    }));
    let _poll_parse_task = use_future(move || {
        let evt = event_clone.clone();
        async move {
            match Poll::from_event(&evt) {
                Ok(poll) => poll_data.set(Some(poll)),
                Err(e) => log::error!("Failed to parse poll: {}", e),
            }
        }
    });
    let mut acquired_poll_id: Signal<Option<EventId>> = use_signal(|| None);

    use_effect(use_reactive(&poll_data, move |pd| {
        let Some(poll) = pd.read().clone() else {
            return;
        };
        let prev = *acquired_poll_id.peek();
        if prev != Some(event_id) {
            if let Some(old_id) = prev {
                subscription_coordinator::release_poll_votes(&old_id);
            }
            let relay_strs: Vec<String> = poll.relays.iter().map(|r| r.to_string()).collect();
            subscription_coordinator::acquire_poll_votes(event_id, poll.ends_at, relay_strs);
            acquired_poll_id.set(Some(event_id));
        }
    }));

    use_drop(move || {
        if let Some(id) = acquired_poll_id.try_peek().ok().and_then(|v| *v) {
            subscription_coordinator::release_poll_votes(&id);
        }
    });

    let votes = use_memo(move || {
        subscription_coordinator::get_poll_votes_tracked(&event_id).unwrap_or_default()
    });
    let loading_votes = use_memo(move || {
        !subscription_coordinator::is_poll_votes_loaded_tracked(&event_id)
            && votes.read().is_empty()
    });
    let user_vote = use_memo(move || {
        let user_pk = nostr_client::get_cached_pubkey().ok()?;
        votes
            .read()
            .iter()
            .find(|v| v.pubkey == user_pk)
            .cloned()
    });
    let results = use_memo(move || {
        let poll = match poll_data.read().clone() {
            Some(p) => p,
            None => return HashMap::new(),
        };
        let vote_snapshot = votes.read();
        calculate_poll_results(&poll, &vote_snapshot)
    });
    let voter_entries = use_memo(move || {
        let poll = match poll_data.read().clone() {
            Some(p) => p,
            None => return Vec::new(),
        };
        let vote_snapshot = votes.read();
        extract_poll_voters(&poll, &vote_snapshot)
    });

    let submit_vote = move |e: MouseEvent| {
        e.stop_propagation();
        let options = selected_options.peek().clone();
        if options.is_empty() {
            return;
        }
        let poll_id = event_id;
        let poll = match poll_data.peek().as_ref() {
            Some(p) => p.clone(),
            None => return,
        };
        let prev_vote_ts = user_vote.peek().as_ref().map(|v| v.created_at.as_secs());
        let ends_at_secs = poll.ends_at.map(|t| t.as_secs());
        let previous_selected = options.clone();
        let previous_show_results = *show_results.peek();
        let previous_changing = *changing_vote.peek();
        let toast_api = toast;
        show_results.set(true);
        changing_vote.set(false);
        is_voting.set(true);
        spawn(async move {
            let response = match poll.r#type {
                PollType::SingleChoice => PollResponse::SingleChoice {
                    poll_id,
                    response: options.first().unwrap().clone(),
                },
                PollType::MultipleChoice => PollResponse::MultipleChoice {
                    poll_id,
                    responses: options,
                },
            };
            let relays = poll.relays.clone();
            match nostr_client::publish_poll_vote(
                poll_id,
                response,
                relays,
                prev_vote_ts,
                ends_at_secs,
            )
            .await
            {
                Ok(_event_id) => {
                    log::info!("Vote published successfully");
                    subscription_coordinator::refresh_poll_votes(poll_id);
                    selected_options.set(Vec::new());
                }
                Err(e) => {
                    log::error!("Failed to publish vote: {}", e);
                    toast_api.error(
                        "Failed to submit vote".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(std::time::Duration::from_secs(4))
                            .permanent(false),
                    );
                    selected_options.set(previous_selected);
                    show_results.set(previous_show_results);
                    changing_vote.set(previous_changing);
                }
            }
            is_voting.set(false);
        });
    };

    let poll = poll_data.read().clone();
    let poll_type = poll
        .as_ref()
        .map(|p| p.r#type)
        .unwrap_or(PollType::SingleChoice);
    let poll_options = poll.as_ref().map(|p| p.options.clone()).unwrap_or_default();
    let poll_ends_at = poll.as_ref().and_then(|p| p.ends_at);
    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey_for_display));
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let time_ago = format_relative_time_or(created_at.as_secs(), "now");

    let results_map = results();
    let voters_list = voter_entries();
    let total_selections: usize = results_map.values().sum();
    let unique_voters = voters_list.len();
    let max_votes = results_map.values().copied().max().unwrap_or(0);
    let has_voted = user_vote.read().is_some();
    let user_picked: HashSet<String> = user_vote
        .read()
        .as_ref()
        .map(|v| extract_vote_option_ids(v, poll.as_ref()))
        .unwrap_or_default();

    // Use platform clock (`now_secs()`) instead of raw `Timestamp::now()`.
    let is_expired = poll_ends_at
        .map(|ends_at| ends_at.as_secs() < crate::platform::timestamp::now_secs())
        .unwrap_or(false);
    let can_change_vote = poll_ends_at
        .map(|ends_at| crate::platform::timestamp::now_secs() < ends_at.as_secs())
        .unwrap_or(true);
    let is_changing_vote = *changing_vote.read() && !is_expired;
    let show_voting_ui = !is_expired && (is_changing_vote || (!*show_results.read() && !has_voted));
    let is_multi = matches!(poll_type, PollType::MultipleChoice);

    let voter_avatars: Vec<(String, String, Option<String>)> = voters_list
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

    let repost_button_class = if *is_reposted.read() {
        "flex items-center text-green-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-green-500 transition"
    };
    let zap_button_class = if *is_zapped.read() {
        "flex items-center gap-1 text-yellow-500 transition px-2 py-1.5 rounded"
    } else {
        "flex items-center gap-1 text-muted-foreground hover:text-yellow-500 hover:bg-yellow-500/10 transition px-2 py-1.5 rounded"
    };
    let bookmark_button_class = if is_bookmarked {
        "flex items-center text-blue-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-blue-500 transition"
    };
    let nav = use_navigator();
    let event_id_for_nav = event.id.to_hex();
    let author_for_nav = event.pubkey.to_hex();
    let is_protected = event.is_protected();
    let content_warning = nip36::get_content_warning(&event.tags);
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    rsx! {
        div {
            class: "p-4 hover:bg-accent/30 transition border-b border-border cursor-pointer",
            onclick: move |_evt: MouseEvent| {
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                    ) {
                        return;
                    }
                }
                nav.push(Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id(
                        &event_id_for_nav,
                        Some(&author_for_nav),
                    ),
                });
            },
            if show_report_banner {
                NoteFollowReportBanner { event_id: event_id.to_hex() }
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
                            author_pubkey: event.pubkey.to_hex(),
                            event_id: event.id.to_hex(),
                            event: event_arc.clone(),
                        }
                    }
                }
            }
            {
                let poll_inner = rsx! {
                    div { class: "mb-3",
                        div { class: "text-[16px] leading-snug font-medium mb-2.5 break-words",
                            RichContent {
                                content: event.content.clone(),
                                tags: event.tags.iter().cloned().collect(),
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                            span { class: "px-2 py-0.5 rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 font-medium",
                                {
                                    match poll_type {
                                        PollType::SingleChoice => "Single Choice",
                                        PollType::MultipleChoice => "Multiple Choice",
                                    }
                                }
                            }
                            if let Some(ends_at) = poll_ends_at {
                                PollTimer { ends_at }
                            }
                            if is_expired {
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground font-medium",
                                    "Final"
                                }
                            }
                        }
                    }
                    if show_voting_ui {
                        div { class: "space-y-2 mb-3",
                            for option in poll_options.iter() {
                                {
                                    let opt_id = option.id.clone();
                                    let opt_text = option.text.clone();
                                    let is_selected = selected_options.read().contains(&opt_id);
                                    rsx! {
                                        button {
                                            key: "{opt_id}",
                                            r#type: "button",
                                            class: format!(
                                                "w-full text-left px-3.5 py-2.5 rounded-xl border transition flex items-center justify-between gap-2 cursor-pointer {}",
                                                if is_selected {
                                                    "border-blue-500 bg-blue-500/10 text-foreground font-medium"
                                                } else {
                                                    "border-border/80 bg-card/60 hover:border-blue-500/50 hover:bg-accent/40"
                                                },
                                            ),
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                let poll = match poll_data.read().as_ref() {
                                                    Some(p) => p.clone(),
                                                    None => return,
                                                };
                                                let mut current = selected_options.read().clone();
                                                match poll.r#type {
                                                    PollType::SingleChoice => {
                                                        selected_options.set(vec![opt_id.clone()]);
                                                    }
                                                    PollType::MultipleChoice => {
                                                        if current.contains(&opt_id) {
                                                            current.retain(|id| id != &opt_id);
                                                        } else {
                                                            current.push(opt_id.clone());
                                                        }
                                                        selected_options.set(current);
                                                    }
                                                }
                                            },
                                            span { class: "text-sm break-words", "{opt_text}" }
                                            if is_selected {
                                                CheckCircleIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2 pt-1",
                                button {
                                    r#type: "button",
                                    class: "flex-1 px-4 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-xs hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                                    disabled: selected_options.read().is_empty() || *is_voting.read() || !has_signer,
                                    onclick: submit_vote,
                                    if *is_voting.read() {
                                        "Submitting..."
                                    } else if !has_signer {
                                        "Sign in to Vote"
                                    } else if is_changing_vote {
                                        "Update Vote"
                                    } else {
                                        "Submit Vote"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full border border-border hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        changing_vote.set(false);
                                        show_results.set(true);
                                    },
                                    EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                    if is_changing_vote { "Cancel" } else { "Results" }
                                }
                            }
                        }
                    }
                    if (*show_results.read() || has_voted || is_expired) && !is_changing_vote {
                        div { class: "space-y-2 mb-3",
                            for option in poll_options.iter() {
                                {
                                    let opt_id = option.id.clone();
                                    let opt_text = option.text.clone();
                                    let vote_count = *results_map.get(&opt_id).unwrap_or(&0);
                                    let denom = if is_multi { unique_voters.max(1) } else { total_selections.max(1) };
                                    let percentage = if total_selections > 0 {
                                        ((vote_count as f32 / denom as f32) * 100.0).min(100.0)
                                    } else {
                                        0.0
                                    };
                                    let is_winner = max_votes > 0 && vote_count == max_votes;
                                    let is_user_pick = user_picked.contains(&opt_id);
                                    let border_cls = if is_winner && is_expired {
                                        "border-emerald-500/50 bg-emerald-500/5"
                                    } else if is_user_pick {
                                        "border-blue-500/50 bg-blue-500/5"
                                    } else {
                                        "border-border/80 bg-card/40"
                                    };
                                    let bar_cls = if is_winner && is_expired {
                                        "bg-emerald-500/20"
                                    } else if is_winner {
                                        "bg-emerald-500/12"
                                    } else {
                                        "bg-blue-500/12"
                                    };
                                    rsx! {
                                        div {
                                            key: "{opt_id}",
                                            class: "relative px-3.5 py-2.5 rounded-xl border overflow-hidden {border_cls}",
                                            div {
                                                class: "absolute inset-y-0 left-0 transition-all duration-300 pointer-events-none {bar_cls}",
                                                style: "width: {percentage:.1}%",
                                            }
                                            div { class: "relative flex items-center justify-between gap-2",
                                                div { class: "flex items-center gap-2 min-w-0",
                                                    if is_winner && is_expired {
                                                        CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                                    }
                                                    span { class: "text-sm font-medium break-words", "{opt_text}" }
                                                    if is_user_pick {
                                                        span { class: "px-1.5 py-0.5 rounded-full bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-semibold shrink-0",
                                                            "Your pick"
                                                        }
                                                    }
                                                }
                                                span { class: "text-xs font-semibold tabular-nums shrink-0",
                                                    "{percentage:.0}% ({vote_count})"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !is_expired && !has_voted {
                                button {
                                    r#type: "button",
                                    class: "w-full mt-1 py-1 text-xs font-medium text-blue-500 hover:underline cursor-pointer",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_results.set(false);
                                    },
                                    "Back to voting"
                                }
                            } else if can_change_vote && has_voted && has_signer {
                                {
                                    let initial_picks: Vec<String> = user_picked.iter().cloned().collect();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "w-full mt-1 py-1 text-xs font-medium text-blue-500 hover:underline cursor-pointer",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                selected_options.set(initial_picks.clone());
                                                show_results.set(false);
                                                changing_vote.set(true);
                                            },
                                            "Change vote"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Results summary + voter avatar stack + Breakdown trigger
                    div { class: "flex items-center justify-between gap-2 pt-1 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-2 min-w-0",
                            if !voter_avatars.is_empty() {
                                div { class: "flex -space-x-1.5 shrink-0",
                                    for (pk, name, pic) in voter_avatars.iter() {
                                        UserAvatar {
                                            key: "va-{pk}",
                                            picture: pic.clone(),
                                            name: name.clone(),
                                            class: "w-5 h-5 rounded-full ring-2 ring-background".to_string(),
                                        }
                                    }
                                }
                            }
                            span { class: "truncate",
                                if *loading_votes.read() {
                                    "Loading votes..."
                                } else if is_multi {
                                    "{unique_voters} voter(s) · {total_selections} selection(s)"
                                } else {
                                    "{unique_voters} vote(s)"
                                }
                            }
                        }
                        if unique_voters > 0 {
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
                };
                if let Some(reason) = content_warning {
                    rsx! { SensitiveContent { reason, {poll_inner} } }
                } else {
                    poll_inner
                }
            }
            // Interaction bar
            div { class: "flex items-center justify-between max-w-md mt-2.5 -ml-2",
                button {
                    r#type: "button",
                    aria_label: "Comment",
                    class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded text-muted-foreground cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_comment_composer.set(true);
                    },
                    MessageCircleIcon {
                        class: "h-4 w-4".to_string(),
                        filled: false,
                    }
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
                        Repeat2Icon {
                            class: "h-4 w-4".to_string(),
                            filled: false,
                        }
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
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed",
                                disabled: is_protected && !*is_reposted.read(),
                                title: if is_protected && !*is_reposted.read() {
                                    "Protected poll (NIP-70) cannot be reposted"
                                } else {
                                    ""
                                },
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    if *is_reposted.read() {
                                        show_undo_repost_confirm.set(true);
                                    } else if !is_protected {
                                        let event_id_clone = event_id_repost.clone();
                                        is_reposting.set(true);
                                        spawn(async move {
                                            match publish_repost(event_id_clone, None).await {
                                                Ok(repost_id) => {
                                                    is_reposted.set(true);
                                                    user_repost_id.set(Some(repost_id));
                                                    let current_count = *repost_count.peek();
                                                    repost_count.set((current_count + 1).min(501));
                                                    is_reposting.set(false);
                                                }
                                                Err(e) => {
                                                    log::error!("Failed to repost event: {}", e);
                                                    is_reposting.set(false);
                                                }
                                            }
                                        });
                                    }
                                },
                                Repeat2Icon {
                                    class: "h-4 w-4".to_string(),
                                    filled: false,
                                }
                                if *is_reposted.read() {
                                    "Undo Repost"
                                } else {
                                    "Repost"
                                }
                            }
                            button {
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    let nevent = Nip19Event::new(event.id).author(event.pubkey);
                                    match nevent.to_bech32() {
                                        Ok(nevent_str) => {
                                            nav.push(Route::NoteNew {
                                                quote: Some(nevent_str),
                                            });
                                        }
                                        Err(e) => {
                                            log::warn!("Failed to encode nevent for quote: {}", e);
                                        }
                                    }
                                },
                                crate::components::icons::ChatDotsIcon { class: "h-4 w-4".to_string() }
                                "Quote"
                            }
                        }
                    }
                }
                ReactionButton { reaction: reaction.clone(), has_signer }
                {
                    let has_lightning = author_metadata
                        .read()
                        .as_ref()
                        .and_then(|m| m.lud16.as_ref().or(m.lud06.as_ref()))
                        .is_some();
                    if has_lightning {
                        rsx! {
                            button {
                                r#type: "button",
                                aria_label: "Zap",
                                class: "{zap_button_class} cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_zap_modal.set(true);
                                },
                                ZapIcon { class: "h-4 w-4".to_string(), filled: *is_zapped.read() }
                                span { class: "text-xs",
                                    {
                                        let amount = *zap_amount_sats.read();
                                        if amount > 0 { format_sats_compact(amount) } else { "".to_string() }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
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
                        let event_id_clone = event_id_bookmark.clone();
                        let currently_bookmarked = bookmarks::is_bookmarked(&event_id_clone);
                        is_bookmarking.set(true);
                        spawn(async move {
                            let result = if currently_bookmarked {
                                bookmarks::unbookmark_event(event_id_clone).await
                            } else {
                                bookmarks::bookmark_event(event_id_clone).await
                            };
                            if let Err(e) = result {
                                log::error!("Failed to toggle bookmark: {}", e);
                            }
                            is_bookmarking.set(false);
                        });
                    },
                    BookmarkIcon {
                        class: "h-4 w-4".to_string(),
                        filled: is_bookmarked,
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Share",
                    class: "flex items-center text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let nevent = Nip19Event::new(event_id).author(event.pubkey);
                        if let Ok(nevent_str) = nevent.to_bech32() {
                            let share_url = format!("https://njump.me/{}", nevent_str);
                            spawn(async move {
                                if copy_to_clipboard(&share_url).await.is_ok() {
                                    toast.success("Link copied".to_string(), ToastOptions::new());
                                } else {
                                    toast.error("Copy failed".to_string(), ToastOptions::new());
                                }
                            });
                        }
                    },
                    ShareIcon {
                        class: "h-4 w-4".to_string(),
                        filled: false,
                    }
                }
                {
                    #[cfg(feature = "ai_chat")]
                    {
                        let poll_q = event.content.clone();
                        let opts_snap: Vec<(String, usize)> = poll_options
                            .iter()
                            .map(|o| (o.text.clone(), *results_map.get(&o.id).unwrap_or(&0)))
                            .collect();
                        let total_votes_snap = unique_voters;
                        let expired_snap = is_expired;
                        let note_id_snap = event_id.to_bech32().unwrap_or_else(|_| event_id.to_hex());
                        rsx! {
                            button {
                                r#type: "button",
                                aria_label: "Ask AI about this poll",
                                title: "Ask AI about this poll",
                                class: "flex items-center text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    let options_block = opts_snap
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, (lbl, cnt))| format!("{}. {} ({} votes)", idx + 1, lbl, cnt))
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    let status = if expired_snap { "Closed" } else { "Open" };
                                    let system_context = format!(
                                        "Nostr Poll (NIP-88 kind 1068)\nStatus: {status}\nUnique voters: {total_votes_snap}\n\nQuestion:\n{poll_q}\n\nOptions & current tallies:\n{options_block}"
                                    );
                                    let excerpt = if poll_q.chars().count() > 240 {
                                        format!("{}…", poll_q.chars().take(240).collect::<String>())
                                    } else {
                                        poll_q.clone()
                                    };
                                    crate::stores::ai_chat_seed_store::open_quick_ai(
                                        crate::stores::ai_chat_seed_store::AiContextPayload {
                                            kind: crate::stores::ai_chat_seed_store::AiContextKind::Poll,
                                            title: "Nostr Poll".to_string(),
                                            subtitle: Some(format!("{status} · {total_votes_snap} voter(s)")),
                                            excerpt,
                                            system_context,
                                            source_route: Some(Route::Note {
                                                note_id: note_id_snap.clone(),
                                                from_voice: None,
                                            }),
                                            suggested_prompts: vec![
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Analyze options",
                                                    "Compare the trade-offs between each option in this poll neutrally.",
                                                ),
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Pros & cons",
                                                    "List the main pros and cons for the leading options.",
                                                ),
                                                crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                    "Missing nuances",
                                                    "What important context or alternative option might be missing from this poll?",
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
        if *show_results_sheet.read() {
            {
                let denom = if is_multi { unique_voters.max(1) } else { total_selections.max(1) };
                let sheet_options: Vec<PollResultsOption> = poll_options
                    .iter()
                    .map(|opt| {
                        let vc = *results_map.get(&opt.id).unwrap_or(&0);
                        let pct = if total_selections > 0 {
                            ((vc as f32 / denom as f32) * 100.0).min(100.0)
                        } else {
                            0.0
                        };
                        PollResultsOption {
                            id: opt.id.clone(),
                            label: opt.text.clone(),
                            vote_count: vc,
                            sats: None,
                            percentage: pct,
                        }
                    })
                    .collect();
                rsx! {
                    PollResultsSheet {
                        title: event.content.clone(),
                        options: sheet_options,
                        voters: voters_list.clone(),
                        integrity: PollTallyIntegrity {
                            verified_votes: total_selections,
                            unique_voters,
                            pending: 0,
                            rejected: 0,
                            truncated: false,
                            is_zap_poll: false,
                        },
                        on_close: move |_| show_results_sheet.set(false),
                    }
                }
            }
        }
        if *show_zap_modal.read() {
            {
                let meta = author_metadata.read();
                let recipient_name = meta
                    .as_ref()
                    .and_then(crate::stores::profiles::display_name_or_name)
                    .unwrap_or_else(|| truncate_pubkey(&event.pubkey.to_string()));
                let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                rsx! {
                    ZapModal {
                        recipient_pubkey: event.pubkey.to_hex(),
                        recipient_name: recipient_name,
                        lud16: lud16,
                        lud06: lud06,
                        event_id: Some(event_id.to_hex()),
                        zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                        zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                        on_close: move |_| show_zap_modal.set(false),
                    }
                }
            }
        }
        if *show_comment_composer.read() {
            ReplyComposer {
                target: event.clone(),
                root_event: None,
                on_close: move |_| {
                    show_comment_composer.set(false);
                },
                on_success: move |comment_event: NostrEvent| {
                    if on_comment_created.is_none() {
                        let current = *reply_count.read();
                        reply_count.set((current + 1).min(501));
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
                                    let current_count = *repost_count.peek();
                                    if current_count > 0 {
                                        repost_count.set(current_count - 1);
                                    }
                                    is_reposting.set(false);
                                }
                                Err(e) => {
                                    log::error!("Failed to undo repost: {}", e);
                                    is_reposting.set(false);
                                }
                            }
                        });
                    }
                },
                on_cancel: move |_| {
                    show_undo_repost_confirm.set(false);
                },
            }
        }
    }
}

#[cfg(test)]
fn deduplicate_votes(events: Vec<NostrEvent>) -> Vec<NostrEvent> {
    subscription_coordinator::deduplicate_poll_votes(events)
}

fn extract_vote_option_ids(vote_event: &NostrEvent, poll: Option<&Poll>) -> HashSet<String> {
    let valid_ids: Option<HashSet<&str>> =
        poll.map(|p| p.options.iter().map(|o| o.id.as_str()).collect());
    let is_single = poll.is_none_or(|p| matches!(p.r#type, PollType::SingleChoice));
    let mut picked = HashSet::new();
    for tag in vote_event.tags.iter() {
        let Ok(Nip88Tag::PollResponse(option_id)) = Nip88Tag::try_from(tag) else {
            continue;
        };
        let is_valid = valid_ids
            .as_ref()
            .is_none_or(|valid| valid.contains(option_id.as_str()));
        if is_valid {
            picked.insert(option_id);
        }
        // NIP-88: for singlechoice polls, strictly the FIRST `response` tag is
        // considered the actual response (even if invalid — never skip to a later tag).
        if is_single {
            break;
        }
    }
    picked
}

fn extract_poll_voters(poll: &Poll, vote_events: &[NostrEvent]) -> Vec<PollVoterEntry> {
    let valid_ids: HashSet<&str> = poll.options.iter().map(|o| o.id.as_str()).collect();
    let is_single_choice = matches!(poll.r#type, PollType::SingleChoice);
    let mut voters = Vec::new();
    for vote_event in vote_events {
        if let Some(ends_at) = poll.ends_at
            && vote_event.created_at > ends_at
        {
            continue;
        }
        let mut seen_in_event: HashSet<String> = HashSet::new();
        let mut ordered_picks: Vec<String> = Vec::new();
        for tag in vote_event.tags.iter() {
            let Ok(Nip88Tag::PollResponse(option_id)) = Nip88Tag::try_from(tag) else {
                continue;
            };
            if valid_ids.contains(option_id.as_str()) && seen_in_event.insert(option_id.clone()) {
                ordered_picks.push(option_id);
            }
            if is_single_choice {
                break;
            }
        }
        if !ordered_picks.is_empty() {
            voters.push(PollVoterEntry {
                pubkey_hex: vote_event.pubkey.to_hex(),
                option_ids: ordered_picks,
                sats: None,
                created_at: vote_event.created_at.as_secs(),
            });
        }
    }
    voters
}

fn calculate_poll_results(poll: &Poll, vote_events: &[NostrEvent]) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let valid_ids: HashSet<&str> = poll.options.iter().map(|o| o.id.as_str()).collect();
    for option in &poll.options {
        counts.insert(option.id.clone(), 0);
    }
    let is_single_choice = matches!(poll.r#type, PollType::SingleChoice);
    for vote_event in vote_events.iter() {
        if let Some(ends_at) = poll.ends_at
            && vote_event.created_at > ends_at
        {
            continue;
        }
        let mut seen_in_event: HashSet<String> = HashSet::new();
        for tag in vote_event.tags.iter() {
            let Ok(Nip88Tag::PollResponse(option_id)) = Nip88Tag::try_from(tag) else {
                continue;
            };
            if valid_ids.contains(option_id.as_str())
                && seen_in_event.insert(option_id.clone())
            {
                *counts.get_mut(option_id.as_str()).unwrap() += 1;
            }
            if is_single_choice {
                break;
            }
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::prelude::Timestamp;

    #[test]
    fn deduplicate_votes_tiebreaks_same_timestamp_by_lowest_event_id() {
        let voter = Keys::generate();
        let ts = Timestamp::from(1_700_000_000);
        let v1 = EventBuilder::new(Kind::PollResponse, "")
            .custom_created_at(ts)
            .tag(Tag::custom("response", ["opt-a"]))
            .finalize(&voter)
            .unwrap();
        let v2 = EventBuilder::new(Kind::PollResponse, "")
            .custom_created_at(ts)
            .tag(Tag::custom("response", ["opt-b"]))
            .finalize(&voter)
            .unwrap();
        let expected_id = v1.id.min(v2.id);

        let d1 = deduplicate_votes(vec![v1.clone(), v2.clone()]);
        let d2 = deduplicate_votes(vec![v2, v1]);
        assert_eq!(d1.len(), 1);
        assert_eq!(d2.len(), 1);
        assert_eq!(d1[0].id, expected_id);
        assert_eq!(d2[0].id, expected_id);
    }

    #[test]
    fn extract_poll_voters_respects_single_and_multi_choice_rules() {
        let author = Keys::generate();
        let voter = Keys::generate();
        let poll_ev = EventBuilder::new(Kind::Poll, "Pick languages")
            .tags([
                Tag::custom("option", ["a", "Rust"]),
                Tag::custom("option", ["b", "Zig"]),
                Tag::custom("polltype", ["multiplechoice"]),
            ])
            .finalize(&author)
            .unwrap();
        let poll = Poll::from_event(&poll_ev).unwrap();
        let vote = EventBuilder::new(Kind::PollResponse, "")
            .tags([
                Tag::custom("response", ["a"]),
                Tag::custom("response", ["b"]),
                Tag::custom("response", ["invalid"]),
            ])
            .finalize(&voter)
            .unwrap();
        let voters = extract_poll_voters(&poll, &[vote]);
        assert_eq!(voters.len(), 1);
        assert_eq!(voters[0].option_ids, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn single_choice_inspects_strictly_first_response_tag() {
        let author = Keys::generate();
        let voter_invalid_first = Keys::generate();
        let voter_valid_first = Keys::generate();
        let poll_ev = EventBuilder::new(Kind::Poll, "One choice")
            .tags([
                Tag::custom("option", ["a", "Alpha"]),
                Tag::custom("option", ["b", "Beta"]),
                Tag::custom("polltype", ["singlechoice"]),
            ])
            .finalize(&author)
            .unwrap();
        let poll = Poll::from_event(&poll_ev).unwrap();

        // First response tag is invalid -> entire vote must NOT fall through to "b".
        let bad_first = EventBuilder::new(Kind::PollResponse, "")
            .tags([
                Tag::custom("response", ["nonexistent"]),
                Tag::custom("response", ["b"]),
            ])
            .finalize(&voter_invalid_first)
            .unwrap();
        assert!(extract_vote_option_ids(&bad_first, Some(&poll)).is_empty());

        // First response tag is valid "a" -> second response "b" is ignored.
        let good_first = EventBuilder::new(Kind::PollResponse, "")
            .tags([
                Tag::custom("response", ["a"]),
                Tag::custom("response", ["b"]),
            ])
            .finalize(&voter_valid_first)
            .unwrap();
        let picks = extract_vote_option_ids(&good_first, Some(&poll));
        assert_eq!(picks.len(), 1);
        assert!(picks.contains("a"));

        let counts = calculate_poll_results(&poll, &[bad_first.clone(), good_first.clone()]);
        assert_eq!(counts.get("a"), Some(&1));
        assert_eq!(counts.get("b"), Some(&0));

        let voters = extract_poll_voters(&poll, &[bad_first, good_first]);
        assert_eq!(voters.len(), 1);
        assert_eq!(voters[0].option_ids, vec!["a".to_string()]);
    }
}
