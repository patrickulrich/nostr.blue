//! Workout detail viewer for kind-1301 events.
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::WorkoutCard;
use crate::hooks::{use_comment_thread, use_mute_block_cache};
use crate::stores::nostr_client;
use crate::utils::nips::nip101e::KIND_WORKOUT;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind};
use std::time::Duration;

async fn fetch_workout_by_id(event_id: EventId) -> Result<Option<NostrEvent>, String> {
    let filter = Filter::new()
        .id(event_id)
        .kind(Kind::from(KIND_WORKOUT))
        .limit(1);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch workout: {}", e))?;
    Ok(events.into_iter().next())
}

#[component]
pub fn WorkoutViewer(note_id: String) -> Element {
    let mut workout_event = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let thread = use_comment_thread(use_memo(move || {
        workout_event.read().clone().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    use_effect(use_reactive!(|note_id| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("Waiting for client initialization before loading workout...");
            return;
        }
        spawn(async move {
            loading.set(true);
            error.set(None);
            match crate::utils::nips::nip19::parse_event_id(&note_id) {
                Some(parsed) => {
                    let event_id = parsed.event_id;
                    match fetch_workout_by_id(event_id).await {
                        Ok(Some(event)) => {
                            workout_event.set(Some(event));
                            loading.set(false);
                        }
                        Ok(None) => {
                            error.set(Some("Workout not found".to_string()));
                            loading.set(false);
                        }
                        Err(e) => {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
                None => {
                    error.set(Some("Invalid workout ID".to_string()));
                    loading.set(false);
                }
            }
        });
    }));

    let content = workout_event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            div { class: "border-b border-border",
                WorkoutCard {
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
            back_to: crate::routes::Route::Workouts {},
            back_label: "Back to Workouts".to_string(),
            title: "Workout".to_string(),
            what: "workout".to_string(),
            not_found_picture: "\u{1F3CB}\u{FE0F}".to_string(),
            loading,
            error,
            content,
        }
    }
}
