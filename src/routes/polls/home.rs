use crate::components::{ClientInitializing, LoadMoreNotice, NewItemsNotice, PollCard, ZapPollCard};
use crate::hooks::{use_new_feed_items, use_paginated_feed, LiveSubscriptionFilter, Paint};
use crate::routes::polls::poll_feed::{self, FeedType, PollFeedParams, PollFeedSide, PollTab};
use crate::services::aggregation::{
    fetch_interaction_counts_batch, fetch_interaction_counts_batch_without_zaps,
    fetch_zap_poll_votes_batch, stream_interaction_counts,
    stream_interaction_counts_without_zaps, InteractionCounts, InteractionStreamHandle,
    ZapPollVoteReport,
};
use crate::utils::nips::zap_poll::KIND_ZAP_POLL;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[component]
pub fn Polls() -> Element {
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut tab = use_signal(|| PollTab::Open);
    let mut show_dropdown = use_signal(|| false);
    let followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);
    let side = PollFeedSide { followed };

    let params = PollFeedParams {
        feed_type: *feed_type.read(),
        tab: *tab.read(),
    };
    let feed = use_paginated_feed(
        params,
        || true,
        move |params: PollFeedParams, until: Option<u64>, paint: Paint<Event>| async move {
            poll_feed::page(params, until, paint, side).await
        },
        poll_feed::feed_key,
    );

    let live_filter = match *feed_type.read() {
        FeedType::Following => match side.followed.read().as_ref() {
            Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                base: Filter::new().kinds(poll_feed::poll_kinds()),
                authors: authors.clone(),
            }),
            _ => None,
        },
        FeedType::Global => Some(LiveSubscriptionFilter::Global(
            Filter::new().kinds(poll_feed::poll_kinds()),
        )),
    };
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        (*feed_type.read(), *tab.read()),
        poll_feed::feed_key,
        move |event: &Event| {
            if !poll_feed::keep(event, *tab.peek(), crate::platform::timestamp::now_secs()) {
                return false;
            }
            if *feed_type.peek() == FeedType::Following {
                side.followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey))
            } else {
                true
            }
        },
    );

    let mut interaction_counts = use_signal(HashMap::<String, InteractionCounts>::new);
    let mut interaction_stream_handles: Signal<Vec<InteractionStreamHandle>> = use_signal(Vec::new);
    let mut all_streamed_ids = use_signal(HashSet::<EventId>::new);
    let mut zap_poll_tallies = use_signal(HashMap::<EventId, ZapPollVoteReport>::new);
    let mut all_tallied_ids = use_signal(HashSet::<EventId>::new);
    let mut zap_poll_tally_error = use_signal(|| false);
    let list_gen = feed.list_generation;

    // Effect 1: tear down old interaction streams and clear counts/tallies when the list resets.
    use_effect(move || {
        let _ = list_gen.track();
        let old_handles = std::mem::take(&mut *interaction_stream_handles.write());
        interaction_counts.set(HashMap::new());
        all_streamed_ids.set(HashSet::new());
        zap_poll_tallies.set(HashMap::new());
        all_tallied_ids.set(HashSet::new());
        zap_poll_tally_error.set(false);
        if !old_handles.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "polls_rearm_cleanup",
                async move {
                    for handle in old_handles {
                        handle.unsubscribe().await;
                    }
                },
            );
        }
    });

    // Effect 2: once a page settles, fetch counts (excluding kind-9735 for zap
    // polls) and batch-fetch verified tallies for newly listed zap polls.
    use_effect(move || {
        let loading = *feed.loading.read();
        let loading_more = *feed.loading_more.read();
        let items = feed.items.read();
        if loading || loading_more || items.is_empty() {
            return;
        }
        let zap_poll_kind = Kind::Custom(KIND_ZAP_POLL);
        let mut nip88_ids: Vec<EventId> = Vec::new();
        let mut zap_poll_ids: Vec<EventId> = Vec::new();
        let mut zap_polls_to_tally: Vec<Event> = Vec::new();

        for event in items.iter() {
            if !all_streamed_ids.peek().contains(&event.id) {
                if event.kind == zap_poll_kind {
                    zap_poll_ids.push(event.id);
                } else {
                    nip88_ids.push(event.id);
                }
            }
            if event.kind == zap_poll_kind && !all_tallied_ids.peek().contains(&event.id) {
                zap_polls_to_tally.push(event.clone());
            }
        }
        drop(items);

        let gen = list_gen.current();

        if !nip88_ids.is_empty() {
            all_streamed_ids.with_mut(|set| set.extend(nip88_ids.iter().copied()));
            spawn(async move {
                match fetch_interaction_counts_batch(nip88_ids.clone(), Duration::from_secs(5))
                    .await
                {
                    Ok(counts) => {
                        if list_gen.is_stale(gen) {
                            return;
                        }
                        interaction_counts.with_mut(|existing| existing.extend(counts));
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch interaction counts for polls: {e}");
                    }
                }
                if list_gen.is_stale(gen) {
                    return;
                }
                match stream_interaction_counts(nip88_ids, interaction_counts, Some(600)).await {
                    Ok(handle) => {
                        if list_gen.is_stale(gen) {
                            handle.unsubscribe().await;
                            return;
                        }
                        interaction_stream_handles.with_mut(|handles| handles.push(handle));
                    }
                    Err(e) => {
                        log::error!("Failed to start interaction stream for polls: {}", e);
                    }
                }
            });
        }

        if !zap_poll_ids.is_empty() {
            all_streamed_ids.with_mut(|set| set.extend(zap_poll_ids.iter().copied()));
            spawn(async move {
                match fetch_interaction_counts_batch_without_zaps(
                    zap_poll_ids.clone(),
                    Duration::from_secs(5),
                )
                .await
                {
                    Ok(counts) => {
                        if list_gen.is_stale(gen) {
                            return;
                        }
                        interaction_counts.with_mut(|existing| existing.extend(counts));
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to fetch non-zap interaction counts for zap polls: {e}"
                        );
                    }
                }
                if list_gen.is_stale(gen) {
                    return;
                }
                match stream_interaction_counts_without_zaps(
                    zap_poll_ids,
                    interaction_counts,
                    Some(600),
                )
                .await
                {
                    Ok(handle) => {
                        if list_gen.is_stale(gen) {
                            handle.unsubscribe().await;
                            return;
                        }
                        interaction_stream_handles.with_mut(|handles| handles.push(handle));
                    }
                    Err(e) => {
                        log::error!(
                            "Failed to start non-zap interaction stream for zap polls: {}",
                            e
                        );
                    }
                }
            });
        }

        if !zap_polls_to_tally.is_empty() {
            all_tallied_ids.with_mut(|set| set.extend(zap_polls_to_tally.iter().map(|e| e.id)));
            spawn(async move {
                match fetch_zap_poll_votes_batch(&zap_polls_to_tally, Duration::from_secs(10)).await
                {
                    Ok(reports) => {
                        if list_gen.is_stale(gen) {
                            return;
                        }
                        zap_poll_tally_error.set(false);
                        zap_poll_tallies.with_mut(|existing| existing.extend(reports));
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch zap poll tallies: {e}");
                        if !list_gen.is_stale(gen) {
                            zap_poll_tally_error.set(true);
                        }
                    }
                }
            });
        }
    });

    // The interaction streams outlive a reload — Effect 1 retires the previous
    // ones — but not the page.
    use_drop(move || {
        let handles = std::mem::take(&mut *interaction_stream_handles.write());
        crate::platform::spawn::spawn_forever_catch_unwind("polls_unmount", async move {
            for handle in handles {
                handle.unsubscribe().await;
            }
        });
    });

    let active_tab = *tab.read();
    let sentinel_id = feed.sentinel_id.clone();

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
                                    },
                                    "Following"
                                }
                                button {
                                    class: "w-full px-4 py-2 text-left hover:bg-accent transition",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Global);
                                        show_dropdown.set(false);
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
                                feed.refresh.call(());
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
                div {
                    role: "tablist",
                    aria_label: "Poll status",
                    class: "max-w-2xl mx-auto px-4 flex border-t border-border",
                    button {
                        r#type: "button",
                        role: "tab",
                        aria_selected: if active_tab == PollTab::Open { "true" } else { "false" },
                        tabindex: if active_tab == PollTab::Open { "0" } else { "-1" },
                        class: if active_tab == PollTab::Open {
                            "flex-1 py-2.5 text-sm font-medium text-primary border-b-2 border-primary transition"
                        } else {
                            "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition"
                        },
                        onclick: move |_| tab.set(PollTab::Open),
                        onkeydown: move |e: KeyboardEvent| {
                            if matches!(e.key(), Key::ArrowLeft | Key::ArrowRight) {
                                e.prevent_default();
                                tab.set(PollTab::Closed);
                            }
                        },
                        "Open"
                    }
                    button {
                        r#type: "button",
                        role: "tab",
                        aria_selected: if active_tab == PollTab::Closed { "true" } else { "false" },
                        tabindex: if active_tab == PollTab::Closed { "0" } else { "-1" },
                        class: if active_tab == PollTab::Closed {
                            "flex-1 py-2.5 text-sm font-medium text-primary border-b-2 border-primary transition"
                        } else {
                            "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition"
                        },
                        onclick: move |_| tab.set(PollTab::Closed),
                        onkeydown: move |e: KeyboardEvent| {
                            if matches!(e.key(), Key::ArrowLeft | Key::ArrowRight) {
                                e.prevent_default();
                                tab.set(PollTab::Open);
                            }
                        },
                        "Closed"
                    }
                }
            }
            div { class: "max-w-2xl mx-auto",
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "poll",
                    plural: "polls",
                    sticky_top_class: None,
                    on_show: move |_| new_items.show.call(()),
                }
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else if feed.items.read().is_empty()
                    && (*feed.loading.read()
                        || (!*feed.settled.read() && feed.error.read().is_none()))
                {
                    div { class: "divide-y divide-border",
                        for _ in 0..3 {
                            div { class: "p-4 space-y-3 animate-pulse",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-10 h-10 rounded-full bg-muted" }
                                    div { class: "h-4 w-32 bg-muted rounded" }
                                }
                                div { class: "h-4 w-3/4 bg-muted rounded" }
                                div { class: "h-10 w-full bg-muted rounded-lg" }
                                div { class: "h-10 w-full bg-muted rounded-lg" }
                            }
                        }
                    }
                } else if let Some(err) = feed.error.read().as_ref() {
                    div { class: "text-center py-12 px-4",
                        div { class: "text-6xl mb-4", "⚠️" }
                        h3 { class: "text-xl font-semibold mb-2", "Error" }
                        p { class: "text-muted-foreground", "{err}" }
                        button {
                            class: "mt-4 px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            onclick: move |_| {
                                feed.refresh.call(());
                            },
                            "Try Again"
                        }
                    }
                } else if feed.items.read().is_empty() && !*feed.loading.read() {
                    if *feed.has_more.read() {
                        div { class: "text-center py-12 px-4 space-y-4",
                            p { class: "text-muted-foreground",
                                "No polls in recent results"
                            }
                            if feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| feed.retry_load_more.call(()),
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50",
                                    disabled: *feed.loading_more.read(),
                                    onclick: move |_| feed.load_more.call(()),
                                    if *feed.loading_more.read() {
                                        "Loading older polls..."
                                    } else {
                                        "No polls in recent results — Load older polls"
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "text-center py-12 px-4",
                            div { class: "text-6xl mb-4", "📊" }
                            h3 { class: "text-xl font-semibold mb-2",
                                if active_tab == PollTab::Closed {
                                    "No closed polls yet"
                                } else {
                                    "No polls yet"
                                }
                            }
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
                    }
                } else {
                    div { class: "divide-y divide-border",
                        for event in feed.items.read().iter() {
                            if event.kind == Kind::Custom(KIND_ZAP_POLL) {
                                ZapPollCard {
                                    key: "{event.id}",
                                    event: event.clone(),
                                    precomputed_counts: interaction_counts
                                        .read()
                                        .get(&event.id.to_hex())
                                        .cloned(),
                                    precomputed_tally: zap_poll_tallies
                                        .read()
                                        .get(&event.id)
                                        .cloned(),
                                    managed_tally: true,
                                    managed_tally_failed: *zap_poll_tally_error.read(),
                                }
                            } else {
                                PollCard {
                                    key: "{event.id}",
                                    event: event.clone(),
                                    precomputed_counts: interaction_counts
                                        .read()
                                        .get(&event.id.to_hex())
                                        .cloned(),
                                }
                            }
                        }
                    }
                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    if *feed.has_more.read() {
                        div { id: "{sentinel_id}", class: "p-8 flex justify-center",
                            if *feed.loading_more.read() {
                                div { class: "flex items-center gap-3 text-muted-foreground",
                                    span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                    "Loading more..."
                                }
                            }
                        }
                    } else {
                        div { class: "p-8 flex justify-center",
                            p { class: "text-muted-foreground text-sm", "No more polls to load" }
                        }
                    }
                }
            }
        }
    }
}
