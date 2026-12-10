use crate::components::{ClientInitializing, PollCard};
use crate::hooks::use_infinite_scroll_with_generation;
use crate::services::aggregation::{
    fetch_interaction_counts_batch, stream_interaction_counts, InteractionCounts,
    InteractionStreamHandle,
};
use crate::stores::nostr_client::stream_events_immediate;
use crate::stores::{auth_store, nostr_client};
use crate::utils::debounced_collector::DebouncedCollector;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp};

use std::collections::{HashMap, HashSet};
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;

const PAGE_SIZE: usize = 50;

#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedType {
    Following,
    Global,
}
impl FeedType {
    fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}
#[component]
pub fn Polls() -> Element {
    let mut events = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut refresh_trigger = use_signal(|| 0);
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut last_event_id = use_signal(|| None::<nostr::event::EventId>);
    let mut interaction_counts = use_signal(HashMap::<String, InteractionCounts>::new);
    let mut interaction_stream_handles: Signal<Vec<InteractionStreamHandle>> = use_signal(Vec::new);
    let mut all_streamed_ids = use_signal(HashSet::<EventId>::new);
    let request_id = use_stale_guard();
    let feed_reset_generation = use_stale_guard();
    use_effect(move || {
        let _ = refresh_trigger.read();
        let current_feed_type = *feed_type.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        // Signer + relay readiness gate (canonical pattern, ref
        // routes/dms.rs): without it the stream below fires before the
        // NIP-65 relays land and targets DEFAULT relays, yielding
        // incomplete Following feeds. Tracked reads re-run this effect
        // when the flags flip.
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        loading.set(true);
        error.set(None);
        events.set(Vec::new());
        // Unmounts the sentinel (error/empty/loading branches render): also
        // covers recovery from the error branch via "Try Again". Re-attach the
        // infinite-scroll observer to the node that mounts with fresh data.
        feed_reset_generation.bump();
        oldest_timestamp.set(None);
        last_event_id.set(None);
        has_more.set(true);
        // Clean up previous interaction streams explicitly before assigning new ones
        let old_handles = std::mem::take(&mut *interaction_stream_handles.write());
        interaction_counts.set(HashMap::new());
        all_streamed_ids.set(HashSet::new());
        // Increment request_id for stale detection
        request_id.bump();
        let current_id = request_id.current();
        spawn(async move {
            // Unsubscribe old handles at the start of the async context
            for handle in old_handles {
                handle.unsubscribe().await;
            }
            // Build the filter based on feed type
            let filter = match current_feed_type {
                FeedType::Following => {
                    let pubkey_str = match auth_store::get_pubkey() {
                        Some(pk) => pk,
                        None => {
                            error.set(Some(
                                "Not authenticated. Please sign in to view your following feed."
                                    .to_string(),
                            ));
                            loading.set(false);
                            return;
                        }
                    };
                    let contacts = match nostr_client::fetch_contacts(pubkey_str).await {
                        Ok(c) => c,
                        Err(e) => {
                            error.set(Some(e));
                            loading.set(false);
                            return;
                        }
                    };
                    let authors: Vec<PublicKey> = contacts
                        .iter()
                        .filter_map(|c| PublicKey::parse(c).ok())
                        .collect();
                    if authors.is_empty() {
                        loading.set(false);
                        return;
                    }
                    Filter::new()
                        .kind(Kind::Poll)
                        .authors(authors)
                        .limit(PAGE_SIZE)
                }
                FeedType::Global => Filter::new().kind(Kind::Poll).limit(PAGE_SIZE),
            };
            // Stream events for fast time-to-first-post
            let mut seen_ids = HashSet::new();
            let collector = DebouncedCollector::<Event>::new(50);
            let result = stream_events_immediate(filter, Duration::from_secs(10), |event| {
                if request_id.current() != current_id {
                    return;
                }
                if seen_ids.insert(event.id) {
                    collector.extend([event], {
                        let mut events = events;
                        move |batch| {
                            if request_id.current() != current_id {
                                return;
                            }
                            let mut current = events.peek().clone();
                            current.extend(batch);
                            current.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                            events.set(current);
                        }
                    });
                }
            })
            .await;
            // Flush tail items buffered after the last debounce window.
            if request_id.current() == current_id {
                let tail = collector.drain();
                if !tail.is_empty() {
                    let mut current = events.peek().clone();
                    current.extend(tail);
                    current.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                    events.set(current);
                }
            }
            if request_id.current() != current_id {
                loading.set(false);
                return;
            }
            match result {
                Ok(count) => {
                    if *feed_type.read() != current_feed_type {
                        loading.set(false);
                        return;
                    }
                    // Update pagination state (list is already sorted by the debounced flushes)
                    let current_events = events.read();
                    if let Some(last_event) = current_events.last() {
                        oldest_timestamp.set(Some(last_event.created_at.as_secs()));
                        last_event_id.set(Some(last_event.id));
                    }
                    // May show "load more" even when exhausted due to timeout, but better than hiding available content
                    has_more.set(count >= PAGE_SIZE);
                    // Fetch interaction counts
                    let event_ids: Vec<EventId> = current_events.iter().map(|e| e.id).collect();
                    drop(current_events);
                    all_streamed_ids.set(event_ids.iter().copied().collect());
                    if !event_ids.is_empty() {
                        match fetch_interaction_counts_batch(
                            event_ids.clone(),
                            Duration::from_secs(5),
                        )
                        .await
                        {
                            Ok(counts) => {
                                if request_id.current() != current_id {
                                    loading.set(false);
                                    return;
                                }
                                interaction_counts.set(counts);
                            }
                            Err(e) => {
                                log::warn!("Failed to fetch interaction counts: {e}");
                            }
                        }
                        if request_id.current() != current_id {
                            loading.set(false);
                            return;
                        }
                        match stream_interaction_counts(event_ids, interaction_counts, Some(600))
                            .await
                        {
                            Ok(handle) => {
                                if request_id.current() == current_id
                                    && *feed_type.read() == current_feed_type
                                {
                                    interaction_stream_handles
                                        .with_mut(|handles| handles.push(handle));
                                } else {
                                    handle.unsubscribe().await;
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to start interaction stream for polls: {}", e);
                            }
                        }
                    }
                    loading.set(false);
                }
                Err(e) => {
                    if *feed_type.read() != current_feed_type {
                        loading.set(false);
                        return;
                    }
                    error.set(Some(format!("Failed to fetch polls: {}", e)));
                    loading.set(false);
                }
            }
        });
    });
    // The interaction streams outlive a reload — the effect above retires
    // the previous ones — but not the page.
    use_drop(move || {
        let handles = std::mem::take(&mut *interaction_stream_handles.write());
        crate::platform::spawn::spawn_forever_catch_unwind("polls_unmount", async move {
            for handle in handles {
                handle.unsubscribe().await;
            }
        });
    });

    let load_more = move || {
        if *loading.read() || !*has_more.read() {
            return;
        }
        // Cached events can paint before user relays are applied — don't
        // paginate against DEFAULT relays in that window (the load effect's
        // gate re-fires the full network load once ready).
        if *nostr_client::HAS_SIGNER.peek() && !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let until = *oldest_timestamp.read();
        let last_id = *last_event_id.read();
        let current_feed_type = *feed_type.read();
        loading.set(true);
        let rid = request_id.current();
        spawn(async move {
            let result = match current_feed_type {
                FeedType::Following => load_following_polls(until, last_id).await,
                FeedType::Global => load_global_polls(until, last_id).await,
            };
            match result {
                Ok(new_events) => {
                    if request_id.current() != rid {
                        loading.set(false);
                        return;
                    }
                    if *feed_type.read() != current_feed_type {
                        loading.set(false);
                        return;
                    }
                    let raw_count = new_events.len();
                    let existing_ids: std::collections::HashSet<_> = {
                        let current = events.read();
                        current.iter().map(|e| e.id).collect()
                    };
                    let unique_new: Vec<_> = new_events
                        .into_iter()
                        .filter(|e| !existing_ids.contains(&e.id))
                        .collect();
                    if unique_new.is_empty() {
                        loading.set(false);
                        has_more.set(false);
                        return;
                    }
                    if let Some(last_event) = unique_new.last() {
                        oldest_timestamp.set(Some(last_event.created_at.as_secs()));
                        last_event_id.set(Some(last_event.id));
                    }
                    has_more.set(raw_count >= PAGE_SIZE);
                    let new_event_ids: Vec<EventId> = unique_new.iter().map(|e| e.id).collect();
                    events.with_mut(|current| {
                        current.extend(unique_new);
                    });
                    // Fetch interaction counts for new page and extend streaming
                    if !new_event_ids.is_empty() {
                        if let Ok(counts) = fetch_interaction_counts_batch(
                            new_event_ids.clone(),
                            Duration::from_secs(5),
                        )
                        .await
                        {
                            if request_id.current() != rid {
                                loading.set(false);
                                return;
                            }
                            interaction_counts.with_mut(|existing| {
                                existing.extend(counts);
                            });
                        } else {
                            log::warn!(
                                "Failed to fetch interaction counts for load_more (rid={}, events={})",
                                rid,
                                new_event_ids.len()
                            );
                        }
                        if request_id.current() != rid {
                            loading.set(false);
                            return;
                        }
                        // Only stream interactions for newly added poll IDs (keep existing streams running)
                        let truly_new_ids: Vec<EventId> = new_event_ids
                            .into_iter()
                            .filter(|id| !all_streamed_ids.peek().contains(id))
                            .collect();
                        all_streamed_ids.with_mut(|ids| {
                            ids.extend(truly_new_ids.iter().copied());
                        });
                        if !truly_new_ids.is_empty() {
                            match stream_interaction_counts(
                                truly_new_ids,
                                interaction_counts,
                                Some(600),
                            )
                            .await
                            {
                                Ok(handle) => {
                                    if request_id.current() == rid
                                        && *feed_type.read() == current_feed_type
                                    {
                                        interaction_stream_handles
                                            .with_mut(|handles| handles.push(handle));
                                    } else {
                                        handle.unsubscribe().await;
                                    }
                                }
                                Err(e) => {
                                    log::error!(
                                        "Failed to start interaction stream for new polls: {}",
                                        e
                                    );
                                }
                            }
                        }
                    }
                    loading.set(false);
                }
                Err(e) => {
                    if *feed_type.read() != current_feed_type {
                        loading.set(false);
                        return;
                    }
                    log::error!("Failed to load more polls: {}", e);
                    loading.set(false);
                }
            }
        });
    };
    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading, feed_reset_generation);
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div { class: "relative",
                        button {
                            class: "text-xl font-bold flex items-center gap-2 p-2 hover:bg-accent rounded-lg transition",
                            onclick: move |_| {
                                let current = *show_dropdown.read();
                                show_dropdown.set(!current);
                            },
                            "📊 {feed_type.read().label()}"
                            span { class: "text-sm", "▼" }
                        }
                        if *show_dropdown.read() {
                            div {
                                class: "fixed inset-0 z-40",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_dropdown.set(false);
                                },
                            }
                            div { class: "absolute top-full left-0 mt-1 bg-card border border-border rounded-lg shadow-lg overflow-hidden z-40 min-w-[150px]",
                                button {
                                    class: "w-full px-4 py-2 text-left hover:bg-accent transition",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Following);
                                        show_dropdown.set(false);
                                        refresh_trigger.with_mut(|v| *v += 1);
                                    },
                                    "Following"
                                }
                                button {
                                    class: "w-full px-4 py-2 text-left hover:bg-accent transition",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Global);
                                        show_dropdown.set(false);
                                        refresh_trigger.with_mut(|v| *v += 1);
                                    },
                                    "Global"
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            class: "px-4 py-2 text-sm rounded-lg hover:bg-accent transition",
                            onclick: move |_| {
                                refresh_trigger.with_mut(|v| *v += 1);
                            },
                            "↻ Refresh"
                        }
                        Link {
                            to: crate::routes::Route::PollNew {},
                            class: "px-4 py-2 text-sm rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition font-medium",
                            "Create Poll"
                        }
                    }
                }
            }
            div { class: "max-w-2xl mx-auto",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*nostr_client::HAS_SIGNER.read()
                        && !*crate::stores::relay::USER_RELAYS_APPLIED.read())
                {
                    ClientInitializing {}
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "text-center py-12 px-4",
                        div { class: "text-6xl mb-4", "⚠️" }
                        h3 { class: "text-xl font-semibold mb-2", "Error" }
                        p { class: "text-muted-foreground", "{err}" }
                        button {
                            class: "mt-4 px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            onclick: move |_| {
                                refresh_trigger.with_mut(|v| *v += 1);
                            },
                            "Try Again"
                        }
                    }
                } else if events.read().is_empty() && !*loading.read() {
                    div { class: "text-center py-12 px-4",
                        div { class: "text-6xl mb-4", "📊" }
                        h3 { class: "text-xl font-semibold mb-2", "No polls yet" }
                        p { class: "text-muted-foreground",
                            if *feed_type.read() == FeedType::Following {
                                "Polls from people you follow will appear here"
                            } else {
                                "Polls from everyone will appear here"
                            }
                        }
                        Link {
                            to: crate::routes::Route::PollNew {},
                            class: "inline-block mt-4 px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            "Create a Poll"
                        }
                    }
                } else {
                    div { class: "divide-y divide-border",
                        for event in events.read().iter() {
                            PollCard {
                            key: "{event.id}",
                            event: event.clone(),
                            precomputed_counts: interaction_counts.read().get(&event.id.to_hex()).cloned(),
                        }
                        }
                    }
                    div { id: "{sentinel_id}", class: "p-8 flex justify-center",
                        if *loading.read() {
                            div { class: "flex items-center gap-3 text-muted-foreground",
                                span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more..."
                            }
                        } else if !*has_more.read() {
                            p { class: "text-muted-foreground text-sm", "No more polls to load" }
                        }
                    }
                }
            }
        }
    }
}
/// Load polls from followed users
async fn load_following_polls(
    until: Option<u64>,
    _last_event_id: Option<nostr::event::EventId>,
) -> Result<Vec<Event>, String> {
    let pubkey_str = auth_store::get_pubkey()
        .ok_or("Not authenticated. Please sign in to view your following feed.")?;
    let contacts = nostr_client::fetch_contacts(pubkey_str).await?;
    let authors: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if authors.is_empty() {
        return Ok(Vec::new());
    }
    let mut filter = Filter::new()
        .kind(Kind::Poll)
        .authors(authors)
        .limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch polls: {}", e))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(event_vec)
}
/// Load polls from everyone (global feed)
async fn load_global_polls(
    until: Option<u64>,
    _last_event_id: Option<nostr::event::EventId>,
) -> Result<Vec<Event>, String> {
    let mut filter = Filter::new().kind(Kind::Poll).limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch polls: {}", e))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(event_vec)
}
