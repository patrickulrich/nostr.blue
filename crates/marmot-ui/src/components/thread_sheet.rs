//! Focused NIP-22 Thread Drawer (`Sheet`) for `kind 1111` encrypted threads.
//!
//! Sends `kind 1111` replies using [`build_nip22_thread_reply_tags`] which
//! deliberately omits the parent-author lowercase `p` tag per MDK wire spec.

use dioxus::prelude::*;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_core::stores::profiles;
use nostrblue_icons::{SendIcon, SpinnerIcon};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::{DecryptedMarmotMessage, KIND_INNER_THREAD_REPLY};
use nostrblue_shared_ui::components::{
    Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle, UserAvatar,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use super::message_index::{GroupMessageIndex, build_nip22_thread_reply_tags};

#[component]
pub fn ThreadDrawerSheet(
    open: Signal<bool>,
    group_id: String,
    root_message: Option<DecryptedMarmotMessage>,
    replies: Vec<DecryptedMarmotMessage>,
    index: GroupMessageIndex,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let mut draft = use_signal(String::new);
    let sending = use_signal(|| false);

    let root_clone = root_message.clone();
    let last_parent = replies.last().cloned().or_else(|| root_message.clone());

    let send_reply = {
        let gid = group_id.clone();
        let root_opt = root_clone.clone();
        let parent_opt = last_parent.clone();
        move || {
            let mut draft = draft;
            let mut sending = sending;
            let text = draft.peek().trim().to_string();
            if text.is_empty() || *sending.peek() {
                return;
            }
            let (Some(root), Some(parent)) = (root_opt.clone(), parent_opt.clone()) else {
                return;
            };
            let gid = gid.clone();
            let toast = toast;
            sending.set(true);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    sending.set(false);
                    return;
                };
                let tags = build_nip22_thread_reply_tags(&root, &parent, &[]);
                match port
                    .send_group_rumor(gid, KIND_INNER_THREAD_REPLY, text, tags)
                    .await
                {
                    Ok(_) => draft.set(String::new()),
                    Err(e) => toast.error(format!("Thread reply failed: {e}"), ToastOptions::new()),
                }
                sending.set(false);
            });
        }
    };

    let open_val = *open.read();

    rsx! {
        Sheet {
            open: Some(open_val),
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent { side: SheetSide::Right, class: Some("w-full sm:max-w-md flex flex-col".to_string()),
                SheetHeader {
                    SheetTitle { "Thread ({replies.len()})" }
                }
                div { class: "flex-1 min-h-0 overflow-y-auto p-4 space-y-3 scrollbar-minimal",
                    if let Some(ref root) = root_message {
                        {
                            let profile = profiles::get_cached_profile_tracked(&root.sender_pubkey_hex);
                            let name = profile
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| truncate_pubkey(&root.sender_pubkey_hex));
                            let pic = profile.as_ref().and_then(|p| p.picture.clone());
                            let body = index
                                .effective_content(root)
                                .unwrap_or("Message deleted");
                            rsx! {
                                div { class: "rounded-xl border border-border bg-muted/40 p-3 space-y-1.5",
                                    div { class: "flex items-center gap-2",
                                        UserAvatar {
                                            picture: pic,
                                            name: name.clone(),
                                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                                            author_pubkey: Some(root.sender_pubkey_hex.clone()),
                                        }
                                        span { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                                    }
                                    p { class: "text-sm text-foreground whitespace-pre-wrap break-words", "{body}" }
                                }
                            }
                        }
                    }

                    if replies.is_empty() {
                        p { class: "text-xs text-muted-foreground text-center py-6",
                            "No replies in this thread yet."
                        }
                    } else {
                        for rep in replies {
                            {
                                let profile = profiles::get_cached_profile_tracked(&rep.sender_pubkey_hex);
                                let name = profile
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| truncate_pubkey(&rep.sender_pubkey_hex));
                                let pic = profile.as_ref().and_then(|p| p.picture.clone());
                                let body = index
                                    .effective_content(&rep)
                                    .unwrap_or("Message deleted");
                                rsx! {
                                    div {
                                        key: "thread-rep-{rep.event_id}",
                                        class: "rounded-xl border border-border/70 bg-card p-3 space-y-1",
                                        div { class: "flex items-center gap-2",
                                            UserAvatar {
                                                picture: pic,
                                                name: name.clone(),
                                                class: "w-6 h-6 rounded-full shrink-0".to_string(),
                                                author_pubkey: Some(rep.sender_pubkey_hex.clone()),
                                            }
                                            span { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                                        }
                                        p { class: "text-sm text-foreground whitespace-pre-wrap break-words", "{body}" }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "p-3 border-t border-border flex items-end gap-2 bg-background",
                    textarea {
                        rows: "2",
                        placeholder: "Reply in thread…",
                        value: "{draft}",
                        class: "flex-1 resize-none rounded-xl border border-border bg-card px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        oninput: move |e| draft.set(e.value()),
                        onkeydown: {
                            let send_key = send_reply.clone();
                            move |e: KeyboardEvent| {
                                if e.key() == Key::Enter && !e.modifiers().shift() {
                                    e.prevent_default();
                                    send_key();
                                }
                            }
                        },
                    }
                    button {
                        r#type: "button",
                        disabled: draft.read().trim().is_empty() || *sending.read(),
                        class: "p-2.5 rounded-xl bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 transition cursor-pointer shrink-0",
                        onclick: move |_| send_reply(),
                        if *sending.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            SendIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
        }
    }
}
