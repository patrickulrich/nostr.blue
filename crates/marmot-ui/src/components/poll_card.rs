//! Encrypted Marmot Polls (`kind 1068` poll + `kind 1018` votes) and
//! `CreatePollModal`.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_icons::{CheckIcon, ClockIcon, PlusIcon, PollIcon, SpinnerIcon, XIcon};
use nostrblue_platform::timestamp::now_secs;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, KIND_INNER_POLL, KIND_INNER_POLL_RESPONSE,
};
use nostrblue_shared_ui::components::{Modal, ModalSize};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use super::message_index::{POLL_REVISION_TAG, parse_poll};

#[component]
pub fn MarmotPollCard(
    group_id: String,
    message: DecryptedMarmotMessage,
    votes: HashMap<String, Vec<String>>,
    our_pubkey_hex: String,
    #[props(default = 0)] current_revision: i64,
    #[props(default = false)] is_disbanded: bool,
) -> Element {
    let toast = consume_toast();
    let voting = use_signal(|| false);
    let mut selected_multi: Signal<Option<Vec<String>>> = use_signal(|| None);
    let local_revision = use_signal(|| current_revision);

    let poll = parse_poll(&message);
    let valid_option_ids: HashSet<&str> = poll.options.iter().map(|o| o.id.as_str()).collect();
    let now = now_secs();
    let is_ended = poll.ends_at.is_some_and(|end| end <= now) || is_disbanded;

    // Defensive tally: enforce unique valid options per voter and single-choice limit
    // so ballot stuffing cannot inflate option counts or total voter tallies.
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut total_voters: usize = 0;
    let our_pk_lower = our_pubkey_hex.to_ascii_lowercase();
    let mut my_votes: Vec<String> = Vec::new();
    for (voter_pk, chosen) in &votes {
        let mut unique_valid: Vec<String> = Vec::new();
        for opt_id in chosen {
            if valid_option_ids.contains(opt_id.as_str())
                && !unique_valid.iter().any(|existing| existing == opt_id)
            {
                unique_valid.push(opt_id.clone());
            }
        }
        if unique_valid.is_empty() || (!poll.multiple_choice && unique_valid.len() != 1) {
            continue;
        }
        total_voters += 1;
        for opt_id in &unique_valid {
            *counts.entry(opt_id.clone()).or_insert(0) += 1;
        }
        if voter_pk.eq_ignore_ascii_case(&our_pk_lower) {
            my_votes = unique_valid;
        }
    }

    let submit_vote = {
        let gid = group_id.clone();
        let poll_id = message.event_id.clone();
        let valid_ids: HashSet<String> =
            poll.options.iter().map(|o| o.id.clone()).collect();
        let multiple_choice = poll.multiple_choice;
        move |option_ids: Vec<String>| {
            let mut voting = voting;
            let mut local_revision = local_revision;
            let mut selected_multi = selected_multi;
            if *voting.peek() || is_ended {
                return;
            }
            let mut deduped: Vec<String> = Vec::new();
            for id in option_ids {
                if valid_ids.contains(&id) && !deduped.iter().any(|existing| existing == &id) {
                    deduped.push(id);
                }
            }
            if !multiple_choice && deduped.len() > 1 {
                deduped.truncate(1);
            }
            let next_rev = (*local_revision.peek())
                .max(current_revision)
                .saturating_add(1)
                .max(1);
            local_revision.set(next_rev);
            let gid = gid.clone();
            let poll_id = poll_id.clone();
            let toast = toast;
            voting.set(true);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    voting.set(false);
                    return;
                };
                let mut tags = vec![
                    vec!["e".to_string(), poll_id],
                    vec![POLL_REVISION_TAG.to_string(), next_rev.to_string()],
                ];
                for id in deduped {
                    tags.push(vec!["response".to_string(), id]);
                }
                match port
                    .send_group_rumor(gid, KIND_INNER_POLL_RESPONSE, String::new(), tags)
                    .await
                {
                    Ok(_) => selected_multi.set(None),
                    Err(e) => toast.error(format!("Vote failed: {e}"), ToastOptions::new()),
                }
                voting.set(false);
            });
        }
    };

    rsx! {
        div { class: "rounded-xl border border-border bg-card/90 p-3 space-y-2.5 min-w-[240px] max-w-md",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-1.5 text-xs font-semibold text-primary",
                    PollIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span {
                        if poll.multiple_choice { "Encrypted Multi-Choice Poll" } else { "Encrypted Poll" }
                    }
                }
                if let Some(end) = poll.ends_at {
                    span { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground",
                        ClockIcon { class: "w-3 h-3".to_string() }
                        if is_ended {
                            "Ended"
                        } else {
                            {
                                let rem = end.saturating_sub(now);
                                if rem >= 86_400 {
                                    format!("{}d left", rem / 86_400)
                                } else if rem >= 3_600 {
                                    format!("{}h left", rem / 3_600)
                                } else {
                                    format!("{}m left", (rem / 60).max(1))
                                }
                            }
                        }
                    }
                }
            }
            p { class: "text-sm font-semibold text-foreground whitespace-pre-wrap break-words",
                "{poll.question}"
            }
            div { class: "space-y-1.5",
                for opt in poll.options.clone() {
                    {
                        let count = counts.get(&opt.id).copied().unwrap_or(0);
                        let pct = (count * 100)
                            .checked_div(total_voters)
                            .unwrap_or(0)
                            .min(100);
                        let is_my_vote = my_votes.contains(&opt.id);
                        let is_multi_checked = selected_multi
                            .read()
                            .as_ref()
                            .map(|sel| sel.contains(&opt.id))
                            .unwrap_or(is_my_vote);
                        let opt_id_click = opt.id.clone();
                        let seed_votes = my_votes.clone();
                        let submit_click = submit_vote.clone();
                        rsx! {
                            button {
                                key: "poll-opt-{opt.id}",
                                r#type: "button",
                                disabled: is_ended || *voting.read(),
                                class: if is_multi_checked || (!poll.multiple_choice && is_my_vote) {
                                    "relative w-full text-left overflow-hidden rounded-lg border border-primary/60 bg-primary/5 px-3 py-2 text-xs transition cursor-pointer disabled:cursor-default"
                                } else {
                                    "relative w-full text-left overflow-hidden rounded-lg border border-border bg-background hover:bg-accent/50 px-3 py-2 text-xs transition cursor-pointer disabled:cursor-default"
                                },
                                onclick: move |_| {
                                    if poll.multiple_choice {
                                        let mut next = selected_multi
                                            .peek()
                                            .clone()
                                            .unwrap_or_else(|| seed_votes.clone());
                                        if let Some(pos) = next.iter().position(|x| x == &opt_id_click) {
                                            next.remove(pos);
                                        } else {
                                            next.push(opt_id_click.clone());
                                        }
                                        selected_multi.set(Some(next));
                                    } else if is_my_vote {
                                        // Clicking the selected single-choice option withdraws the vote.
                                        submit_click(Vec::new());
                                    } else {
                                        submit_click(vec![opt_id_click.clone()]);
                                    }
                                },
                                // Progress bar background
                                div {
                                    class: "absolute inset-y-0 left-0 bg-primary/15 transition-all pointer-events-none",
                                    style: "width: {pct}%;",
                                }
                                div { class: "relative flex items-center justify-between gap-2",
                                    span { class: "flex items-center gap-1.5 font-medium text-foreground truncate",
                                        if is_multi_checked || (!poll.multiple_choice && is_my_vote) {
                                            CheckIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                        }
                                        span { class: "truncate", "{opt.label}" }
                                    }
                                    span { class: "text-[11px] font-medium text-muted-foreground shrink-0",
                                        "{count} ({pct}%)"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if poll.multiple_choice && !is_ended && selected_multi.read().is_some() {
                {
                    let submit_multi = submit_vote.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            disabled: *voting.read(),
                            class: "w-full py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                if let Some(chosen) = selected_multi.peek().clone() {
                                    submit_multi(chosen);
                                }
                            },
                            "Submit Vote"
                        }
                    }
                }
            }
            div { class: "flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                span {
                    "{total_voters} "
                    if total_voters == 1 { "vote" } else { "votes" }
                }
                if !is_ended && !my_votes.is_empty() {
                    button {
                        r#type: "button",
                        disabled: *voting.read(),
                        class: "text-xs font-medium text-muted-foreground hover:text-foreground underline cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            submit_vote(Vec::new());
                        },
                        "Withdraw vote"
                    }
                }
            }
        }
    }
}

