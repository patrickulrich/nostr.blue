use crate::components::composer::{SchedulePickerControls, ScheduleTarget};
use crate::components::icons::{
    AlertTriangleIcon, BarChartIcon, CameraIcon, ClockIcon, EyeIcon, EyeOffIcon, LockIcon,
    MoreHorizontalIcon, SpinnerIcon, XIcon, ZapIcon,
};
use crate::components::{EmojiPicker, MediaUploader};
use crate::hooks::use_composer_editor::UseComposerEditor;
use crate::ports::{GifPicker, PollCreatorModal};
use crate::stores::profiles;
use crate::utils::parsing::content_parser::extract_content_urls;
use crate::RichContent;
use dioxus::prelude::*;
use nostrblue_ui::dropdown_menu::{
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
    pub schedule_target: Option<Signal<ScheduleTarget>>,
    #[props(default)]
    pub zap_splits: Option<Signal<Vec<(String, u64)>>>,
    /// Optional external preview toggle (used when `ComposerShell` hosts a
    /// `Write | Preview` switch in the header).
    #[props(default)]
    pub preview_mode: Option<Signal<bool>>,
    /// Hide the bottom-right submit button when the parent `ComposerShell`
    /// renders the primary publish CTA in its frosted header.
    #[props(default = false)]
    pub hide_submit_button: bool,
    /// Optional event tags (such as `imeta` or custom NIP-30 `emoji` tags)
    /// forwarded into the live `RichContent` preview alongside auto-detected
    /// pending `imeta` attachments and custom emoji shortcodes.
    #[props(default)]
    pub preview_tags: Vec<nostr::event::Tag>,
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
    let mut internal_preview = use_signal(|| false);
    let mut editing_alt_url = use_signal(|| None::<String>);
    let mut alt_draft = use_signal(String::new);
    let char_count = editor.char_count;
    let is_over_limit = editor.is_over_limit;
    let can_publish = editor.can_publish;
    let counter_color = editor.counter_color;

    let is_preview = props
        .preview_mode
        .map(|s| *s.read())
        .unwrap_or_else(|| *internal_preview.read());

    let textarea_class = props.textarea_class.clone().unwrap_or_else(|| {
        "w-full p-3.5 text-base sm:text-lg bg-background/60 border border-border rounded-2xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/45 focus:border-blue-500/60 resize-none transition"
            .to_string()
    });

    let on_cancel_prop = props.on_cancel;
    let on_publish_prop = props.on_publish;
    let show_post_options_opt = props.show_post_options;
    let zapraiser_sats_opt = props.zapraiser_sats;
    let schedule_target_opt = props.schedule_target;
    let zap_splits_opt = props.zap_splits;
    let post_options_active = show_post_options_opt.is_some_and(|s| *s.read())
        || schedule_target_opt.is_some_and(|s| s.read().is_scheduled())
        || zapraiser_sats_opt.is_some_and(|s| !s.read().trim().is_empty())
        || zap_splits_opt.is_some_and(|s| !s.read().is_empty());
    let schedule_valid = schedule_target_opt.is_none_or(|s| {
        s.read()
            .resolve_publish_at(crate::platform::timestamp::now_secs())
            .is_ok()
    });
    let effective_can_publish = *can_publish.read() && schedule_valid;

    // Detect uploaded media URLs present in the note body so users can attach
    // NIP-92 `imeta` alt-text directly from any note or reply composer.
    let attached_media_urls: Vec<String> = {
        let body = content.read();
        extract_content_urls(&body)
            .into_iter()
            .filter(|url| crate::stores::media::imeta::peek_imeta_fields_for(url).is_some())
            .collect()
    };

    // Cached profile suggestions for Zap Split quick-pick.
    let split_query_lower = split_pk_input.read().trim().to_lowercase();
    let split_profile_matches: Vec<(String, String, Option<String>, bool)> =
        if show_post_options_opt.is_some_and(|s| *s.read())
            && zap_splits_opt.is_some()
            && split_query_lower.len() >= 2
            && !split_query_lower.starts_with("npub1")
        {
            profiles::search_cached_profiles(&split_query_lower, 4)
                .into_iter()
                .map(|p| {
                    let name = p
                        .display_name
                        .clone()
                        .or_else(|| p.name.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| crate::utils::truncate_pubkey(&p.pubkey));
                    let has_ln = p.lud16.as_deref().is_some_and(|s| !s.trim().is_empty())
                        || p.lud06.as_deref().is_some_and(|s| !s.trim().is_empty());
                    (p.pubkey, name, p.nip05, has_ln)
                })
                .collect()
        } else {
            Vec::new()
        };

    let handle_keydown = move |e: KeyboardEvent| {
        let sched_ok = schedule_target_opt.is_none_or(|s| {
            s.peek()
                .resolve_publish_at(crate::platform::timestamp::now_secs())
                .is_ok()
        });
        if *can_publish.read()
            && sched_ok
            && !*is_publishing.read()
            && e.key() == Key::Enter
            && (e.modifiers().ctrl() || e.modifiers().meta())
        {
            e.prevent_default();
            on_publish_prop.call(());
        }
    };

    rsx! {
        div { class: "w-full", onkeydown: handle_keydown,
            if is_preview {
                div { class: "w-full min-h-[140px] p-4 rounded-2xl border border-border bg-card/80 space-y-3",
                    div { class: "flex items-center justify-between text-xs text-muted-foreground pb-2 border-b border-border/70",
                        span { class: "font-semibold uppercase tracking-wide", "Live Nostr Preview" }
                        if *is_sensitive.read() {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-medium",
                                EyeOffIcon { class: "w-3 h-3".to_string() }
                                if sensitive_reason.read().trim().is_empty() {
                                    "Content Warning"
                                } else {
                                    "CW: {sensitive_reason}"
                                }
                            }
                        }
                    }
                    {
                        let materialized = editor.materialized_content();
                        if materialized.trim().is_empty() {
                            rsx! {
                                p { class: "text-sm text-muted-foreground italic py-4",
                                    "Start writing to see how your note renders with mentions, links, and media."
                                }
                            }
                        } else {
                            let mut live_preview_tags = props.preview_tags.clone();
                            for url in &attached_media_urls {
                                if let Some(fields) =
                                    crate::stores::media::imeta::peek_imeta_fields_for(url)
                                {
                                    let tag = nostr::event::Tag::custom("imeta", fields);
                                    if !live_preview_tags.contains(&tag) {
                                        live_preview_tags.push(tag);
                                    }
                                }
                            }
                            for emoji_tag in
                                crate::utils::custom_emoji::build_custom_emoji_tags(&materialized)
                            {
                                if !live_preview_tags.contains(&emoji_tag) {
                                    live_preview_tags.push(emoji_tag);
                                }
                            }
                            rsx! {
                                RichContent {
                                    content: materialized,
                                    tags: live_preview_tags,
                                    interactive_media: false,
                                }
                            }
                        }
                    }
                }
            } else {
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
            }

            // Inline NIP-92 alt-text pills for uploaded attachments in this note
            if !attached_media_urls.is_empty() {
                div { class: "mt-2 space-y-2",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        for (idx, url) in attached_media_urls.iter().enumerate() {
                            {
                                let u_click = url.clone();
                                let existing_alt = crate::stores::media::imeta::get_alt_text(url);
                                let has_alt = existing_alt.is_some();
                                let is_open = editing_alt_url.read().as_deref() == Some(url.as_str());
                                rsx! {
                                    button {
                                        key: "imeta-alt-{idx}-{url}",
                                        r#type: "button",
                                        class: if is_open || has_alt {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/25 transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            if editing_alt_url.peek().as_deref() == Some(u_click.as_str()) {
                                                editing_alt_url.set(None);
                                            } else {
                                                let cur = crate::stores::media::imeta::get_alt_text(&u_click)
                                                    .unwrap_or_default();
                                                alt_draft.set(cur);
                                                editing_alt_url.set(Some(u_click.clone()));
                                            }
                                        },
                                        if has_alt {
                                            "Media #{idx + 1} · ALT ✓"
                                        } else {
                                            "+ Media #{idx + 1} ALT"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(active_url) = editing_alt_url.read().clone() {
                        div { class: "flex items-center gap-2 p-2 rounded-xl bg-muted/40 border border-border",
                            input {
                                r#type: "text",
                                value: "{alt_draft}",
                                placeholder: "Describe this attachment for screen readers (NIP-92 alt)…",
                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                oninput: move |e| {
                                    let val = e.value();
                                    crate::stores::media::imeta::set_alt_text(
                                        &active_url,
                                        if val.trim().is_empty() { None } else { Some(val.clone()) },
                                    );
                                    alt_draft.set(val);
                                },
                            }
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 text-xs font-semibold rounded-lg bg-blue-500/12 text-blue-500 hover:bg-blue-500/20 cursor-pointer",
                                onclick: move |_| editing_alt_url.set(None),
                                "Done"
                            }
                        }
                    }
                }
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
                div { class: "mt-2.5 flex items-center gap-2 p-2.5 rounded-xl border border-amber-500/30 bg-amber-500/8",
                    EyeOffIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                    input {
                        r#type: "text",
                        class: "flex-1 px-2.5 py-1 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-amber-500/40",
                        placeholder: "Content warning reason (optional, NIP-36)",
                        value: "{sensitive_reason}",
                        oninput: move |evt| {
                            let mut r = sensitive_reason;
                            r.set(evt.value());
                        },
                    }
                    button {
                        r#type: "button",
                        aria_label: "Remove content warning",
                        class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            is_sensitive.set(false);
                            sensitive_reason.set(String::new());
                        },
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            if let Some(mut show_opts) = show_post_options_opt {
                if *show_opts.read() {
                    div { class: "mt-2.5 p-3.5 rounded-2xl border border-border bg-muted/35 space-y-3 text-xs",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "font-semibold text-foreground", "Schedule, Zapraiser & Splits" }
                            button {
                                r#type: "button",
                                aria_label: "Close post options",
                                class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_opts.set(false),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }

                        if let Some(mut schedule_target) = schedule_target_opt {
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between gap-2 text-muted-foreground",
                                    span { class: "inline-flex items-center gap-1.5 font-medium text-foreground",
                                        ClockIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                                        "Schedule publish"
                                    }
                                    span { class: "text-[11px]", "Encrypted NIP-37 backup" }
                                }
                                SchedulePickerControls {
                                    target: *schedule_target.read(),
                                    disabled: *is_publishing.read(),
                                    compact: true,
                                    on_change: move |next: ScheduleTarget| schedule_target.set(next),
                                }
                            }
                        }

                        if let Some(mut zapraiser_sats) = zapraiser_sats_opt {
                            div { class: "space-y-1.5 pt-2 border-t border-border/60",
                                label { class: "flex items-center gap-1.5 font-medium text-foreground",
                                    ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                    "Zapraiser goal (sats)"
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "number",
                                        min: "0",
                                        placeholder: "Optional target sats",
                                        value: "{zapraiser_sats}",
                                        oninput: move |e| zapraiser_sats.set(e.value()),
                                        class: "flex-1 min-w-[140px] px-2.5 py-1.5 rounded-xl border border-border bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    }
                                    for preset in [1_000u64, 5_000, 21_000, 100_000] {
                                        button {
                                            key: "note-zr-{preset}",
                                            r#type: "button",
                                            class: "px-2 py-1.5 rounded-xl bg-card hover:bg-accent border border-border text-foreground font-medium transition cursor-pointer",
                                            onclick: move |_| zapraiser_sats.set(preset.to_string()),
                                            "{preset / 1000}k"
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(mut zap_splits) = zap_splits_opt {
                            div { class: "w-full pt-2 border-t border-border/60 space-y-2",
                                div { class: "flex items-center gap-1.5 font-medium text-foreground",
                                    ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                    "Zap Splits (NIP-57)"
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "text",
                                        placeholder: "Search cached name or paste npub1… / hex",
                                        value: "{split_pk_input}",
                                        oninput: move |e| {
                                            split_pk_input.set(e.value());
                                            split_error.set(None);
                                        },
                                        class: "flex-1 min-w-[160px] px-2.5 py-1.5 rounded-xl border border-border bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    }
                                    input {
                                        r#type: "number",
                                        min: "1",
                                        title: "Relative split weight",
                                        value: "{split_weight_input}",
                                        oninput: move |e| split_weight_input.set(e.value()),
                                        class: "w-14 px-2 py-1.5 rounded-xl border border-border bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white font-semibold transition cursor-pointer",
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
                                                        "Select a profile match or enter a valid npub1… / hex pubkey"
                                                            .to_string(),
                                                    ));
                                                }
                                            }
                                        },
                                        "+ Add"
                                    }
                                }
                                if !split_profile_matches.is_empty() {
                                    div { class: "rounded-xl border border-border bg-card divide-y divide-border overflow-hidden",
                                        for (pk_hex, name, nip05, has_ln) in split_profile_matches {
                                            {
                                                let pk_click = pk_hex.clone();
                                                rsx! {
                                                    button {
                                                        key: "cb-spl-{pk_hex}",
                                                        r#type: "button",
                                                        class: "w-full px-3 py-1.5 text-left hover:bg-accent transition flex items-center justify-between gap-2 cursor-pointer",
                                                        onclick: move |_| {
                                                            let weight = split_weight_input
                                                                .peek()
                                                                .trim()
                                                                .parse::<u64>()
                                                                .ok()
                                                                .filter(|&w| w > 0)
                                                                .unwrap_or(1);
                                                            let mut list = zap_splits.write();
                                                            if let Some(existing) =
                                                                list.iter_mut().find(|(p, _)| *p == pk_click)
                                                            {
                                                                existing.1 = existing.1.saturating_add(weight);
                                                            } else {
                                                                list.push((pk_click.clone(), weight));
                                                            }
                                                            split_pk_input.set(String::new());
                                                            split_weight_input.set("1".to_string());
                                                            split_error.set(None);
                                                        },
                                                        div { class: "min-w-0",
                                                            div { class: "font-medium text-foreground truncate", "{name}" }
                                                            if let Some(ref handle) = nip05 {
                                                                div { class: "text-[11px] text-muted-foreground truncate", "{handle}" }
                                                            }
                                                        }
                                                        if !has_ln {
                                                            span { class: "text-[11px] text-amber-500 shrink-0", "No LN address" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(err) = split_error.read().as_ref() {
                                    p { class: "text-[11px] text-destructive", "{err}" }
                                }
                                {
                                    let current_splits = zap_splits.read().clone();
                                    let total_w: u64 = current_splits
                                        .iter()
                                        .map(|(_, w)| *w)
                                        .sum::<u64>()
                                        .max(1);
                                    let split_chips: Vec<(usize, String, String, u64, bool)> = current_splits
                                        .into_iter()
                                        .enumerate()
                                        .map(|(idx, (pk_hex, weight))| {
                                            let pct = ((weight as f64 / total_w as f64) * 100.0).round() as u64;
                                            let prof = profiles::get_profile(&pk_hex);
                                            let label = prof
                                                .as_ref()
                                                .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| crate::utils::truncate_pubkey(&pk_hex));
                                            let missing_ln = prof.as_ref().is_some_and(|p| {
                                                p.lud16.as_deref().is_none_or(|s| s.trim().is_empty())
                                                    && p.lud06.as_deref().is_none_or(|s| s.trim().is_empty())
                                            });
                                            (idx, pk_hex, label, pct, missing_ln)
                                        })
                                        .collect();
                                    if !split_chips.is_empty() {
                                        rsx! {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for (idx, pk_hex, label, pct, missing_ln) in split_chips {
                                                    span {
                                                        key: "split-{pk_hex}-{idx}",
                                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-0.5 rounded-full bg-card border border-border text-[11px] text-foreground",
                                                        "{label} · {pct}%"
                                                        if missing_ln {
                                                            span {
                                                                class: "text-amber-500",
                                                                title: "No Lightning address found on profile",
                                                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Remove split",
                                                            class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut list = zap_splits.write();
                                                                if idx < list.len() {
                                                                    list.remove(idx);
                                                                }
                                                            },
                                                            XIcon { class: "w-3 h-3".to_string() }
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
                div { class: "mt-2 px-3 py-2 text-xs rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-600 dark:text-amber-400 flex items-center gap-2",
                    LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    "None of your write relays advertise NIP-42 support. Protected events may be rejected."
                }
            }

            // Bottom action toolbar
            div { class: "mt-3 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-1.5 min-w-0",
                    button {
                        r#type: "button",
                        class: if *show_media_uploader.read() {
                            "p-2 rounded-full bg-blue-500/15 text-blue-500 transition shrink-0 cursor-pointer"
                        } else {
                            "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                        },
                        title: "Add media (Blossom)",
                        aria_label: "Add media",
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
                    if props.preview_mode.is_none() {
                        button {
                            r#type: "button",
                            class: if is_preview {
                                "p-2 rounded-full bg-blue-500/15 text-blue-500 transition shrink-0 cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                            },
                            title: if is_preview { "Back to editor" } else { "Preview note" },
                            aria_label: "Toggle preview",
                            onclick: move |_| {
                                let cur = *internal_preview.peek();
                                internal_preview.set(!cur);
                            },
                            disabled: *is_publishing.read(),
                            EyeIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    div { class: "hidden sm:flex items-center gap-1.5",
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            title: "Embed poll",
                            aria_label: "Embed poll",
                            onclick: move |_| {
                                let mut s = show_poll_modal;
                                s.set(true);
                            },
                            disabled: *is_publishing.read(),
                            BarChartIcon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            r#type: "button",
                            class: if *is_sensitive.read() {
                                "p-2 rounded-full bg-amber-500/15 text-amber-500 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            title: "Content warning (NIP-36)",
                            aria_label: "Mark as sensitive",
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
                            r#type: "button",
                            class: if *is_protected.read() {
                                "p-2 rounded-full bg-blue-500/15 text-blue-500 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            title: "Protected event (NIP-70)",
                            aria_label: "Protect event",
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
                                    "p-2 rounded-full bg-amber-500/15 text-amber-500 transition cursor-pointer"
                                } else {
                                    "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                title: "Schedule, Zapraiser & Splits",
                                aria_label: "Schedule and zap options",
                                onclick: move |_| {
                                    let cur = *show_opts.peek();
                                    show_opts.set(!cur);
                                },
                                disabled: *is_publishing.read(),
                                ClockIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                    }
                    div { class: "sm:hidden",
                        DropdownMenu { default_open: false, class: "relative",
                            DropdownMenuTrigger {
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                MoreHorizontalIcon { class: "w-5 h-5".to_string() }
                            }
                            DropdownMenuContent {
                                class: "absolute right-0 mt-2 w-52 bg-card/95 backdrop-blur-xl border border-border rounded-2xl shadow-xl z-50 py-1.5",

                                DropdownMenuItem::<String> {
                                    value: "poll".to_string(),
                                    index: 0usize,
                                    disabled: *is_publishing.read(),
                                    on_select: move |_| {
                                        let mut s = show_poll_modal;
                                        s.set(true);
                                    },
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-xl mx-1",
                                    BarChartIcon { class: "w-4 h-4".to_string() }
                                    "Embed poll"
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
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-xl mx-1",
                                    EyeOffIcon { class: "w-4 h-4".to_string() }
                                    if *is_sensitive.read() {
                                        "Remove content warning"
                                    } else {
                                        "Content warning (NIP-36)"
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
                                    class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-xl mx-1",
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
                                        class: "flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition cursor-pointer rounded-xl mx-1",
                                        ClockIcon { class: "w-4 h-4".to_string() }
                                        "Schedule, Zapraiser & Splits"
                                    }
                                }
                            }
                        }
                    }
                    if *is_over_limit.read() {
                        span { class: "text-xs font-medium text-destructive ml-1 shrink-0 tabular-nums",
                            "Over by {char_count - 5000}"
                        }
                    } else if *editor.show_warning.read() {
                        span { class: "text-xs font-medium {counter_color} ml-1 shrink-0 tabular-nums",
                            "{editor.remaining} left"
                        }
                    }
                }
                if !props.hide_submit_button {
                    div { class: "flex gap-2 shrink-0",
                        if let Some(on_cancel) = on_cancel_prop {
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-sm font-medium text-muted-foreground hover:text-foreground hover:bg-accent rounded-full transition cursor-pointer",
                                onclick: move |_| on_cancel.call(()),
                                disabled: *is_publishing.read(),
                                "Cancel"
                            }
                        }
                        button {
                            r#type: "button",
                            class: if effective_can_publish && !*is_publishing.read() {
                                "px-5 py-2 text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 shadow-sm shadow-blue-500/25 active:scale-[0.98] rounded-full transition flex items-center gap-1.5 cursor-pointer"
                            } else {
                                "px-5 py-2 text-sm font-semibold bg-muted text-muted-foreground cursor-not-allowed rounded-full transition flex items-center gap-1.5"
                            },
                            disabled: !effective_can_publish,
                            onclick: move |_| on_publish_prop.call(()),
                            if *is_publishing.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                "{props.publish_label}…"
                            } else {
                                "{props.publish_label}"
                            }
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
