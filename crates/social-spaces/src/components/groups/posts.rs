//! NIP-7D Group Threads (`kind:11`) & NIP-22 Thread Replies (`kind:1111`, with
//! legacy `kind:12` read fallback).
//!
//! Includes a clean inline "New Thread" composer and per-thread expandable
//! reply stream with inline reply box.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{MessageCircleIcon, PlusIcon, SendIcon, XIcon};
use crate::components::{RichContent, UserAvatar, WotAuthorCue};
use crate::hooks::{use_author_metadata, use_windowed_list_scoped, WindowConfig};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    publish_group_thread, publish_group_thread_reply, GroupNote,
};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::time;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashMap;
use std::time::Duration;

#[component]
pub fn GroupPostsView(
    notes: Vec<GroupNote>,
    relay_url: String,
    group_id: String,
    can_write: bool,
    on_note_published: EventHandler<GroupNote>,
    #[props(default = false)] has_more: bool,
    #[props(default = false)] loading_more: bool,
    #[props(default)] on_load_more: Option<EventHandler<()>>,
) -> Element {
    let toast = consume_toast();
    let mut show_composer = use_signal(|| false);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let mut publishing = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let list_container_id = use_hook(|| format!("group-threads-window-{}", uuid::Uuid::new_v4()));

    let top_level: Vec<&GroupNote> = notes
        .iter()
        .filter(|n| n.root_id.is_none() && n.reply_to.is_none())
        .collect();
    let head_key = top_level.first().map(|n| n.id.clone());
    let window_slice = use_windowed_list_scoped(
        top_level.len(),
        head_key,
        Some(list_container_id.clone()),
        WindowConfig::FEED,
    );
    let visible_top_level = &top_level[window_slice.range()];

    let mut replies_by_root: HashMap<String, Vec<GroupNote>> = HashMap::new();
    for note in &notes {
        if let Some(root) = note.root_id.as_ref().or(note.reply_to.as_ref()) {
            replies_by_root
                .entry(root.clone())
                .or_default()
                .push(note.clone());
        }
    }
    for list in replies_by_root.values_mut() {
        list.sort_compact_by_key(|n| n.created_at);
    }

    let relay_for_post = relay_url.clone();
    let gid_for_post = group_id.clone();

    rsx! {
        div { class: "flex-1 overflow-y-auto p-4 max-w-3xl w-full mx-auto space-y-4 scrollbar-minimal",
            // Header + New Thread trigger
            div { class: "flex items-center justify-between gap-2",
                div {
                    h2 { class: "text-sm font-semibold text-foreground",
                        {if top_level.len() == 1 {
                            "1 Thread".to_string()
                        } else {
                            format!("{} Threads", top_level.len())
                        }}
                    }
                    p { class: "text-xs text-muted-foreground", "NIP-7D discussions & NIP-22 replies" }
                }
                if has_signer && can_write {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer",
                        onclick: move |_| show_composer.toggle(),
                        if *show_composer.read() {
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                            span { {tr("common.cancel")} }
                        } else {
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "New Thread" }
                        }
                    }
                }
            }

            // Inline New Thread composer (kind:11)
            if *show_composer.read() && has_signer && can_write {
                div { class: "bg-card border border-border/70 rounded-2xl p-4 space-y-3",
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm font-medium rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        placeholder: "Thread title (optional)",
                        value: "{title}",
                        disabled: *publishing.read(),
                        oninput: move |e| title.set(e.value()),
                    }
                    textarea {
                        rows: "3",
                        class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                        placeholder: "Start a topic for the group…",
                        value: "{body}",
                        disabled: *publishing.read(),
                        oninput: move |e| body.set(e.value()),
                    }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            disabled: *publishing.read() || body.read().trim().is_empty(),
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                if *publishing.peek() {
                                    return;
                                }
                                let t = title.peek().trim().to_string();
                                let c = body.peek().trim().to_string();
                                if c.is_empty() {
                                    return;
                                }
                                let r = relay_for_post.clone();
                                let g = gid_for_post.clone();
                                let toast_c = toast;
                                publishing.set(true);
                                spawn(async move {
                                    match publish_group_thread(&r, &g, &t, &c).await {
                                        Ok(note) => {
                                            title.set(String::new());
                                            body.set(String::new());
                                            show_composer.set(false);
                                            on_note_published.call(note);
                                            toast_c.success(
                                                "Thread published".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            );
                                        }
                                        Err(err) => {
                                            toast_c.error(
                                                format!("Failed to publish thread: {err}"),
                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                            );
                                        }
                                    }
                                    publishing.set(false);
                                });
                            },
                            if *publishing.read() { "Publishing…" } else { "Publish Thread" }
                        }
                    }
                }
            }

            if top_level.is_empty() {
                div { class: "flex flex-col items-center justify-center py-16 text-center text-muted-foreground",
                    div { class: "w-11 h-11 rounded-2xl bg-muted/70 flex items-center justify-center mb-3",
                        MessageCircleIcon { class: "w-5 h-5".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground", "No threads yet" }
                    p { class: "text-xs mt-1", "Start a long-form topic discussion that stays organized." }
                }
            } else {
                div { id: "{list_container_id}", class: "space-y-4",
                    if window_slice.top_spacer_px > 0.0 {
                        div {
                            style: "height: {window_slice.top_spacer_px}px;",
                            "aria-hidden": "true",
                        }
                    }
                    for (offset, note) in visible_top_level.iter().enumerate() {
                        {
                            let thread_replies = replies_by_root
                                .get(&note.id)
                                .cloned()
                                .unwrap_or_default();
                            rsx! {
                                div {
                                    key: "{note.id}",
                                    class: "nb-virtual-item",
                                    "data-virtual-index": "{window_slice.start + offset}",
                                    GroupThreadCard {
                                        note: (**note).clone(),
                                        replies: thread_replies,
                                        relay_url: relay_url.clone(),
                                        group_id: group_id.clone(),
                                        can_write,
                                        on_reply_published: on_note_published,
                                    }
                                }
                            }
                        }
                    }
                    if window_slice.bottom_spacer_px > 0.0 {
                        div {
                            style: "height: {window_slice.bottom_spacer_px}px;",
                            "aria-hidden": "true",
                        }
                    }
                }
            }

            if has_more
                && let Some(load_more_cb) = on_load_more
            {
                div { class: "flex justify-center pt-2 pb-4",
                    button {
                        r#type: "button",
                        disabled: loading_more,
                        class: "px-4 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| load_more_cb.call(()),
                        if loading_more { "Loading older threads…" } else { "Load older threads" }
                    }
                }
            }
        }
    }
}

