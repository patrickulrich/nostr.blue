//! Shared chat message row component reused by NIP-28 Chats and NIP-29 Groups.

use crate::components::icons::{
    CopyIcon, FlagIcon, HeartIcon, MessageCircleIcon, ZapOutlineIcon,
};
use crate::components::{
    CardErrorBoundary, NoteFollowReportBanner, ReportModal, RichContent, UserAvatar, WotAuthorCue,
    ZapModal,
};
use crate::hooks::use_author_metadata;
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles;
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::time::{format_time_ago, to_human_datetime};
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use std::time::Duration;

const QUICK_REACTIONS: &[&str] = &["❤️", "👍", "🔥", "😂", "🙏"];

const AUTHOR_NAME_TINTS: &[&str] = &[
    "text-blue-600 dark:text-blue-400",
    "text-emerald-600 dark:text-emerald-400",
    "text-amber-600 dark:text-amber-400",
    "text-violet-600 dark:text-violet-400",
    "text-rose-600 dark:text-rose-400",
    "text-cyan-600 dark:text-cyan-400",
    "text-orange-600 dark:text-orange-400",
    "text-indigo-600 dark:text-indigo-400",
];

fn author_tint(pubkey_hex: &str) -> &'static str {
    let h = pubkey_hex
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    AUTHOR_NAME_TINTS[h % AUTHOR_NAME_TINTS.len()]
}

/// Reply-to preview context displayed above a chat message body.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatReplyContext {
    pub event_id: String,
    pub author_name: String,
    pub snippet: String,
}

/// Aggregated emoji reaction pill on a chat message.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatReactionChip {
    pub emoji: String,
    pub count: usize,
    pub reacted_by_me: bool,
}

