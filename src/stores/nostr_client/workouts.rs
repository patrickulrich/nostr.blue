//! Workouts (kind 1301, NIP-101e)
//!
//! Publishes workout records in the canonical activity wire format,
//! interoperable with the strength form on read.
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::utils::nips::nip101e::{self, WorkoutDraft};
use dioxus::prelude::ReadableExt;

/// Publish a workout record (kind 1301) with relay feedback.
/// NIP-101e (draft), interoperable with both wire forms.
pub async fn publish_workout_tracked(draft: WorkoutDraft) -> Result<PublishResult, String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    if draft.duration_seconds == 0 {
        return Err("Workout duration must be greater than zero".to_string());
    }
    log::info!(
        "Publishing workout: {} ({})",
        draft.title.as_deref().unwrap_or(draft.exercise.code()),
        draft.exercise.code()
    );
    let workout_id = uuid::Uuid::new_v4().to_string();
    let builder = nip101e::build_workout_event(&draft, workout_id);
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Workout,
    )
    .await
    .map_err(|e| format!("Failed to sign workout: {}", e))?;
    let event_id = event.id.to_hex();
    log::info!("Workout enqueued: {} (queue: {})", event_id, queue_id);
    Ok(PublishResult::queued(queue_id, event_id))
}

/// Publish a workout; returns the event id. See [publish_workout_tracked].
pub async fn publish_workout(draft: WorkoutDraft) -> Result<String, String> {
    publish_workout_tracked(draft)
        .await
        .map(|result| result.event_id)
}