#[component]
fn GroupThreadCard(
    note: GroupNote,
    replies: Vec<GroupNote>,
    relay_url: String,
    group_id: String,
    can_write: bool,
    on_reply_published: EventHandler<GroupNote>,
) -> Element {
    let toast = consume_toast();
    let mut expanded = use_signal(|| false);
    let mut reply_draft = use_signal(String::new);
    let mut sending_reply = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();

    let author_pk = note.author.clone();
    let profile = use_author_metadata(author_pk.clone());
    let display_name = profile
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let pic = profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let ts = time::format_time_ago(note.created_at);
    let reply_count = replies.len();
    let root_ev = note.event.clone();

    rsx! {
        article { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
            div { class: "flex items-center gap-2.5",
                Link {
                    to: crate::route_paths::address(&(profile_route_id(&author_pk))),
                    class: "shrink-0",
                    UserAvatar {
                        picture: pic,
                        name: display_name.clone(),
                        class: "w-9 h-9 rounded-full overflow-hidden".to_string(),
                        disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                        alt: display_name.clone(),
                    }
                }
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-1.5",
                        Link {
                            to: crate::route_paths::address(&(profile_route_id(&author_pk))),
                            class: "text-sm font-semibold text-foreground hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: author_pk.clone() }
                    }
                    p { class: "text-xs text-muted-foreground", "{ts}" }
                }
            }

            if let Some(ref heading) = note.title {
                h3 { class: "text-base font-bold text-foreground leading-snug", "{heading}" }
            }

            div { class: "text-sm text-foreground leading-relaxed",
                RichContent {
                    content: note.content.clone(),
                    tags: note.event.tags.iter().cloned().collect(),
                    collapsible: true,
                }
            }

            // Thread footer
            div { class: "flex items-center justify-between pt-2 border-t border-border/50",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| expanded.toggle(),
                    MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                    if reply_count == 0 {
                        span { "Reply" }
                    } else if reply_count == 1 {
                        span { "1 reply" }
                    } else {
                        span { "{reply_count} replies" }
                    }
                }
            }

            // Expanded NIP-22 replies list & composer
            if *expanded.read() {
                div { class: "pt-2 space-y-2.5 border-t border-border/50",
                    for reply in replies.iter() {
                        ThreadReplyItem { key: "{reply.id}", reply: reply.clone() }
                    }

                    if has_signer && can_write {
                        div { class: "flex items-center gap-2 pt-1",
                            input {
                                r#type: "text",
                                class: "flex-1 px-3 py-1.5 text-xs rounded-xl bg-muted/50 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Write a reply…",
                                value: "{reply_draft}",
                                disabled: *sending_reply.read(),
                                oninput: move |e| reply_draft.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: *sending_reply.read() || reply_draft.read().trim().is_empty(),
                                class: "p-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white transition cursor-pointer disabled:opacity-40",
                                aria_label: "Send reply",
                                onclick: move |_| {
                                    if *sending_reply.peek() {
                                        return;
                                    }
                                    let txt = reply_draft.peek().trim().to_string();
                                    if txt.is_empty() {
                                        return;
                                    }
                                    let r = relay_url.clone();
                                    let g = group_id.clone();
                                    let root = root_ev.clone();
                                    let toast_c = toast;
                                    sending_reply.set(true);
                                    spawn(async move {
                                        match publish_group_thread_reply(&r, &g, &root, &txt).await {
                                            Ok(rep) => {
                                                reply_draft.set(String::new());
                                                on_reply_published.call(rep);
                                            }
                                            Err(err) => {
                                                toast_c.error(
                                                    err,
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                        }
                                        sending_reply.set(false);
                                    });
                                },
                                SendIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ThreadReplyItem(reply: GroupNote) -> Element {
    let pk = reply.author.clone();
    let profile = use_author_metadata(pk.clone());
    let name = profile
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pk));
    let pic = profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let ts = time::format_time_ago(reply.created_at);

    rsx! {
        div { class: "flex items-start gap-2 pl-2 border-l-2 border-border/60",
            UserAvatar {
                picture: pic,
                name: name.clone(),
                class: "w-6 h-6 rounded-full overflow-hidden shrink-0 mt-0.5".to_string(),
                disc_class: "bg-primary/15 text-primary text-[10px] font-semibold".to_string(),
                alt: name.clone(),
            }
            div { class: "min-w-0 flex-1",
                div { class: "flex items-center gap-1.5 text-xs",
                    Link {
                        to: crate::route_paths::address(&(profile_route_id(&pk))),
                        class: "font-semibold text-foreground hover:underline truncate",
                        "{name}"
                    }
                    span { class: "text-[11px] text-muted-foreground", "{ts}" }
                }
                div { class: "text-xs text-foreground mt-0.5 leading-relaxed",
                    RichContent {
                        content: reply.content.clone(),
                        tags: reply.event.tags.iter().cloned().collect(),
                    }
                }
            }
        }
    }
}
