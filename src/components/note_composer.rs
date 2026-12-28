use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, ClockIcon, CodeBracketIcon, GlobeIcon, XIcon,
};
use crate::components::toast::show_queued_toast;
use crate::components::composer::{format_future_countdown, format_schedule_local_short};
use crate::components::{
    ComposerBody, ComposerCard, ComposerDraftBadge, ComposerSegmentedControl, ComposerShell,
    ComposerWidth, DraftDiscardModal, ScheduleTarget, SegmentedOption,
};
use crate::feeds::cache as feed_cache;
use crate::hooks::use_composer_editor::{
    restore_draft_or_empty, use_composer_editor, ComposerConfig,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::{
    auth_store,
    nostr_client::{publish_note_tracked, PublishOptions, HAS_SIGNER},
    relay,
};
use crate::utils::repost::FeedItem;
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;

#[derive(Clone, PartialEq)]
pub enum NoteMode {
    Inline,
    FullPage { quote: Option<String> },
}

#[component]
pub fn NoteComposer(mode: NoteMode) -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut is_focused = use_signal(|| false);
    let mut publish_feedback = use_signal(|| Option::<(bool, String)>::None);
    let feedback_version = use_stale_guard();
    let mut show_discard = use_signal(|| false);
    let mut show_post_options = use_signal(|| false);
    let mut zapraiser_sats_input = use_signal(String::new);
    let mut schedule_target = use_signal(ScheduleTarget::default);
    let mut zap_splits_state: Signal<Vec<(String, u64)>> = use_signal(Vec::new);
    let mut preview_mode = use_signal(|| false);
    let mut show_relay_drawer = use_signal(|| false);
    let mut show_tags_drawer = use_signal(|| false);
    let mut show_scheduled_drawer = use_signal(|| false);
    let mut scheduled_posts = use_signal(crate::stores::content::scheduled_posts::list_scheduled_posts);
    use_effect(move || {
        let _pk = auth_store::AUTH_STATE.read().pubkey.clone();
        let _version = *crate::stores::content::scheduled_posts::SCHEDULED_POSTS_VERSION.read();
        let next = crate::stores::content::scheduled_posts::list_scheduled_posts();
        if next.is_empty() {
            show_scheduled_drawer.set(false);
        }
        scheduled_posts.set(next);
    });
    let mut cancel_scheduled_action = use_action(move |post_id: String| async move {
        crate::stores::content::scheduled_posts::cancel_scheduled_post(&post_id).await;
        Ok::<Vec<crate::stores::content::scheduled_posts::ScheduledPost>, dioxus::CapturedError>(
            crate::stores::content::scheduled_posts::list_scheduled_posts(),
        )
    });
    use_effect(move || {
        if let Some(Ok(updated_sig)) = cancel_scheduled_action.value() {
            let updated = updated_sig.read().clone();
            let empty = updated.is_empty();
            scheduled_posts.set(updated);
            if empty {
                show_scheduled_drawer.set(false);
            }
        }
    });
    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);
    let has_signer = *HAS_SIGNER.read();

    let (draft_content, draft_mentions) = use_hook(|| restore_draft_or_empty("root"));
    let (initial_content, initial_mentions) = match &mode {
        NoteMode::FullPage { quote: Some(q) } => {
            // Quote sessions never load the persisted root draft and are not
            // persisted themselves (see draft_context below).
            let clean = q.strip_prefix("nostr:").unwrap_or(q);
            (format!("\nnostr:{}", clean), Vec::new())
        }
        _ => (draft_content, draft_mentions),
    };

    // Quote sessions are ephemeral: persisting their content under the "root"
    // draft context would clobber the user's regular home-composer draft.
    let quote_present = matches!(&mode, NoteMode::FullPage { quote: Some(_) });
    let editor = use_composer_editor(ComposerConfig {
        draft_context: if quote_present {
            None
        } else {
            Some("root".to_string())
        },
        initial_content,
        initial_mentions,
    });
    let content_hash = use_memo(move || {
        let body = editor.content.read();
        let cw = editor.sensitive_reason.read();
        calculate_multi_hash(&[&body, &cw])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let mode_for_publish = mode.clone();
    let handle_publish = use_callback(move |_: ()| {
        // Wire format: pretty @Name labels become nostr:nprofile URIs.
        let content_value = editor.materialized_content();
        if content_value.is_empty() || *editor.is_over_limit.read() {
            return;
        }
        let mut is_publishing = editor.is_publishing;
        is_publishing.set(true);
        publish_feedback.set(None);

        let content_warning = if *editor.is_sensitive.read() {
            let reason = editor.sensitive_reason.read().clone();
            Some(reason).filter(|r| !r.is_empty()).or(Some(String::new()))
        } else {
            None
        };
        let is_protected = *editor.is_protected.read();
        let mut extra_tags: Vec<Vec<String>> = Vec::new();
        if let Ok(target_sats) = zapraiser_sats_input.read().trim().parse::<u64>()
            && target_sats > 0
        {
            extra_tags.push(
                nostrblue_protocol::zap_splits::build_zapraiser_tag(target_sats).to_vec(),
            );
        }
        let configured_splits: Vec<nostrblue_protocol::zap_splits::ZapSplit> = zap_splits_state
            .read()
            .iter()
            .filter(|(_, w)| *w > 0)
            .map(|(pk, w)| nostrblue_protocol::zap_splits::ZapSplit {
                pubkey_hex: pk.clone(),
                relay_hint: None,
                weight: *w,
            })
            .collect();
        for tag in nostrblue_protocol::zap_splits::build_zap_split_tags(&configured_splits) {
            extra_tags.push(tag.to_vec());
        }
        let target = *schedule_target.peek();
        let resolved_publish_at = match target.resolve_publish_at(crate::platform::timestamp::now_secs())
        {
            Ok(ts) => ts,
            Err(err) => {
                publish_feedback.set(Some((false, err.to_string())));
                is_publishing.set(false);
                return;
            }
        };

        if let Some(publish_at) = resolved_publish_at {
            let mut content = editor.content;
            let mut show_media_uploader = editor.show_media_uploader;
            let nav = navigator;
            let is_fullpage = matches!(mode_for_publish, NoteMode::FullPage { .. });
            let toast_api = toast;
            let scheduled_label = format_schedule_local_short(publish_at);
            spawn(async move {
                match crate::stores::content::scheduled_posts::schedule_post(
                    content_value,
                    extra_tags,
                    content_warning,
                    is_protected,
                    publish_at,
                )
                .await
                {
                    Ok(_) => {
                        toast_api.success(
                            format!("Scheduled for {scheduled_label}"),
                            nostrblue_ui::toast::ToastOptions::new()
                                .duration(std::time::Duration::from_secs(3)),
                        );
                        content.set(String::new());
                        zapraiser_sats_input.set(String::new());
                        zap_splits_state.write().clear();
                        schedule_target.set(ScheduleTarget::Now);
                        show_post_options.set(false);
                        editor.clear_draft();
                        unsaved.reset();
                        scheduled_posts.set(
                            crate::stores::content::scheduled_posts::list_scheduled_posts(),
                        );
                        show_media_uploader.set(false);
                        is_publishing.set(false);
                        if is_fullpage {
                            nav.push(Route::Home {
                                list: String::new(),
                            });
                        }
                    }
                    Err(e) => {
                        publish_feedback.set(Some((false, e)));
                        is_publishing.set(false);
                    }
                }
            });
            return;
        }

        match mode_for_publish {
            NoteMode::Inline => {
                let mut content = editor.content;
                let mut show_media_uploader = editor.show_media_uploader;
                let toast_api = toast;
                spawn(async move {
                    match publish_note_tracked(
                        content_value,
                        extra_tags,
                        content_warning.clone(),
                        is_protected,
                    )
                    .await
                    {
                        Ok(result) => {
                            log::info!("Note published: {}", result.event_id);
                            if result.is_success() {
                                if let Some(event) = result.event {
                                    feed_cache::push_optimistic_feed_item(FeedItem::original(
                                        event,
                                    ));
                                }
                                show_queued_toast(toast_api, "Note");
                                content.set(String::new());
                                zapraiser_sats_input.set(String::new());
                                zap_splits_state.write().clear();
                                show_post_options.set(false);
                                editor.clear_draft();
                                unsaved.reset();
                                show_media_uploader.set(false);
                                is_publishing.set(false);
                            } else {
                                feedback_version.bump();
                                let current_version = feedback_version.current();
                                publish_feedback.set(Some((
                                    false,
                                    "Failed to publish note".to_string(),
                                )));
                                is_publishing.set(false);
                                crate::platform::timer::sleep_ms(3000).await;
                                if feedback_version.current() == current_version {
                                    publish_feedback.set(None);
                                }
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                            feedback_version.bump();
                            let current_version = feedback_version.current();
                            publish_feedback.set(Some((false, format!("Failed to publish: {e}"))));
                            is_publishing.set(false);
                            crate::platform::timer::sleep_ms(5000).await;
                            if feedback_version.current() == current_version {
                                publish_feedback.set(None);
                            }
                        }
                    }
                });
            }
            NoteMode::FullPage { .. } => {
                let nav = navigator;
                let toast_api = toast;
                spawn(async move {
                    match publish_note_tracked(
                        content_value,
                        extra_tags,
                        content_warning.clone(),
                        is_protected,
                    )
                    .await
                    {
                        Ok(result) => {
                            if result.is_success() {
                                if let Some(event) = result.event {
                                    feed_cache::push_optimistic_feed_item(FeedItem::original(event));
                                }
                                show_queued_toast(toast_api, "Note");
                                editor.clear();
                                zapraiser_sats_input.set(String::new());
                                zap_splits_state.write().clear();
                                show_post_options.set(false);
                                editor.clear_draft();
                                unsaved.reset();
                                nav.push(Route::Home {
                                    list: String::new(),
                                });
                            } else {
                                publish_feedback.set(Some((
                                    false,
                                    "Failed to publish note — your draft was preserved.".to_string(),
                                )));
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                            publish_feedback
                                .set(Some((false, format!("Failed to publish: {e}"))));
                        }
                    }
                    is_publishing.set(false);
                });
            }
        }
    });

    let textarea_rows: u32 = match &mode {
        NoteMode::Inline => {
            if *is_focused.read() || *editor.char_count.read() > 0 {
                4
            } else {
                2
            }
        }
        NoteMode::FullPage { .. } => 8,
    };

    let current_schedule = *schedule_target.read();
    let schedule_is_valid = current_schedule
        .resolve_publish_at(crate::platform::timestamp::now_secs())
        .is_ok();
    let publish_label = current_schedule.submit_label("Post");

    match &mode {
        NoteMode::Inline => rsx! {
            div { class: "border-b border-border p-4 bg-background",
                if !*is_authenticated.read() {
                    div { class: "text-center py-6 text-sm text-muted-foreground",
                        p { "Sign in to create posts" }
                    }
                } else if !has_signer {
                    div { class: "text-center py-4 text-xs text-muted-foreground flex items-center justify-center gap-2",
                        span { "Read-only session — connect a signer in Settings to post." }
                        Link {
                            to: Route::Settings {},
                            class: "font-semibold text-blue-500 hover:underline",
                            "Settings"
                        }
                    }
                } else {
                    if let Some((is_success, message)) = publish_feedback.read().clone() {
                        div {
                            role: "alert",
                            class: if is_success {
                                "mb-3 p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-600 dark:text-amber-400 text-sm flex items-center gap-2"
                            } else {
                                "mb-3 p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-sm flex items-center gap-2"
                            },
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "flex-1", "{message}" }
                            button {
                                r#type: "button",
                                aria_label: "Dismiss message",
                                class: "p-1 rounded-lg hover:bg-black/5 dark:hover:bg-white/10 transition cursor-pointer",
                                onclick: move |_| publish_feedback.set(None),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    ComposerBody {
                        editor,
                        placeholder: "What's happening?".to_string(),
                        textarea_rows,
                        publish_label: publish_label.clone(),
                        on_publish: handle_publish,
                        on_cancel: move |_| {
                            if !editor.content.read().is_empty() {
                                show_discard.set(true);
                            } else {
                                editor.clear();
                                editor.clear_draft();
                                is_focused.set(false);
                            }
                        },
                        on_focus: move |_| is_focused.set(true),
                        thread_participants: None,
                        show_post_options: Some(show_post_options),
                        zapraiser_sats: Some(zapraiser_sats_input),
                        schedule_target: Some(schedule_target),
                        zap_splits: Some(zap_splits_state),
                    }
                }
            }
            if !scheduled_posts.read().is_empty() {
                {
                    let count = scheduled_posts.read().len();
                    rsx! {
                        div { class: "mt-2 px-1 space-y-2",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *show_scheduled_drawer.peek();
                                    show_scheduled_drawer.set(!cur);
                                },
                                ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                "Scheduled ({count})"
                            }
                            if *show_scheduled_drawer.read() {
                                div { class: "p-3 rounded-2xl border border-border bg-card space-y-2",
                                    for item in scheduled_posts.read().iter() {
                                        {
                                            let post_id = item.id.clone();
                                            let preview: String = item.content.chars().take(96).collect();
                                            let exact_local = format_schedule_local_short(item.publish_at_secs);
                                            let countdown = format_future_countdown(
                                                item.publish_at_secs,
                                                crate::platform::timestamp::now_secs(),
                                            );
                                            rsx! {
                                                div {
                                                    key: "sched-inline-{item.id}",
                                                    class: "flex items-center justify-between gap-2 text-xs py-1.5 border-b border-border/50 last:border-b-0",
                                                    div { class: "min-w-0",
                                                        p { class: "truncate text-foreground font-medium", "{preview}" }
                                                        p { class: "text-[11px] text-muted-foreground", "Publishes {exact_local} · {countdown}" }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition disabled:opacity-50 shrink-0 cursor-pointer",
                                                        disabled: cancel_scheduled_action.pending(),
                                                        onclick: move |_| cancel_scheduled_action.call(post_id.clone()),
                                                        "Cancel"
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
            if *show_discard.read() {
                DraftDiscardModal {
                    on_save: move |_| {
                        editor.clear();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_discard: move |_| {
                        editor.clear();
                        editor.clear_draft();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_continue: move |_| {
                        show_discard.set(false);
                    },
                }
            }
        },
        NoteMode::FullPage { quote } => {
            let mut try_close = move || {
                if !editor.content.read().is_empty() {
                    show_discard.set(true);
                } else if navigator.can_go_back() {
                    navigator.go_back();
                } else {
                    navigator.push(Route::Home {
                        list: String::new(),
                    });
                }
            };
            let title = if quote.is_some() {
                "Quote Note".to_string()
            } else {
                "New Note".to_string()
            };
            let draft_badge = if let Some(badge) = current_schedule.short_badge_label() {
                Some(ComposerDraftBadge::Scheduled(badge))
            } else if !quote_present && !editor.content.read().is_empty() {
                Some(ComposerDraftBadge::Saved("Draft saved".to_string()))
            } else {
                None
            };
            let error_banner = publish_feedback
                .read()
                .as_ref()
                .and_then(|(ok, msg)| (!*ok).then(|| msg.clone()));
            let write_relays = relay::nip65::get_write_relays();
            let preview_opts = PublishOptions {
                content_warning: if *editor.is_sensitive.read() {
                    Some(editor.sensitive_reason.read().clone())
                } else {
                    None
                },
                is_protected: *editor.is_protected.read(),
                zap_splits: zap_splits_state.read().clone(),
                zapraiser_sats: zapraiser_sats_input
                    .read()
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|&s| s > 0),
                ..Default::default()
            };
            let option_tags = preview_opts.to_raw_tags();

            rsx! {
                ComposerShell {
                    action: Some(CreateAction::Note),
                    title,
                    subtitle: Some("NIP-01 · Kind 1 · Full Nostr toolbar".to_string()),
                    width: ComposerWidth::Compact,
                    back_route: Some(Route::Home { list: String::new() }),
                    on_back: move |_| try_close(),
                    submit_label: publish_label.clone(),
                    submitting_label: if current_schedule.is_scheduled() {
                        "Scheduling…".to_string()
                    } else {
                        "Posting…".to_string()
                    },
                    can_submit: *editor.can_publish.read() && schedule_is_valid,
                    is_submitting: *editor.is_publishing.read(),
                    on_submit: handle_publish,
                    draft_badge,
                    error: error_banner,
                    on_dismiss_error: move |_| publish_feedback.set(None),
                    header_actions: Some(rsx! {
                        ComposerSegmentedControl {
                            compact: true,
                            options: vec![
                                SegmentedOption::new("write", "Write"),
                                SegmentedOption::new("preview", "Preview"),
                            ],
                            value: if *preview_mode.read() { "preview".to_string() } else { "write".to_string() },
                            on_change: move |val: String| preview_mode.set(val == "preview"),
                        }
                    }),

                    ComposerCard {
                        div { class: "flex items-start gap-3",
                            crate::routes::CurrentUserAvatar {
                                class: "w-10 h-10 rounded-full shrink-0 mt-0.5".to_string(),
                            }
                            div { class: "flex-1 min-w-0",
                                ComposerBody {
                                    editor,
                                    placeholder: if quote.is_some() {
                                        "Add your commentary on this post…".to_string()
                                    } else {
                                        "What's on your mind? Type @ to mention, # for tags, or attach Blossom media…".to_string()
                                    },
                                    textarea_rows,
                                    textarea_class: Some(
                                        "w-full min-h-[200px] p-3.5 text-base sm:text-lg bg-background/60 border border-border rounded-2xl resize-y focus:outline-hidden focus:ring-2 focus:ring-blue-500/45 focus:border-blue-500/60 transition"
                                            .to_string(),
                                    ),
                                    publish_label: publish_label.clone(),
                                    on_publish: handle_publish,
                                    thread_participants: None,
                                    show_post_options: Some(show_post_options),
                                    zapraiser_sats: Some(zapraiser_sats_input),
                                    schedule_target: Some(schedule_target),
                                    zap_splits: Some(zap_splits_state),
                                    preview_mode: Some(preview_mode),
                                    hide_submit_button: true,
                                }
                            }
                        }
                    }

                    // Relay transparency & raw tag inspector footer
                    div { class: "space-y-2.5",
                        div { class: "flex flex-wrap items-center justify-between gap-2 px-1",
                            div { class: "flex flex-wrap items-center gap-1.5",
                                button {
                                    r#type: "button",
                                    class: if *show_relay_drawer.read() {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let cur = *show_relay_drawer.peek();
                                        show_relay_drawer.set(!cur);
                                    },
                                    GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{write_relays.len()} write relays · Outbox gossip"
                                }
                                button {
                                    r#type: "button",
                                    class: if *show_tags_drawer.read() {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let cur = *show_tags_drawer.peek();
                                        show_tags_drawer.set(!cur);
                                    },
                                    CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Inspect tags ({option_tags.len()})"
                                }
                                if !scheduled_posts.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        class: if *show_scheduled_drawer.read() {
                                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let cur = *show_scheduled_drawer.peek();
                                            show_scheduled_drawer.set(!cur);
                                        },
                                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Scheduled ({scheduled_posts.read().len()})"
                                    }
                                }
                            }
                            span { class: "text-[11px] text-muted-foreground hidden sm:inline",
                                "Ctrl/Cmd + Enter to publish"
                            }
                        }

                        if *show_scheduled_drawer.read() && !scheduled_posts.read().is_empty() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Scheduled Posts" }
                                    span { class: "text-[11px] text-muted-foreground", "Backed up as encrypted NIP-37 drafts" }
                                }
                                for item in scheduled_posts.read().iter() {
                                    {
                                        let post_id = item.id.clone();
                                        let preview: String = item.content.chars().take(120).collect();
                                        let exact_local = format_schedule_local_short(item.publish_at_secs);
                                        let countdown = format_future_countdown(
                                            item.publish_at_secs,
                                            crate::platform::timestamp::now_secs(),
                                        );
                                        rsx! {
                                            div {
                                                key: "sched-full-{item.id}",
                                                class: "flex items-center justify-between gap-3 py-2 border-t border-border/50 text-xs",
                                                div { class: "min-w-0",
                                                    p { class: "truncate text-foreground font-medium", "{preview}" }
                                                    p { class: "text-[11px] text-muted-foreground", "Publishes {exact_local} · {countdown}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition disabled:opacity-50 shrink-0 cursor-pointer",
                                                    disabled: cancel_scheduled_action.pending(),
                                                    onclick: move |_| cancel_scheduled_action.call(post_id.clone()),
                                                    "Cancel"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if *show_relay_drawer.read() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Publishing to Write Relays" }
                                    span { class: "text-[11px] text-muted-foreground", "Mentions propagate via NIP-65 outbox" }
                                }
                                if write_relays.is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No write relays connected yet." }
                                } else {
                                    div { class: "flex flex-wrap gap-1.5",
                                        for url in write_relays.iter() {
                                            {
                                                let host = url
                                                    .trim_start_matches("wss://")
                                                    .trim_start_matches("ws://")
                                                    .trim_end_matches('/');
                                                rsx! {
                                                    span {
                                                        key: "note-wr-{url}",
                                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/60 border border-border text-[11px] font-mono text-foreground",
                                                        CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                                                        "{host}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if *show_tags_drawer.read() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Event Tags · Kind 1" }
                                    span { class: "text-[11px] text-muted-foreground font-mono", "Auto: p, q, emoji, imeta" }
                                }
                                if option_tags.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "No explicit option tags set. Mentions, quotes, custom emojis, and Blossom imeta tags are added automatically on sign."
                                    }
                                } else {
                                    div { class: "space-y-1 max-h-36 overflow-y-auto scrollbar-styled font-mono text-[11px]",
                                        for (i, t) in option_tags.iter().enumerate() {
                                            div {
                                                key: "note-tag-{i}",
                                                class: "px-2.5 py-1 rounded-lg bg-muted/50 border border-border/70 break-all",
                                                {serde_json::to_string(t).unwrap_or_default()}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if *show_discard.read() {
                    DraftDiscardModal {
                        on_save: move |_| {
                            editor.clear();
                            show_discard.set(false);
                            if navigator.can_go_back() {
                                navigator.go_back();
                            } else {
                                navigator.push(Route::Home {
                                    list: String::new(),
                                });
                            }
                        },
                        on_discard: move |_| {
                            editor.clear();
                            editor.clear_draft();
                            show_discard.set(false);
                            if navigator.can_go_back() {
                                navigator.go_back();
                            } else {
                                navigator.push(Route::Home {
                                    list: String::new(),
                                });
                            }
                        },
                        on_continue: move |_| {
                            show_discard.set(false);
                        },
                    }
                }
            }
        }
    }
}