/// Uniform interactive chat message row.
#[component]
pub fn ChatMessageRow(
    /// Underlying Nostr message event (kind 42 for NIP-28, kind 9/10 for NIP-29).
    event: NostrEvent,
    /// Optional reply-to preview strip.
    #[props(default)]
    reply_context: Option<ChatReplyContext>,
    /// Optional reaction pills to render below the message.
    #[props(default)]
    reactions: Vec<ChatReactionChip>,
    /// Show quiet WoT badge next to author name.
    #[props(default = true)]
    show_wot_cue: bool,
    /// Optional role badge (e.g. "Admin" or "Mod" in NIP-29 groups).
    #[props(default)]
    role_badge: Option<String>,
    /// Whether this message is pinned.
    #[props(default = false)]
    is_pinned: bool,
    /// Whether this message has been edited.
    #[props(default = false)]
    is_edited: bool,
    /// Callback when the user clicks Reply.
    #[props(default)]
    on_reply: Option<EventHandler<NostrEvent>>,
    /// Callback when the user clicks a quick reaction or existing reaction pill.
    #[props(default)]
    on_react: Option<EventHandler<(NostrEvent, String)>>,
    /// Additional action buttons appended to the hover toolbar (e.g. Hide/Mute/Pin/Edit/Delete).
    #[props(default)]
    extra_actions: Option<Element>,
    /// Optional custom body override (e.g. inline PollCard for NIP-29 kind 1068).
    #[props(default)]
    custom_body: Option<Element>,
) -> Element {
    let toast = consume_toast();
    let mut show_react_bar = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);

    let event_id_hex = event.id.to_hex();
    let author_pk = event.pubkey.to_hex();
    let has_signer = *HAS_SIGNER.read();

    let author_meta = use_author_metadata(author_pk.clone());
    let display_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let picture = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let lud16 = author_meta.read().as_ref().and_then(|m| m.lud16.clone());

    let profile_addr = profile_route_id(&author_pk);
    let rel_time = format_time_ago(event.created_at.as_secs());
    let full_time = to_human_datetime(event.created_at);
    let tint = author_tint(&author_pk);

    let ev_for_reply = event.clone();
    let ev_for_copy = event.content.clone();
    let ev_for_react = event.clone();

    rsx! {
        div {
            class: "nb-virtual-item",
            "data-event-id": "{event_id_hex}",
            CardErrorBoundary {
                div {
                    class: "group/msg relative flex items-start gap-2.5 px-2.5 py-2 rounded-xl hover:bg-muted/45 transition-colors",
                    // Clickable avatar
                    Link {
                        to: Route::AddressViewer {
                            address: profile_addr.clone(),
                        },
                        class: "shrink-0 mt-0.5",
                        UserAvatar {
                            picture: picture.clone(),
                            name: display_name.clone(),
                            class: "w-8 h-8 rounded-full overflow-hidden".to_string(),
                            disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                            alt: display_name.clone(),
                        }
                    }

                    // Body column
                    div { class: "flex-1 min-w-0",
                        div { class: "empty:hidden mb-1.5",
                            NoteFollowReportBanner { event_id: event_id_hex.clone() }
                        }

                        // Author meta row
                        div { class: "flex items-center flex-wrap gap-1.5 leading-tight",
                            Link {
                                to: Route::AddressViewer {
                                    address: profile_addr.clone(),
                                },
                                class: "text-sm font-semibold hover:underline truncate max-w-[200px] {tint}",
                                "{display_name}"
                            }
                            if let Some(ref badge) = role_badge {
                                span { class: "px-1.5 py-0.5 rounded-md bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold uppercase tracking-wide",
                                    "{badge}"
                                }
                            }
                            if show_wot_cue {
                                WotAuthorCue { author_pubkey: author_pk.clone() }
                            }
                            span {
                                class: "text-[11px] text-muted-foreground tabular-nums",
                                title: "{full_time}",
                                "{rel_time}"
                            }
                            if is_edited {
                                span { class: "text-[11px] text-muted-foreground/80 italic", "(edited)" }
                            }
                            if is_pinned {
                                span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-medium",
                                    "Pinned"
                                }
                            }
                        }

                        // Optional reply quote preview
                        if let Some(ref reply) = reply_context {
                            div { class: "mt-1 mb-1 pl-2.5 py-1 border-l-2 border-blue-500/50 bg-muted/40 rounded-r-lg text-xs text-muted-foreground max-w-full",
                                span { class: "font-semibold text-foreground/80 mr-1.5", "{reply.author_name}" }
                                span { class: "line-clamp-1", "{reply.snippet}" }
                            }
                        }

                        // Message body
                        if let Some(body) = custom_body {
                            div { class: "mt-1.5", {body} }
                        } else {
                            div { class: "mt-0.5 text-sm text-foreground break-words leading-relaxed",
                                RichContent {
                                    content: event.content.clone(),
                                    tags: event.tags.to_vec(),
                                }
                            }
                        }

                        // Reaction pills
                        if !reactions.is_empty() {
                            div { class: "flex flex-wrap items-center gap-1 mt-1.5",
                                for chip in reactions.iter() {
                                    {
                                        let emoji_str = chip.emoji.clone();
                                        let ev_c = ev_for_react.clone();
                                        let active_cls = if chip.reacted_by_me {
                                            "bg-blue-500/15 border-blue-500/40 text-blue-600 dark:text-blue-400"
                                        } else {
                                            "bg-muted/60 border-border/60 text-foreground hover:bg-accent"
                                        };
                                        rsx! {
                                            button {
                                                key: "rx-{chip.emoji}",
                                                r#type: "button",
                                                disabled: !has_signer || on_react.is_none(),
                                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-xs transition cursor-pointer disabled:cursor-default {active_cls}",
                                                onclick: move |_| {
                                                    if let Some(handler) = on_react {
                                                        handler.call((ev_c.clone(), emoji_str.clone()));
                                                    }
                                                },
                                                span { "{chip.emoji}" }
                                                span { class: "text-[11px] tabular-nums font-medium", "{chip.count}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Inline quick reaction bar when opened
                        if *show_react_bar.read() && has_signer && on_react.is_some() {
                            div { class: "mt-1.5 inline-flex items-center gap-1 px-2 py-1 rounded-full bg-card border border-border shadow-md",
                                for emoji in QUICK_REACTIONS.iter() {
                                    {
                                        let em = (*emoji).to_string();
                                        let ev_c = ev_for_react.clone();
                                        rsx! {
                                            button {
                                                key: "qrx-{em}",
                                                r#type: "button",
                                                class: "w-7 h-7 rounded-full hover:bg-accent flex items-center justify-center text-sm transition cursor-pointer",
                                                onclick: move |_| {
                                                    show_react_bar.set(false);
                                                    if let Some(handler) = on_react {
                                                        handler.call((ev_c.clone(), em.clone()));
                                                    }
                                                },
                                                "{em}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Hover / focus action toolbar
                    div { class: "opacity-0 group-hover/msg:opacity-100 focus-within:opacity-100 transition-opacity absolute right-2 -top-2.5 flex items-center gap-0.5 px-1 py-0.5 rounded-xl bg-card/95 backdrop-blur-xs border border-border/80 shadow-sm z-10",
                        if has_signer && on_react.is_some() {
                            button {
                                r#type: "button",
                                title: "React",
                                aria_label: "React to message",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_react_bar.toggle(),
                                HeartIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if has_signer && on_reply.is_some() {
                            button {
                                r#type: "button",
                                title: "Reply",
                                aria_label: "Reply to message",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    if let Some(handler) = on_reply {
                                        handler.call(ev_for_reply.clone());
                                    }
                                },
                                MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                title: "Zap",
                                aria_label: "Zap author",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-amber-500 hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_zap_modal.set(true),
                                ZapOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "Copy text",
                            aria_label: "Copy message text",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                let txt = ev_for_copy.clone();
                                let toast_c = toast;
                                spawn(async move {
                                    if copy_to_clipboard(&txt).await.is_ok() {
                                        toast_c.success(
                                            "Message copied".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                    }
                                });
                            },
                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                title: "Report (NIP-56)",
                                aria_label: "Report message",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_report_modal.set(true),
                                FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if let Some(extra) = extra_actions {
                            {extra}
                        }
                    }
                }
            }

            if *show_zap_modal.read() {
                ZapModal {
                    recipient_pubkey: author_pk.clone(),
                    recipient_name: display_name.clone(),
                    lud16: lud16.clone(),
                    event_id: Some(event_id_hex.clone()),
                    on_close: move |_| show_zap_modal.set(false),
                }
            }

            if *show_report_modal.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pk.clone(),
                    on_close: move |_| show_report_modal.set(false),
                }
            }
        }
    }
}
