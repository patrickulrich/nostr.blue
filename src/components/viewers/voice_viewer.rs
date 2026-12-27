use nostrblue_protocol::CompactSortExt;
use crate::components::viewers::ViewerShell;
use crate::components::{ThreadedComment, VoiceMessageCard, VoiceReplyComposer};
use crate::hooks::{use_relay_subscription, use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::{event_cache, nostr_client};
use crate::utils::build_thread_tree;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind};
use std::time::Duration;

#[component]
pub fn VoiceViewer(voice_id: String) -> Element {
    let viewer = use_viewer_event(Some(ViewerEventRef::EventId(voice_id)), None);
    let mut replies = use_signal(Vec::<Event>::new);
    let mut loading_replies = use_signal(|| false);
    let mut show_voice_reply_composer = use_signal(|| false);
    let reply_guard = use_stale_guard();
    let reload_nonce = use_stale_guard();

    let reload_tick = reload_nonce.track();
    let root_id = use_memo(move || viewer.event.read().as_ref().map(|e| e.id));
    let relays_ready = *nostr_client::CLIENT_INITIALIZED.read()
        && (!*nostr_client::HAS_SIGNER.read()
            || *crate::stores::relay::USER_RELAYS_APPLIED.read());

    use_effect(use_reactive(
        (&*root_id.read(), &relays_ready, &reload_tick),
        move |(event_id_opt, ready, _tick)| {
            let Some(event_id) = event_id_opt else {
                replies.set(Vec::new());
                loading_replies.set(false);
                return;
            };
            if !ready {
                return;
            }
            let stamp = reply_guard.bump();
            loading_replies.set(replies.peek().is_empty());
            spawn(async move {
                let filter = Filter::new()
                    .kinds([Kind::VoiceMessageReply, Kind::TextNote, Kind::Comment])
                    .event(event_id)
                    .limit(500);
                let fetched = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
                    .await
                    .unwrap_or_default();
                if reply_guard.is_stale(stamp) {
                    return;
                }
                let mut seen_ids = std::collections::HashSet::new();
                let mut unique: Vec<Event> = fetched
                    .into_iter()
                    .filter(|ev| {
                        seen_ids.insert(ev.id)
                            && !event_cache::is_event_deleted_peek(&ev.id, &ev.pubkey)
                            && !event_cache::is_author_vanished_peek(
                                &ev.pubkey,
                                ev.created_at.as_secs(),
                            )
                    })
                    .collect();
                unique.sort_compact_by_key(|a| a.created_at);
                replies.set(unique);
                loading_replies.set(false);
            });
        },
    ));

    {
        let voice_id = *root_id.read();
        let reply_since = crate::hooks::use_pinned_since(voice_id);
        let reply_filter = (relays_ready)
            .then_some(voice_id)
            .flatten()
            .map(|id| {
                Filter::new()
                    .kinds([Kind::TextNote, Kind::VoiceMessageReply, Kind::Comment])
                    .event(id)
                    .since(reply_since)
                    .limit(0)
            });
        use_relay_subscription(reply_filter, move |event: &nostr::event::Event| {
            let already_exists = replies.peek().iter().any(|e| e.id == event.id);
            if !already_exists && !event_cache::is_event_deleted_peek(&event.id, &event.pubkey) {
                replies.write().push(event.clone());
            }
        });
    }

    let content = viewer.event.read().clone().map(|event| {
        let reply_vec = replies.read().clone();
        let reply_count = reply_vec.len();
        let thread_tree = build_thread_tree(reply_vec, &event.id);
        rsx! {
            VoiceMessageCard { event: event.clone() }
            div { class: "border-t border-border mt-4",
                div { class: "p-4 flex items-center justify-between",
                    h3 { class: "font-semibold text-lg", "Replies ({reply_count})" }
                    button {
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        onclick: move |_| show_voice_reply_composer.set(true),
                        "+ Voice Reply"
                    }
                }
                div { class: "px-4 pb-4",
                    if *loading_replies.read() {
                        div { class: "text-center py-8 text-muted-foreground",
                            "Loading replies..."
                        }
                    } else if thread_tree.is_empty() {
                        div { class: "text-center py-8 text-muted-foreground",
                            "No replies yet. Be the first to reply!"
                        }
                    } else {
                        div { class: "divide-y divide-border",
                            for node in thread_tree {
                                {
                                    if node.event.kind == Kind::VoiceMessageReply {
                                        rsx! {
                                            div { key: "{node.event.id}", class: "py-4",
                                                VoiceMessageCard { event: node.event.clone() }
                                                if !node.children.is_empty() {
                                                    div { class: "ml-4 border-l-2 border-border pl-4",
                                                        for child in &node.children {
                                                            {render_reply_node(child)}
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {
                                            ThreadedComment { key: "{node.event.id}", node: node.clone(), depth: 0 }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if *show_voice_reply_composer.read() {
                VoiceReplyComposer {
                    reply_to: event.clone(),
                    on_close: move |_| show_voice_reply_composer.set(false),
                    on_success: move |_| {
                        show_voice_reply_composer.set(false);
                        reload_nonce.bump();
                    },
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::VoiceMessages {},
            back_label: "Back".to_string(),
            title: "Voice Message".to_string(),
            max_width: "max-w-[600px]",
            what: "voice message".to_string(),
            not_found_picture: "🎤".to_string(),
            on_retry: Some(viewer.refresh),
            loading: viewer.loading,
            error: viewer.error,
            content,
        }
    }
}

fn render_reply_node(node: &crate::utils::thread_tree::ThreadNode) -> Element {
    if node.event.kind == Kind::VoiceMessageReply {
        rsx! {
            div { key: "{node.event.id}", class: "py-4",
                VoiceMessageCard { event: node.event.clone() }
                if !node.children.is_empty() {
                    div { class: "ml-4 border-l-2 border-border pl-4",
                        for child in &node.children {
                            {render_reply_node(child)}
                        }
                    }
                }
            }
        }
    } else {
        rsx! {
            ThreadedComment { key: "{node.event.id}", node: node.clone(), depth: 0 }
        }
    }
}
