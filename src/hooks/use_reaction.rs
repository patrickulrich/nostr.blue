//! use_reaction hook - Centralized reaction handling with optimistic updates
//!
//! This hook encapsulates all reaction (like/unlike) logic including:
//! - Fetching current reaction state
//! - Optimistic UI updates
//! - Rollback on failure
//! - NIP-25 compliant toggle (+ to like, - to unlike)
//! - NIP-30 custom emoji reactions
use crate::hooks::use_global_interaction::{
    enqueue_interaction_fetch, get_global_interaction, peek_global_interaction,
    update_global_user_reaction,
};
use crate::services::aggregation::{invalidate_interaction_counts, InteractionCounts};
use crate::stores::nostr_client::{
    delete_reaction_for_target_tracked, publish_reaction_tracked, HAS_SIGNER,
};
use dioxus::prelude::*;

/// Maximum reactions to fetch per event
const MAX_REACTIONS_FETCH: usize = 500;
/// State of the reaction action
#[derive(Clone, Debug, PartialEq)]
pub enum ReactionState {
    /// No action in progress
    Idle,
    /// Publishing reaction
    Pending,
    /// Action completed successfully
    Success,
    /// Action failed with error message
    Error(String),
}
pub use crate::stores::reactions_store::ReactionEmoji;
/// Return type for the use_reaction hook
#[derive(Clone)]
pub struct UseReaction {
    /// Whether the current user has liked this event
    pub is_liked: Signal<bool>,
    /// Total positive reaction count
    pub like_count: Signal<usize>,
    /// Current state of the reaction action
    pub state: Signal<ReactionState>,
    /// The user's current reaction emoji (if any)
    pub user_reaction: Signal<Option<ReactionEmoji>>,
    /// Function to toggle like state (like if not liked, unlike if liked)
    pub toggle_like: EventHandler<()>,
    /// Function to react with a specific emoji (standard, custom, or like/unlike)
    pub react_with: EventHandler<ReactionEmoji>,
}
/// Plain value snapshot of a [`UseReaction`]'s four signals — what its
/// `PartialEq` compares.
#[derive(Clone, Debug, PartialEq)]
pub struct ReactionSnapshot {
    pub is_liked: bool,
    pub like_count: usize,
    pub state: ReactionState,
    pub user_reaction: Option<ReactionEmoji>,
}
impl UseReaction {
    /// Snapshot the signals into plain values, reading each UNTRACKED.
    ///
    /// This runs inside the *parent's* render (`PartialEq` on props). A
    /// tracked `.read()` there subscribed the parent to every child's
    /// reaction signals, re-rendering it on any like-count change of any
    /// note — a subscription leak with no UI benefit, since the child's own
    /// reads already drive its re-render.
    pub fn snapshot(&self) -> ReactionSnapshot {
        ReactionSnapshot {
            is_liked: *self.is_liked.peek(),
            like_count: *self.like_count.peek(),
            state: (*self.state.peek()).clone(),
            user_reaction: (*self.user_reaction.peek()).clone(),
        }
    }
}
impl PartialEq for UseReaction {
    fn eq(&self, other: &Self) -> bool {
        self.snapshot() == other.snapshot()
    }
}

/// Map a batch-fetched [`InteractionCounts`] row into the user's current
/// reaction emoji, if any. Shared by `use_reaction`'s seed path and by
/// leaf count-sync components so both produce identical emoji state.
pub fn reaction_emoji_from_counts(counts: &InteractionCounts) -> Option<ReactionEmoji> {
    counts.user_reaction.as_ref().map(|r| {
        if r == "+" || r.is_empty() {
            ReactionEmoji::Like
        } else if r == "-" {
            ReactionEmoji::Unlike
        } else if r.starts_with(':') && r.ends_with(':') && r.len() > 2 {
            let shortcode = r[1..r.len() - 1].to_string();
            if let Some(url) = counts.user_reaction_url.as_ref() {
                ReactionEmoji::Custom {
                    shortcode,
                    url: url.clone(),
                }
            } else {
                ReactionEmoji::Standard(r.clone())
            }
        } else {
            ReactionEmoji::Standard(r.clone())
        }
    })
}
/// Hook for managing reaction state on an event
///
/// # Arguments
/// * `event_id` - The hex ID of the event to react to
/// * `event_author` - The hex pubkey of the event author
/// * `precomputed_counts` - Optional precomputed InteractionCounts (from batch fetches)
///
/// # Returns
/// A `UseReaction` struct with signals and handlers for reaction state
///
/// # Example
/// ```rust
/// let reaction = use_reaction(
///     event.id.to_hex(),
///     event.pubkey.to_string(),
///     precomputed_counts.as_ref(),
/// );
///
/// button {
///     disabled: matches!(*reaction.state.read(), ReactionState::Pending),
///     onclick: move |_| reaction.toggle_like.call(()),
///     HeartIcon { filled: *reaction.is_liked.read() }
/// }
/// ```
pub fn use_reaction(
    event_id: String,
    event_author: String,
    precomputed_counts: Option<&InteractionCounts>,
) -> UseReaction {
    use_reaction_with_batch(
        event_id,
        event_author,
        precomputed_counts,
        precomputed_counts.is_some(),
    )
}