#[component]
pub fn CreatePollModal(
    open: Signal<bool>,
    group_id: String,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let mut question = use_signal(String::new);
    let mut options = use_signal(|| vec![String::new(), String::new()]);
    let mut multiple_choice = use_signal(|| false);
    let mut duration_hours = use_signal(|| 24u64);
    let mut submitting = use_signal(|| false);

    let can_submit = !question.read().trim().is_empty()
        && options
            .read()
            .iter()
            .filter(|o| !o.trim().is_empty())
            .count()
            >= 2
        && !*submitting.read();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            title: Some("Create Encrypted Poll".to_string()),
            size: Some(ModalSize::Md),
            div { class: "p-4 space-y-4",
                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold text-foreground block", "Question" }
                    input {
                        r#type: "text",
                        placeholder: "Ask the group something…",
                        value: "{question}",
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        oninput: move |e| question.set(e.value()),
                    }
                }
                div { class: "space-y-2",
                    label { class: "text-xs font-semibold text-foreground block", "Options" }
                    for (idx, opt_val) in options.read().clone().into_iter().enumerate() {
                        div {
                            key: "new-poll-opt-{idx}",
                            class: "flex items-center gap-2",
                            input {
                                r#type: "text",
                                placeholder: format!("Option {}", idx + 1),
                                value: "{opt_val}",
                                class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                oninput: move |e| {
                                    let val = e.value();
                                    let mut next = options.peek().clone();
                                    if idx < next.len() {
                                        next[idx] = val;
                                    }
                                    options.set(next);
                                },
                            }
                            if options.read().len() > 2 {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-lg text-muted-foreground hover:text-destructive hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let mut next = options.peek().clone();
                                        if idx < next.len() {
                                            next.remove(idx);
                                            options.set(next);
                                        }
                                    },
                                    XIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                    if options.read().len() < 8 {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 text-xs font-medium text-primary hover:underline cursor-pointer",
                            onclick: move |_| {
                                let mut next = options.peek().clone();
                                next.push(String::new());
                                options.set(next);
                            },
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            "Add option"
                        }
                    }
                }
                div { class: "flex items-center justify-between gap-3 pt-1",
                    label { class: "inline-flex items-center gap-2 text-xs text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: *multiple_choice.read(),
                            onchange: move |e| multiple_choice.set(e.checked()),
                        }
                        "Allow multiple choices"
                    }
                    select {
                        class: "px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                        value: "{duration_hours}",
                        onchange: move |e| {
                            if let Ok(h) = e.value().parse::<u64>() {
                                duration_hours.set(h);
                            }
                        },
                        option { value: "0", "No deadline" }
                        option { value: "1", "1 hour" }
                        option { value: "24", "24 hours" }
                        option { value: "168", "7 days" }
                    }
                }
                div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/60",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: !can_submit,
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                        onclick: move |_| {
                            if *submitting.peek() {
                                return;
                            }
                            let q = question.peek().trim().to_string();
                            let opts: Vec<String> = options
                                .peek()
                                .iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            if q.is_empty() || opts.len() < 2 {
                                return;
                            }
                            let multi = *multiple_choice.peek();
                            let dur_h = *duration_hours.peek();
                            let gid = group_id.clone();
                            let toast = toast;
                            submitting.set(true);
                            spawn(async move {
                                let Some(port) = marmot_ui_port() else {
                                    submitting.set(false);
                                    return;
                                };
                                let mut tags: Vec<Vec<String>> = opts
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, label)| {
                                        vec![
                                            "option".to_string(),
                                            format!("opt{}", i + 1),
                                            label,
                                        ]
                                    })
                                    .collect();
                                tags.push(vec![
                                    "polltype".to_string(),
                                    if multi {
                                        "multiplechoice".to_string()
                                    } else {
                                        "singlechoice".to_string()
                                    },
                                ]);
                                if dur_h > 0 {
                                    let ends = now_secs().saturating_add(dur_h.saturating_mul(3_600));
                                    tags.push(vec!["endsAt".to_string(), ends.to_string()]);
                                }
                                match port.send_group_rumor(gid, KIND_INNER_POLL, q, tags).await {
                                    Ok(_) => {
                                        question.set(String::new());
                                        options.set(vec![String::new(), String::new()]);
                                        on_close.call(());
                                    }
                                    Err(e) => {
                                        toast.error(format!("Failed to create poll: {e}"), ToastOptions::new());
                                    }
                                }
                                submitting.set(false);
                            });
                        },
                        if *submitting.read() {
                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            span { "Creating…" }
                        } else {
                            span { "Send Poll" }
                        }
                    }
                }
            }
        }
    }
}
