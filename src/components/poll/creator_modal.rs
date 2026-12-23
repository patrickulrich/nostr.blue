use super::form_helpers::{
    current_user_has_lightning_address, extract_poll_hashtags, parse_zap_poll_bounds,
    user_write_relays, validate_poll_end_time, PollFormat,
};
use super::option_list::{PollOptionData, PollOptionList};
use crate::components::modal::{DialogTitle, ModalAnchor, ModalSize};
use crate::components::Modal;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client;
use crate::utils::generate_option_id;
use crate::utils::nips::zap_poll::ZapPollBuildParams;
use dioxus::prelude::*;
use nostr::nips::nip19::Nip19Event;
use nostr::nips::nip88::{PollOption, PollType};
use nostr_sdk::prelude::{EventId, ToBech32};

#[component]
pub fn PollCreatorModal(show: Signal<bool>, on_poll_created: EventHandler<String>) -> Element {
    let open = use_signal(|| true);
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
    let mut show_advanced = use_signal(|| false);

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

    let can_publish = use_memo(move || {
        let question = poll_question.read();
        let opts = options.read();
        !question.trim().is_empty()
            && opts.len() >= 2
            && opts.len() <= 10
            && opts.iter().all(|opt| !opt.text.trim().is_empty())
            && !*is_publishing.read()
    });
    let mut reset_form = move || {
        poll_format.set(PollFormat::Standard);
        poll_question.set(String::new());
        poll_type.set(PollType::SingleChoice);
        options.set(vec![
            PollOptionData {
                id: generate_option_id(),
                text: String::new(),
            },
            PollOptionData {
                id: generate_option_id(),
                text: String::new(),
            },
        ]);
        end_time_preset.set(String::from("1day"));
        custom_end_time.set(String::new());
        hashtags_input.set(String::new());
        min_sats_input.set(String::new());
        max_sats_input.set(String::new());
        consensus_threshold_input.set(String::new());
        error_message.set(None);
        show_advanced.set(false);
        is_publishing.set(false);
        unsaved.reset();
    };
    let handle_close = move |_| {
        reset_form();
        show.set(false);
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
        let unsaved_guard = unsaved;
        spawn(async move {
            let hashtags = extract_poll_hashtags(&question, &hashtags_val);
            let relays = user_write_relays();
            if relays.is_empty() {
                log::debug!(
                    "No write relays configured, poll will be published without relay hints"
                );
            }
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
                Ok(event_id_hex) => {
                    log::info!("Poll published successfully: {}", event_id_hex);
                    unsaved_guard.mark_saved(*content_hash.peek());
                    let nevent_ref = match EventId::from_hex(&event_id_hex) {
                        Ok(eid) => {
                            let nevent = Nip19Event::new(eid);
                            format!(
                                "nostr:{}",
                                nevent.to_bech32().unwrap_or_else(|_| event_id_hex.clone()),
                            )
                        }
                        Err(_) => format!("nostr:{}", event_id_hex),
                    };
                    on_poll_created.call(nevent_ref);
                    reset_form();
                    show.set(false);
                }
                Err(e) => {
                    log::error!("Failed to publish poll: {}", e);
                    error_message.set(Some(format!("Failed to publish: {}", e)));
                    is_publishing.set(false);
                }
            }
        });
    };
    if !*show.read() {
        return rsx! {};
    }
    let missing_lightning_addr = *poll_format.read() == PollFormat::Zap
        && current_user_has_lightning_address() == Some(false);
    rsx! {
        Modal {
            open: open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Lg,
            class: "bg-background".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                reset_form();
                show.set(false);
            })),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-xl font-bold flex items-center gap-2", "📊 Create Poll" }
                button {
                    class: "text-muted-foreground hover:text-foreground transition",
                    onclick: handle_close,
                    crate::components::icons::XMarkAlt2Icon { class: "w-6 h-6".to_string() }
                }
            }
            div { class: "p-4 space-y-4 max-h-[60vh] overflow-y-auto scrollbar-styled",
                if let Some(err) = error_message.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{err}"
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Poll Format" }
                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            class: if *poll_format.read() == PollFormat::Standard {
                                "flex-1 px-3 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary text-sm font-medium"
                            } else {
                                "flex-1 px-3 py-2 rounded-lg border border-border hover:border-primary/60 text-sm transition"
                            },
                            onclick: move |_| poll_format.set(PollFormat::Standard),
                            "📊 Standard (NIP-88)"
                        }
                        button {
                            r#type: "button",
                            class: if *poll_format.read() == PollFormat::Zap {
                                "flex-1 px-3 py-2 rounded-lg border-2 border-amber-500 bg-amber-500/10 text-amber-600 dark:text-amber-400 text-sm font-medium"
                            } else {
                                "flex-1 px-3 py-2 rounded-lg border border-border hover:border-amber-500/60 text-sm transition"
                            },
                            onclick: move |_| poll_format.set(PollFormat::Zap),
                            "⚡ Zap Poll (6969)"
                        }
                    }
                    if missing_lightning_addr {
                        div { class: "mt-2 p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/30 text-amber-700 dark:text-amber-300 text-xs",
                            "Your profile has no Lightning address (lud16/lud06). Add one in Edit Profile so voters can zap your poll."
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Question" }
                    textarea {
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                        placeholder: "What's your question?",
                        rows: "2",
                        value: "{poll_question}",
                        oninput: move |evt| {
                            poll_question.set(evt.value());
                        },
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Options" }
                    PollOptionList { options, on_change: handle_options_change }
                }
                if *poll_format.read() == PollFormat::Zap {
                    div { class: "grid grid-cols-3 gap-2",
                        div {
                            label { class: "block text-xs font-medium mb-1", "Min sats" }
                            input {
                                r#type: "number",
                                min: "1",
                                class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background text-sm",
                                placeholder: "Optional",
                                value: "{min_sats_input}",
                                oninput: move |evt| min_sats_input.set(evt.value()),
                            }
                        }
                        div {
                            label { class: "block text-xs font-medium mb-1", "Max sats" }
                            input {
                                r#type: "number",
                                min: "1",
                                class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background text-sm",
                                placeholder: "Optional",
                                value: "{max_sats_input}",
                                oninput: move |evt| max_sats_input.set(evt.value()),
                            }
                        }
                        div {
                            label { class: "block text-xs font-medium mb-1", "Consensus %" }
                            input {
                                r#type: "number",
                                min: "1",
                                max: "100",
                                class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background text-sm",
                                placeholder: "1–100",
                                value: "{consensus_threshold_input}",
                                oninput: move |evt| consensus_threshold_input.set(evt.value()),
                            }
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Duration" }
                    div { class: "flex gap-2 flex-wrap",
                        for preset in ["1hour", "1day", "1week"] {
                            button {
                                key: "{preset}",
                                r#type: "button",
                                class: if *end_time_preset.read() == preset { "px-3 py-1.5 rounded-lg border-2 border-primary bg-primary/10 text-primary text-sm font-medium" } else { "px-3 py-1.5 rounded-lg border border-border hover:border-primary transition text-sm" },
                                onclick: move |_| end_time_preset.set(preset.to_string()),
                                {
                                    match preset {
                                        "1hour" => "1 Hour",
                                        "1day" => "1 Day",
                                        "1week" => "1 Week",
                                        _ => preset,
                                    }
                                }
                            }
                        }
                        if *show_advanced.read() {
                            button {
                                r#type: "button",
                                class: if *end_time_preset.read() == "custom" { "px-3 py-1.5 rounded-lg border-2 border-primary bg-primary/10 text-primary text-sm font-medium" } else { "px-3 py-1.5 rounded-lg border border-border hover:border-primary transition text-sm" },
                                onclick: move |_| end_time_preset.set("custom".to_string()),
                                "Custom"
                            }
                        }
                    }
                    if *show_advanced.read() && *end_time_preset.read() == "custom" {
                        div { class: "mt-2",
                            input {
                                r#type: "datetime-local",
                                class: "px-3 py-1.5 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary text-sm",
                                value: "{custom_end_time}",
                                oninput: move |evt| custom_end_time.set(evt.value()),
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "text-sm text-primary hover:underline flex items-center gap-1",
                    onclick: move |_| {
                        let current = *show_advanced.read();
                        show_advanced.set(!current);
                    },
                    if *show_advanced.read() {
                        "▲ Less options"
                    } else {
                        "▼ More options"
                    }
                }
                if *show_advanced.read() {
                    div { class: "space-y-4 pt-2 border-t border-border",
                        if *poll_format.read() == PollFormat::Standard {
                            div {
                                label { class: "block text-sm font-medium mb-2", "Poll Type" }
                                div { class: "flex gap-4",
                                    label { class: "flex items-center gap-2 cursor-pointer",
                                        input {
                                            r#type: "radio",
                                            name: "poll-type-modal",
                                            class: "w-4 h-4 text-primary",
                                            checked: *poll_type.read() == PollType::SingleChoice,
                                            onchange: move |_| poll_type.set(PollType::SingleChoice),
                                        }
                                        span { class: "text-sm", "Single Choice" }
                                    }
                                    label { class: "flex items-center gap-2 cursor-pointer",
                                        input {
                                            r#type: "radio",
                                            name: "poll-type-modal",
                                            class: "w-4 h-4 text-primary",
                                            checked: *poll_type.read() == PollType::MultipleChoice,
                                            onchange: move |_| poll_type.set(PollType::MultipleChoice),
                                        }
                                        span { class: "text-sm", "Multiple Choice" }
                                    }
                                }
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Additional Hashtags" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary text-sm",
                                placeholder: "bitcoin, nostr (comma separated)",
                                value: "{hashtags_input}",
                                oninput: move |evt| hashtags_input.set(evt.value()),
                            }
                        }
                    }
                }
            }
            div { class: "flex items-center justify-end gap-2 p-4 border-t border-border",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium hover:bg-accent rounded-lg transition",
                    onclick: handle_close,
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: if *can_publish.read() { "px-6 py-2 bg-primary text-primary-foreground font-semibold rounded-lg hover:bg-primary/90 transition" } else { "px-6 py-2 bg-muted text-muted-foreground font-semibold rounded-lg cursor-not-allowed" },
                    disabled: !*can_publish.read(),
                    onclick: handle_publish,
                    if *is_publishing.read() {
                        span { class: "flex items-center gap-2",
                            span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                            "Creating..."
                        }
                    } else if *poll_format.read() == PollFormat::Zap {
                        "⚡ Create Zap Poll"
                    } else {
                        "Create Poll"
                    }
                }
            }
        }
    }
}
