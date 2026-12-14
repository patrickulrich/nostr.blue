use crate::components::icons::{
    BarChartIcon, CameraIcon, ClockIcon, EyeOffIcon, LockIcon, MoreHorizontalIcon,
};
use crate::components::{EmojiPicker, GifPicker, MediaUploader, PollCreatorModal};
use crate::hooks::use_composer_editor::UseComposerEditor;
use dioxus::prelude::*;
use dioxus_primitives::dropdown_menu::{
    DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
};

#[derive(Props, Clone, PartialEq)]
pub struct ComposerBodyProps {
    pub editor: UseComposerEditor,
    pub placeholder: String,
    #[props(default = 4)]
    pub textarea_rows: u32,
    #[props(default)]
    pub textarea_class: Option<String>,
    pub publish_label: String,
    pub on_publish: EventHandler<()>,
    #[props(default)]
    pub on_cancel: Option<EventHandler<()>>,
    #[props(default)]
    pub on_focus: Option<EventHandler<()>>,
    #[props(default)]
    pub thread_participants: Option<Vec<nostr::key::PublicKey>>,
    #[props(default)]
    pub show_post_options: Option<Signal<bool>>,
    #[props(default)]
    pub zapraiser_sats: Option<Signal<String>>,
    #[props(default)]
    pub schedule_delay_mins: Option<Signal<u64>>,
    #[props(default)]
    pub zap_splits: Option<Signal<Vec<(String, u64)>>>,
}

