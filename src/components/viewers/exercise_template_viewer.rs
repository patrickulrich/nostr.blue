//! Exercise-template detail viewer for kind-33401 addressable events.
use crate::components::viewers::ViewerShell;
use crate::components::ExerciseTemplateCard;
use crate::stores::nostr_client;
use crate::utils::nips::nip101e::KIND_EXERCISE_TEMPLATE;
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::time::Duration;

async fn fetch_template_by_naddr(naddr: &str) -> std::result::Result<Option<NostrEvent>, String> {
    let coordinate = Coordinate::from_bech32(naddr)
        .or_else(|_| Coordinate::parse(naddr))
        .map_err(|e| format!("Invalid exercise-template address: {}", e))?;
    let filter = Filter::new()
        .kind(coordinate.kind)
        .author(coordinate.public_key)
        .identifier(coordinate.identifier)
        .limit(1);
    let events = nostr_client::fetch_events_aggregated_outbox(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch exercise template: {}", e))?;
    Ok(events.into_iter().next())
}

#[component]
pub fn ExerciseTemplateViewer(naddr: String) -> Element {
    let mut template_event = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);

    use_effect(use_reactive!(|naddr| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            loading.set(true);
            error.set(None);
            match fetch_template_by_naddr(&naddr).await {
                Ok(Some(event)) => {
                    if event.kind == Kind::from(KIND_EXERCISE_TEMPLATE) {
                        template_event.set(Some(event));
                    } else {
                        error.set(Some("Event is not an exercise template".to_string()));
                    }
                    loading.set(false);
                }
                Ok(None) => {
                    error.set(Some("Exercise template not found".to_string()));
                    loading.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    }));

    let content = template_event.read().clone().map(|event| {
        rsx! {
            ExerciseTemplateCard { event }
        }
    });
    rsx! {
        ViewerShell {
            back_to: crate::routes::Route::Workouts {},
            back_label: "Back to Workouts".to_string(),
            title: "Exercise Template".to_string(),
            what: "exercise template".to_string(),
            not_found_picture: "\u{1F3CB}\u{FE0F}".to_string(),
            loading,
            error,
            content,
        }
    }
}
