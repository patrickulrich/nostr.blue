use crate::components::poll::form_helpers::{
    current_user_has_lightning_address, extract_poll_hashtags, parse_zap_poll_bounds,
    user_write_relays, validate_poll_end_time, PollFormat,
};
use crate::components::{PollOptionData, PollOptionList};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{auth_store, nostr_client};
use crate::utils::generate_option_id;
use crate::utils::nips::zap_poll::ZapPollBuildParams;
use dioxus::prelude::*;
use nostr::nips::nip88::{PollOption, PollType};

#[component]
pub fn PollNew() -> Element {
    let navigator = navigator();
    let nav_close = navigator;
    let nav_publish = navigator;
    let nav_effect = navigator;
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
    let mut hashtags_input = use_signal(String::new);
    let mut min_sats_input = use_signal(String::new);
    let mut max_sats_input = use_signal(String::new);
    let mut consensus_threshold_input = use_signal(String::new);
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
        let tags = hashtags_input.read();
        let min_s = min_sats_input.read();
        let max_s = max_sats_input.read();
        let thresh = consensus_threshold_input.read();
        calculate_multi_hash(&[&q, &opts_joined, &tags, &min_s, &max_s, &thresh])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);
    let can_publish = use_memo(move || {
        let question = poll_question.read();
        let opts = options.read();
        !question.trim().is_empty()
            && opts.len() >= 2
            && opts.len() <= 10
            && opts.iter().all(|opt| !opt.text.trim().is_empty())
            && !*is_publishing.read()
    });
    let handle_close = move |_| {
        nav_close.go_back();
    };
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
        let hashtags_val = hashtags_input.read().clone();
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
        is_publishing.set(true);
        error_message.set(None);
        let nav_spawn = nav_publish;
        let unsaved_guard = unsaved;
        spawn(async move {
            let hashtags = extract_poll_hashtags(&question, &hashtags_val);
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
                    nostr_client::publish_poll(
                        question,
                        poll_type_val,
                        poll_options,
                        relays,
                        ends_at,
                        hashtags,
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
                        hashtags,
                    };
                    nostr_client::publish_zap_poll(params, relays).await
                }
            };
            match result {
                Ok(event_id) => {
                    log::info!("Poll published successfully: {}", event_id);
                    unsaved_guard.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    nav_spawn.push(crate::routes::Route::Polls {});
                }
                Err(e) => {
                    log::error!("Failed to publish poll: {}", e);
                    error_message.set(Some(format!("Failed to publish: {}", e)));
                    is_publishing.set(false);
                }
            }
        });
    };
    use_effect(move || {
        if !*is_authenticated.read() {
            nav_effect.push(crate::routes::Route::Home {
                list: String::new(),
            });
        }
    });
    if !*is_authenticated.read() {
        return rsx! {
            div { class: "flex items-center justify-center h-screen", "Redirecting..." }
        };
    }
    let missing_lightning_addr = *poll_format.read() == PollFormat::Zap
        && current_user_has_lightning_address() == Some(false);
    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "border-b border-border bg-background sticky top-0 z-10",
                div { class: "max-w-4xl mx-auto px-4 py-4 flex items-center justify-between",
                    div { class: "flex items-center gap-4",
                        button {
                            class: "text-muted-foreground hover:text-foreground transition",
                            onclick: handle_close,
                            crate::components::icons::ChevronLeftAlt3Icon { class: "w-6 h-6".to_string() }
                        }
                        h1 { class: "text-2xl font-bold", "📊 Create Poll" }
                    }
                    button {
                        class: if *can_publish.read() { "px-6 py-2 bg-primary text-primary-foreground font-semibold rounded-lg hover:bg-primary/90 transition" } else { "px-6 py-2 bg-muted text-muted-foreground font-semibold rounded-lg cursor-not-allowed" },
                        disabled: !*can_publish.read(),
                        onclick: handle_publish,
                        if *is_publishing.read() {
                            "Publishing..."
                        } else if *poll_format.read() == PollFormat::Zap {
                            "⚡ Publish Zap Poll"
                        } else {
                            "Publish Poll"
                        }
                    }
                }
            }
            div { class: "max-w-4xl mx-auto px-4 py-8",
                if let Some(err) = error_message.read().as_ref() {
                    div { class: "mb-4 p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive",
                        "{err}"
                    }
                }
                div { class: "space-y-6",
                    div {
                        label { class: "block text-sm font-medium mb-2", "Poll Format" }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            button {
                                r#type: "button",
                                class: if *poll_format.read() == PollFormat::Standard {
                                    "p-3 rounded-lg border-2 border-primary bg-primary/10 text-left transition"
                                } else {
                                    "p-3 rounded-lg border border-border hover:border-primary/60 text-left transition"
                                },
                                onclick: move |_| poll_format.set(PollFormat::Standard),
                                div { class: "font-semibold text-sm", "📊 Standard Poll (NIP-88)" }
                                div { class: "text-xs text-muted-foreground mt-0.5",
                                    "Free votes (single or multiple choice)"
                                }
                            }
                            button {
                                r#type: "button",
                                class: if *poll_format.read() == PollFormat::Zap {
                                    "p-3 rounded-lg border-2 border-amber-500 bg-amber-500/10 text-left transition"
                                } else {
                                    "p-3 rounded-lg border border-border hover:border-amber-500/60 text-left transition"
                                },
                                onclick: move |_| poll_format.set(PollFormat::Zap),
                                div { class: "font-semibold text-sm", "⚡ Zap Poll (Kind 6969)" }
                                div { class: "text-xs text-muted-foreground mt-0.5",
                                    "Weighted by verified Lightning zap receipts"
                                }
                            }
                        }
                        if missing_lightning_addr {
                            div { class: "mt-3 p-3 rounded-lg bg-amber-500/10 border border-amber-500/30 text-amber-700 dark:text-amber-300 text-sm",
                                "Your profile has no Lightning address (lud16/lud06). Add one in Edit Profile so voters can zap your poll."
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Poll Question" }
                        textarea {
                            class: "w-full px-4 py-3 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                            placeholder: "What's your question?",
                            rows: "3",
                            value: "{poll_question}",
                            oninput: move |evt| {
                                poll_question.set(evt.value());
                            },
                        }
                        p { class: "mt-1 text-sm text-muted-foreground",
                            "Hashtags in the question will be automatically extracted (e.g., #nostr #bitcoin)"
                        }
                    }
                    if *poll_format.read() == PollFormat::Standard {
                        div {
                            label { class: "block text-sm font-medium mb-2", "Poll Type" }
                            div { class: "flex gap-4",
                                label { class: "flex items-center gap-2 cursor-pointer",
                                    input {
                                        r#type: "radio",
                                        name: "poll-type",
                                        class: "w-4 h-4 text-primary",
                                        checked: *poll_type.read() == PollType::SingleChoice,
                                        onchange: move |_| poll_type.set(PollType::SingleChoice),
                                    }
                                    span { class: "flex items-center gap-2", "Single Choice" }
                                }
                                label { class: "flex items-center gap-2 cursor-pointer",
                                    input {
                                        r#type: "radio",
                                        name: "poll-type",
                                        class: "w-4 h-4 text-primary",
                                        checked: *poll_type.read() == PollType::MultipleChoice,
                                        onchange: move |_| poll_type.set(PollType::MultipleChoice),
                                    }
                                    span { class: "flex items-center gap-2", "Multiple Choice" }
                                }
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 sm:grid-cols-3 gap-4 p-4 rounded-lg border border-border bg-card/40",
                            div {
                                label { class: "block text-sm font-medium mb-1", "Min Sats (optional)" }
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    placeholder: "e.g. 21",
                                    value: "{min_sats_input}",
                                    oninput: move |evt| min_sats_input.set(evt.value()),
                                }
                            }
                            div {
                                label { class: "block text-sm font-medium mb-1", "Max Sats (optional)" }
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    placeholder: "e.g. 10000",
                                    value: "{max_sats_input}",
                                    oninput: move |evt| max_sats_input.set(evt.value()),
                                }
                            }
                            div {
                                label { class: "block text-sm font-medium mb-1", "Consensus % (optional)" }
                                input {
                                    r#type: "number",
                                    min: "1",
                                    max: "100",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    placeholder: "1–100",
                                    value: "{consensus_threshold_input}",
                                    oninput: move |evt| consensus_threshold_input.set(evt.value()),
                                }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Options (2-10)" }
                        PollOptionList { options, on_change: handle_options_change }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Poll Duration" }
                        div { class: "flex gap-2 flex-wrap",
                            for preset in ["1hour", "1day", "3days", "1week", "custom"] {
                                button {
                                    key: "{preset}",
                                    r#type: "button",
                                    class: if *end_time_preset.read() == preset { "px-4 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary font-medium" } else { "px-4 py-2 rounded-lg border border-border hover:border-primary transition" },
                                    onclick: move |_| end_time_preset.set(preset.to_string()),
                                    {
                                        match preset {
                                            "1hour" => "1 Hour",
                                            "1day" => "1 Day",
                                            "3days" => "3 Days",
                                            "1week" => "1 Week",
                                            "custom" => "Custom",
                                            _ => preset,
                                        }
                                    }
                                }
                            }
                        }
                        if *end_time_preset.read() == "custom" {
                            div { class: "mt-3",
                                input {
                                    r#type: "datetime-local",
                                    class: "px-4 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    value: "{custom_end_time}",
                                    oninput: move |evt| custom_end_time.set(evt.value()),
                                }
                                p { class: "mt-1 text-sm text-muted-foreground",
                                    "Set a custom end date and time for this poll"
                                }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Additional Hashtags (optional)" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "bitcoin, nostr, poll (comma separated)",
                            value: "{hashtags_input}",
                            oninput: move |evt| hashtags_input.set(evt.value()),
                        }
                        p { class: "mt-1 text-sm text-muted-foreground",
                            "These will be added in addition to hashtags found in your question"
                        }
                    }
                    div { class: "p-4 bg-muted/30 rounded-lg",
                        h3 { class: "font-semibold mb-2", "💡 Tips for creating great polls" }
                        ul { class: "space-y-1 text-sm text-muted-foreground list-disc list-inside",
                            li { "Keep your question clear and concise" }
                            li { "Provide balanced, mutually exclusive options for single-choice polls" }
                            li {
                                "Use Zap Polls when you want sybil-resistant voting weighted by Lightning sats"
                            }
                            li {
                                "Set an appropriate duration based on your audience's timezone and activity"
                            }
                        }
                    }
                }
            }
        }
    }
}