#[component]
pub fn ComposerBody(props: ComposerBodyProps) -> Element {
    let editor = props.editor;
    let content = editor.content;
    let cursor_position = editor.cursor_position;
    let mut show_media_uploader = editor.show_media_uploader;
    let show_poll_modal = editor.show_poll_modal;
    let is_publishing = editor.is_publishing;
    let mut is_sensitive = editor.is_sensitive;
    let mut sensitive_reason = editor.sensitive_reason;
    let mut is_protected = editor.is_protected;
    let mut show_nip42_warning: Signal<bool> = use_signal(|| false);
    let mut split_pk_input = use_signal(String::new);
    let mut split_weight_input = use_signal(|| "1".to_string());
    let mut split_error = use_signal(|| None::<String>);
    let char_count = editor.char_count;
    let is_over_limit = editor.is_over_limit;
    let can_publish = editor.can_publish;
    let counter_color = editor.counter_color;

    let textarea_class = props
        .textarea_class
        .clone()
        .unwrap_or_else(|| {
            "w-full p-3 text-lg bg-transparent border border-input rounded-lg focus:outline-hidden focus:ring-2 focus:ring-ring resize-none"
                .to_string()
        });

    let on_cancel_prop = props.on_cancel;
    let on_publish_prop = props.on_publish;
    let show_post_options_opt = props.show_post_options;
    let zapraiser_sats_opt = props.zapraiser_sats;
    let schedule_delay_mins_opt = props.schedule_delay_mins;
    let zap_splits_opt = props.zap_splits;
    let post_options_active = show_post_options_opt.is_some_and(|s| *s.read())
        || schedule_delay_mins_opt.is_some_and(|s| *s.read() > 0)
        || zapraiser_sats_opt.is_some_and(|s| !s.read().trim().is_empty())
        || zap_splits_opt.is_some_and(|s| !s.read().is_empty());

    rsx! {
        div { class: "w-full",
            super::MentionAutocomplete {
                content,
                on_input: move |new_value: String| {
                    editor.handle_text_input(new_value);
                },
                placeholder: props.placeholder.clone(),
                rows: props.textarea_rows,
                class: textarea_class,
                disabled: *is_publishing.read(),
                onfocus: props.on_focus,
                cursor_position: Some(cursor_position),
                textarea_id: Some(editor.textarea_id),
                mention_ranges: Some(editor.mentions),
                thread_participants: props.thread_participants.clone().unwrap_or_default(),
            }
            if *show_media_uploader.read() {
                div { class: "mt-3",
                    MediaUploader {
                        on_upload: move |url: String| editor.handle_media_uploaded(url),
                        button_label: "Upload Media",
                    }
                }
            }
            if *is_sensitive.read() {
                div { class: "mt-2 flex items-center gap-2",
                    input {
                        r#type: "text",
                        class: "flex-1 px-3 py-1.5 text-sm bg-transparent border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-ring",
                        placeholder: "Content warning reason (optional)",
                        value: "{sensitive_reason}",
                        oninput: move |evt| {
                            let mut r = sensitive_reason;
                            r.set(evt.value());
                        },
                    }
                    button {
                        class: "p-1.5 text-muted-foreground hover:text-foreground transition",
                        onclick: move |_| {
                            is_sensitive.set(false);
                            sensitive_reason.set(String::new());
                        },
                        "×"
                    }
                }
            }
            if let Some(mut show_opts) = show_post_options_opt {
                if *show_opts.read() {
                    div { class: "mt-2 p-2.5 rounded-lg border border-border bg-muted/30 flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                        if let Some(mut zapraiser_sats) = zapraiser_sats_opt {
                            label { class: "flex items-center gap-1.5 flex-1 min-w-[160px]",
                                span { class: "shrink-0", "⚡ Goal (sats):" }
                                input {
                                    r#type: "number",
                                    min: "0",
                                    placeholder: "Optional",
                                    value: "{zapraiser_sats}",
                                    oninput: move |e| zapraiser_sats.set(e.value()),
                                    class: "w-full px-2 py-1 rounded border border-border bg-background text-foreground focus:outline-hidden focus:ring-1 focus:ring-ring",
                                }
                            }
                        }
                        if let Some(mut schedule_delay_mins) = schedule_delay_mins_opt {
                            label { class: "flex items-center gap-1.5 flex-1 min-w-[160px]",
                                span { class: "shrink-0", "🕒 Schedule:" }
                                select {
                                    class: "w-full px-2 py-1 rounded border border-border bg-background text-foreground focus:outline-hidden focus:ring-1 focus:ring-ring",
                                    value: "{*schedule_delay_mins.read()}",
                                    onchange: move |e| {
                                        if let Ok(m) = e.value().parse::<u64>() {
                                            schedule_delay_mins.set(m);
                                        }
                                    },
                                    option { value: "0", "Publish now" }
                                    option { value: "15", "In 15 minutes" }
                                    option { value: "60", "In 1 hour" }
                                    option { value: "360", "In 6 hours" }
                                    option { value: "1440", "In 24 hours" }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-1 text-muted-foreground hover:text-foreground transition",
                            title: "Close schedule & goal options",
                            onclick: move |_| show_opts.set(false),
                            "×"
                        }
                        if let Some(mut zap_splits) = zap_splits_opt {
                            div { class: "w-full pt-2 border-t border-border/60 space-y-1.5",
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    span { class: "shrink-0", "⚡ Split:" }
                                    input {
                                        r#type: "text",
                                        placeholder: "Recipient npub1… or hex",
                                        value: "{split_pk_input}",
                                        oninput: move |e| {
                                            split_pk_input.set(e.value());
                                            split_error.set(None);
                                        },
                                        class: "flex-1 min-w-[160px] px-2 py-1 rounded border border-border bg-background text-foreground focus:outline-hidden focus:ring-1 focus:ring-ring",
                                    }
                                    input {
                                        r#type: "number",
                                        min: "1",
                                        title: "Relative split weight",
                                        value: "{split_weight_input}",
                                        oninput: move |e| split_weight_input.set(e.value()),
                                        class: "w-14 px-2 py-1 rounded border border-border bg-background text-foreground focus:outline-hidden focus:ring-1 focus:ring-ring",
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 rounded bg-primary text-primary-foreground font-medium hover:opacity-90 transition",
                                        onclick: move |_| {
                                            let raw_pk = split_pk_input.read().trim().to_string();
                                            match nostr::key::PublicKey::parse(&raw_pk) {
                                                Ok(pk) => {
                                                    let hex = pk.to_hex();
                                                    let weight = split_weight_input
                                                        .read()
                                                        .trim()
                                                        .parse::<u64>()
                                                        .ok()
                                                        .filter(|&w| w > 0)
                                                        .unwrap_or(1);
                                                    let mut list = zap_splits.write();
                                                    if let Some(existing) =
                                                        list.iter_mut().find(|(p, _)| *p == hex)
                                                    {
                                                        existing.1 = existing.1.saturating_add(weight);
                                                    } else {
                                                        list.push((hex, weight));
                                                    }
                                                    split_pk_input.set(String::new());
                                                    split_weight_input.set("1".to_string());
                                                    split_error.set(None);
                                                }
                                                Err(_) => {
                                                    split_error.set(Some(
                                                        "Enter a valid npub1… or 64-char hex pubkey"
                                                            .to_string(),
                                                    ));
                                                }
                                            }
                                        },
                                        "+ Add"
                                    }
                                }
                                if let Some(err) = split_error.read().as_ref() {
                                    p { class: "text-[11px] text-red-500", "{err}" }
                                }
                                {
                                    let current_splits = zap_splits.read().clone();
                                    let total_w: u64 = current_splits
                                        .iter()
                                        .map(|(_, w)| *w)
                                        .sum::<u64>()
                                        .max(1);
                                    let split_chips: Vec<(usize, String, String, u64)> = current_splits
                                        .into_iter()
                                        .enumerate()
                                        .map(|(idx, (pk_hex, weight))| {
                                            let pct = ((weight as f64 / total_w as f64) * 100.0).round() as u64;
                                            let label = crate::stores::profiles::get_profile(&pk_hex)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| crate::utils::truncate_pubkey(&pk_hex));
                                            (idx, pk_hex, label, pct)
                                        })
                                        .collect();
                                    if !split_chips.is_empty() {
                                        rsx! {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for (idx, pk_hex, label, pct) in split_chips {
                                                    span {
                                                        key: "split-{pk_hex}-{idx}",
                                                        class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-background border border-border text-[11px] text-foreground",
                                                        "{label} · {pct}%"
                                                        button {
                                                            r#type: "button",
                                                            class: "text-muted-foreground hover:text-foreground",
                                                            onclick: move |_| {
                                                                zap_splits.write().remove(idx);
                                                            },
                                                            "×"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if *show_nip42_warning.read() {
                div {
                    class: "mt-2 px-3 py-2 text-xs rounded-lg bg-yellow-500/10 border border-yellow-500/20 text-yellow-600 dark:text-yellow-400 flex items-center gap-2",
                    LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    "None of your write relays advertise NIP-42 support. Protected events may be rejected."
                }
            }
            div { class: "mt-3 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    button {
                        class: if *show_media_uploader.read() { "p-2 rounded-full bg-primary text-primary-foreground transition shrink-0" } else { "p-2 rounded-full hover:bg-accent transition shrink-0" },
                        title: "Add media",
                        onclick: move |_| {
                            let val = *show_media_uploader.read();
                            show_media_uploader.set(!val);
                        },
                        disabled: *is_publishing.read(),
                        CameraIcon { class: "w-5 h-5".to_string() }
                    }
                    EmojiPicker {
                        on_emoji_selected: move |selection| editor.handle_emoji_selected(selection),
                        icon_only: true,
                    }
                    GifPicker {
                        on_gif_selected: move |url| editor.handle_gif_selected(url),
                        icon_only: true,
                    }
                    div { class: "hidden lg:flex items-center gap-2",
                        button {
                            class: "p-2 rounded-full hover:bg-accent transition",
                            title: "Create poll",
                            onclick: move |_| {
                                let mut s = show_poll_modal;
                                s.set(true);
                            },
                            disabled: *is_publishing.read(),
                            BarChartIcon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            class: if *is_sensitive.read() { "p-2 rounded-full bg-yellow-500/20 text-yellow-600 dark:text-yellow-400 transition" } else { "p-2 rounded-full hover:bg-accent transition" },
                            title: "Mark as sensitive",
                            onclick: move |_| {
                                let val = *is_sensitive.read();
                                is_sensitive.set(!val);
                                if val {
                                    sensitive_reason.set(String::new());
                                }
                            },
                            disabled: *is_publishing.read(),
                            EyeOffIcon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            class: if *is_protected.read() { "p-2 rounded-full bg-blue-500/20 text-blue-600 dark:text-blue-400 transition" } else { "p-2 rounded-full hover:bg-accent transition" },
                            title: "Protected event (NIP-70)",
                            onclick: move |_| {
                                let new_val = !*is_protected.read();
                                is_protected.set(new_val);
                                if new_val {
                                    let mut w = show_nip42_warning;
                                    spawn(async move {
                                        let has_nip42 = crate::utils::relay::check_nip42_support().await;
                                        w.set(!has_nip42);
                                    });
                                } else {
                                    show_nip42_warning.set(false);
                                }
                            },
                            disabled: *is_publishing.read(),
                            LockIcon { class: "w-5 h-5".to_string() }
                        }
                        if let Some(mut show_opts) = show_post_options_opt {
                            button {
                                r#type: "button",
                                class: if post_options_active {
                                    "p-2 rounded-full bg-amber-500/20 text-amber-600 dark:text-amber-400 transition"
                                } else {
                                    "p-2 rounded-full hover:bg-accent transition"
                                },
                                title: "Schedule & ZapRaiser",
                                onclick: move |_| {
                                    let cur = *show_opts.peek();
                                    show_opts.set(!cur);
                                },
                                disabled: *is_publishing.read(),
                                ClockIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                    }
                    div { class: "lg:hidden",
                        DropdownMenu { default_open: false, class: "relative",
                            DropdownMenuTrigger {
                                class: "p-2 rounded-full hover:bg-accent transition",
                                MoreHorizontalIcon { class: "w-5 h-5".to_string() }
                            }
                            DropdownMenuContent {
                                class: "absolute right-0 mt-2 w-48 bg-background border border-border rounded-lg shadow-lg z-50 py-1",

                                DropdownMenuItem::<String> {
                                    value: "poll".to_string(),
                                    index: 0usize,
                                    disabled: *is_publishing.read(),
                                    on_select: move |_| {
                                        let mut s = show_poll_modal;
                                        s.set(true);
                                    },
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-sm mx-1",
                                    BarChartIcon { class: "w-4 h-4".to_string() }
                                    "Create poll"
                                }
                                DropdownMenuItem::<String> {
                                    value: "sensitive".to_string(),
                                    index: 1usize,
                                    disabled: *is_publishing.read(),
                                    on_select: move |_| {
                                        let val = *is_sensitive.read();
                                        is_sensitive.set(!val);
                                        if val {
                                            sensitive_reason.set(String::new());
                                        }
                                    },
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-sm mx-1",
                                    EyeOffIcon { class: "w-4 h-4".to_string() }
                                    if *is_sensitive.read() {
                                        "Remove content warning"
                                    } else {
                                        "Mark as sensitive"
                                    }
                                }
                                DropdownMenuItem::<String> {
                                    value: "protected".to_string(),
                                    index: 2usize,
                                    disabled: *is_publishing.read(),
                                    on_select: move |_| {
                                        let new_val = !*is_protected.read();
                                        is_protected.set(new_val);
                                        if new_val {
                                            let mut w = show_nip42_warning;
                                            spawn(async move {
                                                let has_nip42 = crate::utils::relay::check_nip42_support().await;
                                                w.set(!has_nip42);
                                            });
                                        } else {
                                            show_nip42_warning.set(false);
                                        }
                                    },
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-sm mx-1",
                                    LockIcon { class: "w-4 h-4".to_string() }
                                    if *is_protected.read() {
                                        "Remove protection"
                                    } else {
                                        "Protect event (NIP-70)"
                                    }
                                }
                                if let Some(mut show_opts) = show_post_options_opt {
                                    DropdownMenuItem::<String> {
                                        value: "post_options".to_string(),
                                        index: 3usize,
                                        disabled: *is_publishing.read(),
                                        on_select: move |_| {
                                            let cur = *show_opts.peek();
                                            show_opts.set(!cur);
                                        },
                                        class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-sm mx-1",
                                        ClockIcon { class: "w-4 h-4".to_string() }
                                        "Schedule & ZapRaiser"
                                    }
                                }
                            }
                        }
                    }
                    if *is_over_limit.read() {
                        span { class: "text-sm text-red-500 ml-1 shrink-0", "Over limit by {char_count - 5000}" }
                    } else if *editor.show_warning.read() {
                        span { class: "text-sm {counter_color} ml-1 shrink-0", "{editor.remaining} chars left" }
                    }
                }
                div { class: "flex gap-2 shrink-0",
                    if let Some(on_cancel) = on_cancel_prop {
                        button {
                            class: "px-4 py-2 text-sm font-medium hover:bg-accent rounded-full transition",
                            onclick: move |_| on_cancel.call(()),
                            disabled: *is_publishing.read(),
                            "Cancel"
                        }
                    }
                    button {
                        class: "px-6 py-2 text-sm font-bold text-white bg-blue-500 hover:bg-blue-600 disabled:opacity-50 disabled:cursor-not-allowed rounded-full transition flex items-center gap-2",
                        disabled: !*can_publish.read(),
                        onclick: move |_| on_publish_prop.call(()),
                        if *is_publishing.read() {
                            span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                            "{props.publish_label}ing..."
                        } else {
                            "{props.publish_label}"
                        }
                    }
                }
            }
            PollCreatorModal {
                show: show_poll_modal,
                on_poll_created: move |nevent_ref: String| editor.handle_poll_created(nevent_ref),
            }
        }
    }
}