fn emoji_to_registry_fields(emoji: Option<&ReactionEmoji>) -> (Option<String>, Option<String>) {
    match emoji {
        Some(ReactionEmoji::Like) => (Some("+".to_string()), None),
        Some(ReactionEmoji::Unlike) => (Some("-".to_string()), None),
        Some(ReactionEmoji::Standard(s)) => (Some(s.clone()), None),
        Some(ReactionEmoji::Custom { shortcode, url }) => {
            (Some(format!(":{shortcode}:")), Some(url.clone()))
        }
        None => (None, None),
    }
}

/// Variant of [`use_reaction`] for cards whose counts arrive asynchronously
/// through a shared batch pipeline (e.g., `Home` viewport engagement +
/// `INTERACTION_REGISTRY`). Setting `managed_by_batch = true` suppresses
/// enqueuing a redundant micro-batch fetch while waiting for the batch
/// pipeline to populate `INTERACTION_REGISTRY`.
pub fn use_reaction_with_batch(
    event_id: String,
    event_author: String,
    precomputed_counts: Option<&InteractionCounts>,
    managed_by_batch: bool,
) -> UseReaction {
    let seeded_global = precomputed_counts
        .is_none()
        .then(|| peek_global_interaction(&event_id))
        .flatten();
    let initial_counts = precomputed_counts.or(seeded_global.as_ref());
    let precomputed_count = precomputed_counts.map(|c| c.likes);
    let precomputed_is_liked = precomputed_counts.and_then(|c| c.user_liked);
    let precomputed_user_reaction =
        precomputed_counts.and_then(reaction_emoji_from_counts as fn(&InteractionCounts) -> Option<ReactionEmoji>);
    let mut is_liked = use_signal(|| initial_counts.and_then(|c| c.user_liked).unwrap_or(false));
    let mut like_count = use_signal(|| initial_counts.map(|c| c.likes).unwrap_or(0));
    let mut state = use_signal(|| ReactionState::Idle);
    let mut user_reaction: Signal<Option<ReactionEmoji>> =
        use_signal(|| initial_counts.and_then(reaction_emoji_from_counts));
    use_effect(use_reactive(
        &(
            precomputed_count,
            precomputed_is_liked,
            precomputed_user_reaction.clone(),
        ),
        move |(count_opt, liked_opt, reaction_opt)| {
            if matches!(*state.peek(), ReactionState::Pending) {
                return;
            }
            if let Some(count) = count_opt {
                let current = *like_count.peek();
                if count > current || (count > 0 && current == 0) {
                    like_count.set(count);
                }
            }
            if let Some(liked) = liked_opt {
                let current_liked = *is_liked.peek();
                if current_liked != liked {
                    is_liked.set(liked);
                }
            }
            if let Some(reaction) = reaction_opt {
                let differs = user_reaction.peek().as_ref() != Some(&reaction);
                if differs {
                    user_reaction.set(Some(reaction.clone()));
                }
            }
        },
    ));
    let event_id_fetch = event_id.clone();
    let has_batch_data = managed_by_batch || precomputed_counts.is_some();
    let mut has_precomputed_data = use_signal(|| has_batch_data);
    use_effect(use_reactive(&has_batch_data, move |has_data| {
        if *has_precomputed_data.peek() != has_data {
            has_precomputed_data.set(has_data);
        }
    }));
    // O(1) per-event reactive subscription to INTERACTION_REGISTRY.
    // Replaces per-card Kind::Reaction (limit 500) N+1 relay REQs with
    // coalesced GlobalInteractionProcessor batching.
    use_effect(use_reactive(&event_id_fetch, move |event_id_for_fetch| {
        if let Some(global_counts) = get_global_interaction(&event_id_for_fetch) {
            if matches!(*state.peek(), ReactionState::Pending) {
                return;
            }
            if *like_count.peek() != global_counts.likes {
                like_count.set(global_counts.likes);
            }
            if let Some(liked) = global_counts.user_liked {
                let current_liked = *is_liked.peek();
                if current_liked != liked {
                    is_liked.set(liked);
                }
            }
            let mapped_emoji = reaction_emoji_from_counts(&global_counts);
            if global_counts.user_liked == Some(false) {
                if user_reaction.peek().is_some() {
                    user_reaction.set(None);
                }
            } else if mapped_emoji.is_some() && *user_reaction.peek() != mapped_emoji {
                user_reaction.set(mapped_emoji);
            }
        } else if !*has_precomputed_data.peek() {
            enqueue_interaction_fetch(&event_id_for_fetch);
        }
    }));
    let event_id_handler = event_id.clone();
    let event_author_handler = event_author.clone();
    let toggle_like = use_callback(move |_: ()| {
        if !*HAS_SIGNER.read() {
            state.set(ReactionState::Error("No signer available".to_string()));
            return;
        }
        if matches!(*state.peek(), ReactionState::Pending) {
            return;
        }
        let was_liked = *is_liked.peek();
        let prev_count = *like_count.peek();
        let prev_reaction = user_reaction.peek().clone();
        let next_liked = !was_liked;
        let next_count = if was_liked {
            prev_count.saturating_sub(1)
        } else {
            prev_count.saturating_add(1)
        };
        let next_reaction = if was_liked {
            None
        } else {
            Some(ReactionEmoji::Like)
        };
        state.set(ReactionState::Pending);
        is_liked.set(next_liked);
        like_count.set(next_count);
        user_reaction.set(next_reaction.clone());
        let (next_r_str, next_r_url) = emoji_to_registry_fields(next_reaction.as_ref());
        update_global_user_reaction(
            &event_id_handler,
            next_liked,
            next_count,
            next_r_str,
            next_r_url,
        );
        let event_id_clone = event_id_handler.clone();
        let event_author_clone = event_author_handler.clone();
        crate::platform::spawn::spawn_forever_catch_unwind("reaction_toggle_like", async move {
            // NIP-25: unlike via NIP-09 `kind:5` deletion of the prior reaction
            // rather than publishing `"-"` (which is a dislike reaction).
            let op_result: Result<String, String> = if was_liked {
                delete_reaction_for_target_tracked(event_id_clone.clone())
                    .await
                    .map(|opt| opt.map(|r| r.event_id).unwrap_or_default())
            } else {
                publish_reaction_tracked(
                    event_id_clone.clone(),
                    event_author_clone,
                    "+".to_string(),
                    None,
                )
                .await
                .map(|r| r.event_id)
            };
            match op_result {
                Ok(result_id) => {
                    log::info!(
                        "{} event {}, event ID: {}",
                        if was_liked { "Unliked (NIP-09)" } else { "Liked" },
                        event_id_clone,
                        result_id,
                    );
                    invalidate_interaction_counts(&event_id_clone);
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Success;
                    }
                    crate::platform::timer::sleep_ms(500).await;
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Idle;
                    }
                }
                Err(e) => {
                    log::error!(
                        "Failed to {} event: {}",
                        if was_liked { "unlike" } else { "like" },
                        e
                    );
                    let (prev_r_str, prev_r_url) =
                        emoji_to_registry_fields(prev_reaction.as_ref());
                    update_global_user_reaction(
                        &event_id_clone,
                        was_liked,
                        prev_count,
                        prev_r_str,
                        prev_r_url,
                    );
                    if let Ok(mut s) = is_liked.try_write() {
                        *s = was_liked;
                    }
                    if let Ok(mut s) = like_count.try_write() {
                        *s = prev_count;
                    }
                    if let Ok(mut s) = user_reaction.try_write() {
                        *s = prev_reaction.clone();
                    }
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Error(format!(
                            "Failed to {}: {}",
                            if was_liked { "unlike" } else { "like" },
                            e,
                        ));
                    }
                }
            }
        });
    });
    let event_id_react = event_id.clone();
    let event_author_react = event_author.clone();
    let react_with = use_callback(move |emoji: ReactionEmoji| {
        if !*HAS_SIGNER.read() {
            state.set(ReactionState::Error("No signer available".to_string()));
            return;
        }
        if matches!(*state.peek(), ReactionState::Pending) {
            return;
        }
        let prev_liked = *is_liked.peek();
        let prev_count = *like_count.peek();
        let prev_reaction = user_reaction.peek().clone();
        let content = emoji.content();
        let emoji_tag = emoji.emoji_tag();
        let is_positive = !matches!(emoji, ReactionEmoji::Unlike);
        state.set(ReactionState::Pending);
        let (next_liked, next_count, next_reaction) = if is_positive && !prev_liked {
            (true, prev_count.saturating_add(1), Some(emoji.clone()))
        } else if is_positive && prev_liked {
            (true, prev_count, Some(emoji.clone()))
        } else if prev_liked {
            (false, prev_count.saturating_sub(1), Some(emoji.clone()))
        } else {
            (false, prev_count, Some(emoji.clone()))
        };
        is_liked.set(next_liked);
        like_count.set(next_count);
        user_reaction.set(next_reaction.clone());
        let (next_r_str, next_r_url) = emoji_to_registry_fields(next_reaction.as_ref());
        update_global_user_reaction(
            &event_id_react,
            next_liked,
            next_count,
            next_r_str,
            next_r_url,
        );
        let event_id_clone = event_id_react.clone();
        let event_author_clone = event_author_react.clone();
        crate::platform::spawn::spawn_forever_catch_unwind("reaction_react_with", async move {
            match publish_reaction_tracked(
                event_id_clone.clone(),
                event_author_clone,
                content.clone(),
                emoji_tag,
            )
            .await
            {
                Ok(result) => {
                    log::info!(
                        "Reacted to event {} with '{}', reaction ID: {}",
                        event_id_clone,
                        content,
                        result.event_id,
                    );
                    invalidate_interaction_counts(&event_id_clone);
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Success;
                    }
                    crate::platform::timer::sleep_ms(500).await;
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Idle;
                    }
                }
                Err(e) => {
                    log::error!("Failed to react with '{}': {}", content, e);
                    let (prev_r_str, prev_r_url) =
                        emoji_to_registry_fields(prev_reaction.as_ref());
                    update_global_user_reaction(
                        &event_id_clone,
                        prev_liked,
                        prev_count,
                        prev_r_str,
                        prev_r_url,
                    );
                    if let Ok(mut s) = is_liked.try_write() {
                        *s = prev_liked;
                    }
                    if let Ok(mut s) = like_count.try_write() {
                        *s = prev_count;
                    }
                    if let Ok(mut s) = user_reaction.try_write() {
                        *s = prev_reaction.clone();
                    }
                    if let Ok(mut s) = state.try_write() {
                        *s = ReactionState::Error(format!("Failed to react: {}", e));
                    }
                }
            }
        });
    });
    UseReaction {
        is_liked,
        like_count,
        state,
        user_reaction,
        toggle_like,
        react_with,
    }
}
/// Format a count for display (e.g., "500+" for large numbers)
pub fn format_count(count: usize) -> String {
    if count > MAX_REACTIONS_FETCH {
        format!("{}+", MAX_REACTIONS_FETCH)
    } else if count > 0 {
        count.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{ReactionEmoji, ReactionSnapshot, ReactionState};

    fn sample() -> ReactionSnapshot {
        ReactionSnapshot {
            is_liked: true,
            like_count: 2,
            state: ReactionState::Idle,
            user_reaction: Some(ReactionEmoji::Like),
        }
    }

    /// Props comparison is by value: identical signal contents are equal,
    /// and any single differing field makes them differ — no signal reads
    /// (and no runtime) involved.
    #[test]
    fn reaction_snapshot_compares_by_value() {
        assert_eq!(sample(), sample());

        let mut changed = sample();
        changed.like_count += 1;
        assert_ne!(sample(), changed);

        let mut changed = sample();
        changed.is_liked = false;
        assert_ne!(sample(), changed);

        let mut changed = sample();
        changed.state = ReactionState::Pending;
        assert_ne!(sample(), changed);

        let mut changed = sample();
        changed.user_reaction = None;
        assert_ne!(sample(), changed);
        let mut changed = sample();
        changed.user_reaction = Some(ReactionEmoji::Standard("👍".to_string()));
        assert_ne!(sample(), changed);
    }
}
