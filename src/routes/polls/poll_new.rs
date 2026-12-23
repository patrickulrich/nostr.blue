//! Poll Composer (NIP-88 Kind 1068 & Zap Polls Kind 6969).
//!
//! Modernized on `ComposerShell` with `ComposerSegmentedControl`,
//! `ComposerTagChips`, `NostrPublishOptionsBar`, and a live Poll Card preview.

use crate::components::icons::{AlertTriangleIcon, ClockIcon, PollIcon, ZapIcon};
use crate::components::poll::form_helpers::{
    current_user_has_lightning_address, extract_poll_hashtags, parse_zap_poll_bounds,
    user_write_relays, validate_poll_end_time, PollFormat,
};
use crate::components::toast::show_queued_toast;
use crate::components::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, PollOptionData,
    PollOptionList, SegmentedOption,
};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::utils::generate_option_id;
use crate::utils::nips::zap_poll::ZapPollBuildParams;
use dioxus::prelude::*;
use dioxus_primitives::toast::consume_toast;
use nostr::nips::nip88::{PollOption, PollType};

#[component]
pub fn PollNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut poll_format = use_signal(|| PollFormat::Standard);
    let mut poll_question = use_signal(String::new);
    let mut poll_type = use_signal(|| PollType::SingleChoice);
    let mut options = use_signal(|| {
        vec![
            PollOptionData {
                id: generate_option_id(),
                text: String::new(),
            },
            PollOptionData {
                id: generate_option_id(),
                text: String::new(),
            },
        ]
    });
    let mut end_time_preset = use_signal(|| String::from("1day"));
    let mut custom_end_time = use_signal(String::new);
    let hashtags = use_signal(Vec::<String>::new);
    let mut min_sats_input = use_signal(String::new);
    let mut max_sats_input = use_signal(String::new);
    let mut consensus_threshold_input = use_signal(String::new);
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut preview_mode = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);

    let content_hash = use_memo(move || {
        let q = poll_question.read();
        let opts_joined = options
            .read()
            .iter()
            .map(|opt| opt.text.as_str())
            .collect::<Vec<_>>()
            .join("\0");
        let tags = hashtags.read().join(",");
        let min_s = min_sats_input.read();
        let max_s = max_sats_input.read();
        let thresh = consensus_threshold_input.read();
        calculate_multi_hash(&[&q, &opts_joined, &tags, &min_s, &max_s, &thresh])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = use_memo(move || {
        let question = poll_question.read();
        let opts = options.read();
        !question.trim().is_empty()
            && opts.len() >= 2
            && opts.len() <= 10
            && opts.iter().all(|opt| !opt.text.trim().is_empty())
            && !*is_publishing.read()
            && *HAS_SIGNER.read()
    });

    let handle_options_change = move |new_options: Vec<PollOptionData>| {
        options.set(new_options);
    };

    let handle_publish = move |_| {
        if !*can_publish.read() {
            return;
        }
        let format_val = *poll_format.read();
        let question = poll_question.read().clone();
        let poll_type_val = *poll_type.read();
        let options_val = options.read().clone();
        let hashtags_joined = hashtags.read().join(",");
        let end_time_preset_val = end_time_preset.read().clone();
        let custom_end_time_val = custom_end_time.read().clone();
        let ends_at = match validate_poll_end_time(&end_time_preset_val, &custom_end_time_val) {
            Ok(ts) => ts,
            Err(e) => {
                error_message.set(Some(e));
                return;
            }
        };
        let zap_bounds = if format_val == PollFormat::Zap {
            match parse_zap_poll_bounds(
                &min_sats_input.read(),
                &max_sats_input.read(),
                &consensus_threshold_input.read(),
            ) {
                Ok(b) => Some(b),
                Err(e) => {
                    error_message.set(Some(e));
                    return;
                }
            }
        } else {
            None
        };
        let publish_opts = nostr_opts.read().to_publish_options();
        is_publishing.set(true);
        error_message.set(None);
        let toast_api = toast;
        spawn(async move {
            let extracted_tags = extract_poll_hashtags(&question, &hashtags_joined);
            let relays = user_write_relays();
            let result = match format_val {
                PollFormat::Standard => {
                    let poll_options: Vec<PollOption> = options_val
                        .iter()
                        .map(|opt| PollOption {
                            id: opt.id.clone(),
                            text: opt.text.clone(),
                        })
                        .collect();
                    nostr_client::publish_poll_with_options(
                        question,
                        poll_type_val,
                        poll_options,
                        relays,
                        ends_at,
                        extracted_tags,
                        publish_opts,
                    )
                    .await
                }
                PollFormat::Zap => {
                    let bounds = zap_bounds.unwrap_or_default();
                    let params = ZapPollBuildParams {
                        question,
                        options: options_val.into_iter().map(|opt| opt.text).collect(),
                        value_minimum: bounds.value_minimum,
                        value_maximum: bounds.value_maximum,
                        consensus_threshold: bounds.consensus_threshold,
                        closed_at: ends_at.map(|ts| ts.as_secs()),
                        hashtags: extracted_tags,
                    };
                    nostr_client::publish_zap_poll_with_options(params, relays, publish_opts).await
                }
            };
            match result {
                Ok(res) => {
                    log::info!("Poll published successfully: {}", res.event_id);
                    show_queued_toast(toast_api, "Poll");
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    navigator.push(Route::Polls {});
                }
                Err(e) => {
                    log::error!("Failed to publish poll: {}", e);
                    error_message.set(Some(format!("Failed to publish: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let is_zap_poll = *poll_format.read() == PollFormat::Zap;
    let missing_lightning_addr =
        is_zap_poll && current_user_has_lightning_address() == Some(false);

    let preview_tags: Vec<Vec<String>> = {
        let mut t = Vec::new();
        for opt in options.read().iter() {
            if !opt.text.trim().is_empty() {
                t.push(vec![
                    "option".to_string(),
                    opt.id.clone(),
                    opt.text.trim().to_string(),
                ]);
            }
        }
        for tag in hashtags.read().iter() {
            t.push(vec!["t".to_string(), tag.clone()]);
        }
        t
    };

    let duration_label = match end_time_preset.read().as_str() {
        "1hour" => "Ends in 1 hour",
        "1day" => "Ends in 1 day",
        "3days" => "Ends in 3 days",
        "1week" => "Ends in 1 week",
        "custom" => "Custom end time",
        _ => "Scheduled end",
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Poll),
            title: "Create Poll".to_string(),
            subtitle: Some(if is_zap_poll {
                "Zap Poll · Kind 6969 · Weighted by verified zaps".to_string()
            } else {
                "NIP-88 · Kind 1068 · Free relay-backed poll".to_string()
            }),
            width: ComposerWidth::Compact,
            back_route: Some(Route::Polls {}),
            submit_label: if is_zap_poll { "Publish Zap Poll".to_string() } else { "Publish Poll".to_string() },
            submitting_label: "Publishing…".to_string(),
            can_submit: *can_publish.read(),
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            header_actions: Some(rsx! {
                ComposerSegmentedControl {
                    compact: true,
                    options: vec![
                        SegmentedOption::new("write", "Compose"),
                        SegmentedOption::new("preview", "Preview"),
                    ],
                    value: if *preview_mode.read() { "preview".to_string() } else { "write".to_string() },
                    on_change: move |v: String| preview_mode.set(v == "preview"),
                }
            }),

            if *preview_mode.read() {
                ComposerCard {
                    title: Some("Poll Card Preview".to_string()),
                    div { class: "space-y-3",
                        div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                            if is_zap_poll {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-semibold",
                                    ZapIcon { class: "w-3 h-3".to_string() }
                                    "Zap Poll"
                                }
                            } else {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-semibold",
                                    PollIcon { class: "w-3 h-3".to_string() }
                                    if *poll_type.read() == PollType::SingleChoice { "Single Choice" } else { "Multiple Choice" }
                                }
                            }
                            span { class: "inline-flex items-center gap-1",
                                ClockIcon { class: "w-3 h-3".to_string() }
                                "{duration_label}"
                            }
                        }
                        p { class: "text-base font-semibold text-foreground",
                            if poll_question.read().trim().is_empty() {
                                "Your poll question will appear here…"
                            } else {
                                "{poll_question}"
                            }
                        }
                        div { class: "space-y-2",
                            for (idx, opt) in options.read().iter().enumerate() {
                                div {
                                    key: "prev-opt-{opt.id}",
                                    class: "px-3.5 py-2.5 rounded-xl border border-border bg-background/70 text-sm text-foreground flex items-center justify-between",
                                    span {
                                        if opt.text.trim().is_empty() {
                                            "Option {idx + 1}"
                                        } else {
                                            "{opt.text}"
                                        }
                                    }
                                    span { class: "text-xs text-muted-foreground tabular-nums", "0%" }
                                }
                            }
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Format".to_string()),
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                        button {
                            r#type: "button",
                            class: if !is_zap_poll {
                                "p-3.5 rounded-2xl border-2 border-blue-500 bg-blue-500/8 text-left transition cursor-pointer"
                            } else {
                                "p-3.5 rounded-2xl border border-border bg-background hover:border-blue-500/40 text-left transition cursor-pointer"
                            },
                            onclick: move |_| poll_format.set(PollFormat::Standard),
                            div { class: "flex items-center gap-2 font-semibold text-sm text-foreground",
                                PollIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                "Standard Poll (NIP-88)"
                            }
                            div { class: "text-xs text-muted-foreground mt-1",
                                "Free votes — single or multiple choice"
                            }
                        }
                        button {
                            r#type: "button",
                            class: if is_zap_poll {
                                "p-3.5 rounded-2xl border-2 border-amber-500 bg-amber-500/8 text-left transition cursor-pointer"
                            } else {
                                "p-3.5 rounded-2xl border border-border bg-background hover:border-amber-500/40 text-left transition cursor-pointer"
                            },
                            onclick: move |_| poll_format.set(PollFormat::Zap),
                            div { class: "flex items-center gap-2 font-semibold text-sm text-foreground",
                                ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                "Zap Poll (Kind 6969)"
                            }
                            div { class: "text-xs text-muted-foreground mt-1",
                                "Sybil-resistant votes weighted by Lightning zaps"
                            }
                        }
                    }
                    if missing_lightning_addr {
                        div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs flex items-start gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span { "Your profile has no Lightning address (lud16/lud06). Add one in Edit Profile so voters can zap your poll." }
                        }
                    }
                    if !is_zap_poll {
                        ComposerField {
                            label: "Voting mode".to_string(),
                            ComposerSegmentedControl {
                                options: vec![
                                    SegmentedOption::new("single", "Single Choice"),
                                    SegmentedOption::new("multi", "Multiple Choice"),
                                ],
                                value: if *poll_type.read() == PollType::SingleChoice {
                                    "single".to_string()
                                } else {
                                    "multi".to_string()
                                },
                                on_change: move |v: String| {
                                    poll_type.set(if v == "multi" {
                                        PollType::MultipleChoice
                                    } else {
                                        PollType::SingleChoice
                                    });
                                },
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3 pt-1",
                            ComposerField {
                                label: "Min Sats".to_string(),
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    placeholder: "e.g. 21",
                                    value: "{min_sats_input}",
                                    oninput: move |evt| min_sats_input.set(evt.value()),
                                }
                            }
                            ComposerField {
                                label: "Max Sats".to_string(),
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    placeholder: "e.g. 10000",
                                    value: "{max_sats_input}",
                                    oninput: move |evt| max_sats_input.set(evt.value()),
                                }
                            }
                            ComposerField {
                                label: "Consensus %".to_string(),
                                input {
                                    r#type: "number",
                                    min: "1",
                                    max: "100",
                                    class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    placeholder: "1–100",
                                    value: "{consensus_threshold_input}",
                                    oninput: move |evt| consensus_threshold_input.set(evt.value()),
                                }
                            }
                        }
                    }
                }

                ComposerCard {
                    title: Some("Question & Options".to_string()),
                    ComposerField {
                        label: "Poll Question".to_string(),
                        required: true,
                        helper: Some("Hashtags in the question are automatically extracted as #t tags.".to_string()),
                        textarea {
                            class: "w-full px-3.5 py-2.5 text-base rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-none transition",
                            placeholder: "What's your question?",
                            rows: "3",
                            value: "{poll_question}",
                            oninput: move |evt| poll_question.set(evt.value()),
                        }
                    }
                    ComposerField {
                        label: "Options (2–10)".to_string(),
                        required: true,
                        PollOptionList { options, on_change: handle_options_change }
                    }
                }

                ComposerCard {
                    title: Some("Duration & Tags".to_string()),
                    ComposerField {
                        label: "Poll Duration".to_string(),
                        div { class: "flex gap-1.5 flex-wrap",
                            for (preset, label) in [
                                ("1hour", "1 Hour"),
                                ("1day", "1 Day"),
                                ("3days", "3 Days"),
                                ("1week", "1 Week"),
                                ("custom", "Custom"),
                            ] {
                                button {
                                    key: "{preset}",
                                    r#type: "button",
                                    class: if *end_time_preset.read() == preset {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white transition cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs font-medium bg-background border border-border hover:bg-accent text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| end_time_preset.set(preset.to_string()),
                                    "{label}"
                                }
                            }
                        }
                        if *end_time_preset.read() == "custom" {
                            div { class: "mt-2.5",
                                input {
                                    r#type: "datetime-local",
                                    class: "px-3.5 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    value: "{custom_end_time}",
                                    oninput: move |evt| custom_end_time.set(evt.value()),
                                }
                            }
                        }
                    }
                    ComposerField {
                        label: "Additional Hashtags".to_string(),
                        ComposerTagChips {
                            tags: hashtags,
                            placeholder: "Add poll hashtags…".to_string(),
                            suggestions: vec![
                                "poll".to_string(),
                                "nostr".to_string(),
                                "bitcoin".to_string(),
                                "asknostr".to_string(),
                            ],
                            disabled: *is_publishing.read(),
                        }
                    }
                }

                ComposerCard {
                    title: Some("Nostr Publishing Options".to_string()),
                    NostrPublishOptionsBar {
                        state: nostr_opts,
                        caps: NostrOptionsCaps::POLL,
                        event_kind: if is_zap_poll { 6969 } else { 1068 },
                        preview_tags,
                        disabled: *is_publishing.read(),
                    }
                }
            }
        }
    }
}
