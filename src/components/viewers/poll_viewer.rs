use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::PollCard;
use crate::hooks::{use_comment_thread, use_mute_block_cache};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind};
use std::time::Duration;

#[component]
pub fn PollViewer(noteid: String) -> Element {
    let mut poll_event = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let thread = use_comment_thread(use_memo(move || {
        poll_event.read().clone().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    use_effect(use_reactive!(|noteid| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("Waiting for client initialization before loading poll...");
            return;
        }
        spawn(async move {
            loading.set(true);
            error.set(None);
            match crate::utils::nips::nip19::parse_event_id(&noteid) {
                Some(parsed) => {
                    let event_id = parsed.event_id;
                    match fetch_poll_by_id(event_id).await {
                        Ok(Some(event)) => {
                            poll_event.set(Some(event));
                            loading.set(false);
                        }
                        Ok(None) => {
                            error.set(Some("Poll not found".to_string()));
                            loading.set(false);
                        }
                        Err(e) => {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
                None => {
                    error.set(Some("Invalid poll ID".to_string()));
                    loading.set(false);
                }
            }
        });
    }));

    let content = poll_event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            div { class: "border-b border-border",
                PollCard {
                    event,
                    replies_count: Some(thread.known_total()),
                    on_comment_created: move |comment_event: NostrEvent| {
                        thread.add.call(comment_event);
                    },
                }
            }
            CommentThreadSection {
                thread,
                root: root.clone(),
                reply_root: Some(root),
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: crate::routes::Route::Polls {},
            back_label: "Back to Polls".to_string(),
            title: "\u{1F4CA} Poll".to_string(),
            what: "poll".to_string(),
            not_found_picture: "\u{1F4CA}".to_string(),
            loading,
            error,
            content,
        }
    }
}

async fn fetch_poll_by_id(event_id: EventId) -> Result<Option<NostrEvent>, String> {
    let filter = Filter::new().id(event_id).kind(Kind::Poll).limit(1);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch poll: {}", e))?;
    Ok(events.into_iter().next())
}
