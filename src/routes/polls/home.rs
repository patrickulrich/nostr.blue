use crate::components::icons::{AlertTriangleIcon, PollIcon, RefreshIcon, ZapIcon};
use crate::components::{
    ClientInitializing, FeedTypeDropdown, FeedTypeOption, LoadMoreNotice, NewItemsNotice, PollCard,
    PublishQueueIndicator, WotTogglePill, ZapPollCard,
};
use crate::hooks::{use_new_feed_items, use_paginated_feed, LiveSubscriptionFilter, Paint};
use crate::routes::polls::poll_feed::{self, FeedType, PollFeedParams, PollFeedSide, PollTab};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::services::aggregation::{
    fetch_interaction_counts_batch, fetch_interaction_counts_batch_without_zaps,
    fetch_zap_poll_votes_batch, stream_interaction_counts,
    stream_interaction_counts_without_zaps, InteractionCounts, InteractionStreamHandle,
    ZapPollVoteReport,
};
use crate::stores::social::wot_store;
use crate::utils::nips::zap_poll::KIND_ZAP_POLL;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollFormatFilter {
    All,
    Standard,
    ZapPolls,
}

#[component]
pub fn Polls() -> Element {
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut tab = use_signal(|| PollTab::Open);
    let mut format_filter = use_signal(|| PollFormatFilter::All);
    let mut wot_only = use_signal(|| false);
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

    // Effect 2: once a page settles, fetch counts and batch-fetch verified tallies.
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

        let generation = list_gen.current();

        if !nip88_ids.is_empty() {
            all_streamed_ids.with_mut(|set| set.extend(nip88_ids.iter().copied()));
            spawn(async move {
                match fetch_interaction_counts_batch(nip88_ids.clone(), Duration::from_secs(5))
                    .await
                {
                    Ok(counts) => {
                        if list_gen.is_stale(generation) {
                            return;
                        }
                        interaction_counts.with_mut(|existing| existing.extend(counts));
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch interaction counts for polls: {e}");
                    }
                }
                if list_gen.is_stale(generation) {
                    return;
                }
                match stream_interaction_counts(nip88_ids, interaction_counts, Some(600)).await {
                    Ok(handle) => {
                        if list_gen.is_stale(generation) {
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
                        if list_gen.is_stale(generation) {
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
                if list_gen.is_stale(generation) {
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
                        if list_gen.is_stale(generation) {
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
                        if list_gen.is_stale(generation) {
                            return;
                        }
                        zap_poll_tally_error.set(false);
                        zap_poll_tallies.with_mut(|existing| existing.extend(reports));
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch zap poll tallies: {e}");
                        if !list_gen.is_stale(generation) {
                            zap_poll_tally_error.set(true);
                        }
                    }
                }
            });
        }
    });

    use_drop(move || {
        let handles = std::mem::take(&mut *interaction_stream_handles.write());
        crate::platform::spawn::spawn_forever_catch_unwind("polls_unmount", async move {
            for handle in handles {
                handle.unsubscribe().await;
            }
        });
    });

    let active_tab = *tab.read();
    let cur_feed_type = *feed_type.read();
    let is_global = cur_feed_type == FeedType::Global;
    let cur_format = *format_filter.read();
    let apply_wot = is_global && *wot_only.read() && wot_store::is_wot_active();
    let sentinel_id = feed.sentinel_id.clone();

    let polls_list_id = use_hook(|| format!("nb-polls-list-{}", uuid::Uuid::new_v4()));
    let raw_snapshot = feed.items.read().clone();
    let zap_kind = Kind::Custom(KIND_ZAP_POLL);
    let filtered_snapshot: Vec<Event> = raw_snapshot
        .iter()
        .filter(|ev| {
            match cur_format {
                PollFormatFilter::All => {}
                PollFormatFilter::Standard if ev.kind == zap_kind => return false,
                PollFormatFilter::ZapPolls if ev.kind != zap_kind => return false,
                _ => {}
            }
            !apply_wot || wot_store::is_known_or_trusted(&ev.pubkey.to_hex())
        })
        .cloned()
        .collect();
    let polls_head_key = filtered_snapshot.first().map(|e| e.id.to_hex());
    let polls_window = crate::hooks::use_windowed_list_scoped(
        filtered_snapshot.len(),
        polls_head_key,
        Some(polls_list_id.clone()),
        crate::hooks::WindowConfig::FEED,
    );
    let visible_polls = &filtered_snapshot[polls_window.range()];
    let is_refreshing = *feed.loading.read();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header (zero redundant page-level + button)
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        FeedTypeDropdown {
                            selected: cur_feed_type,
                            options: vec![
                                FeedTypeOption::with_description(
                                    FeedType::Following,
                                    FeedType::Following.label(),
                                    "Polls from accounts you follow",
                                ),
                                FeedTypeOption::with_description(
                                    FeedType::Global,
                                    FeedType::Global.label(),
                                    "Public polls across Nostr",
                                ),
                            ],
                            on_select: move |next: FeedType| feed_type.set(next),
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if is_global {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                            aria_label: "Refresh polls",
                            title: "Refresh polls",
                            disabled: is_refreshing,
                            onclick: move |_| feed.refresh.call(()),
                            RefreshIcon {
                                class: if is_refreshing {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                // Open / Closed underline tabs
                div {
                    role: "tablist",
                    aria_label: "Poll status",
                    class: "px-2 flex border-t border-border/50",
                    button {
                        r#type: "button",
                        role: "tab",
                        aria_selected: if active_tab == PollTab::Open { "true" } else { "false" },
                        tabindex: if active_tab == PollTab::Open { "0" } else { "-1" },
                        class: if active_tab == PollTab::Open {
                            "flex-1 py-2.5 text-sm font-semibold text-foreground border-b-2 border-blue-500 transition cursor-pointer"
                        } else {
                            "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition cursor-pointer"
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
                            "flex-1 py-2.5 text-sm font-semibold text-foreground border-b-2 border-blue-500 transition cursor-pointer"
                        } else {
                            "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition cursor-pointer"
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

                // Format filter pills (All · Standard · Zap Polls)
                div { class: "px-4 py-2 border-t border-border/50 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    for (fmt, label) in [
                        (PollFormatFilter::All, "All"),
                        (PollFormatFilter::Standard, "Standard"),
                        (PollFormatFilter::ZapPolls, "Zap Polls"),
                    ] {
                        {
                            let active = cur_format == fmt;
                            rsx! {
                                button {
                                    key: "fmt-{label}",
                                    r#type: "button",
                                    class: if active {
                                        "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-500 whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| format_filter.set(fmt),
                                    if fmt == PollFormatFilter::ZapPolls {
                                        ZapIcon { class: "w-3 h-3 text-amber-500".to_string(), filled: active }
                                    }
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }

            div {
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "poll",
                    plural: "polls",
                    sticky_top_class: None,
                    on_show: move |_| new_items.show.call(()),
                }
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else if raw_snapshot.is_empty()
                    && (*feed.loading.read()
                        || (!*feed.settled.read() && feed.error.read().is_none()))
                {
                    div { class: "divide-y divide-border",
                        for i in 0..3 {
                            div { key: "pskel-{i}", class: "p-4 space-y-3 animate-pulse",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-9 h-9 rounded-full bg-muted" }
                                    div { class: "h-4 w-32 bg-muted rounded" }
                                }
                                div { class: "h-4 w-3/4 bg-muted rounded" }
                                div { class: "h-10 w-full bg-muted rounded-xl" }
                                div { class: "h-10 w-full bg-muted rounded-xl" }
                            }
                        }
                    }
                } else if let Some(err) = feed.error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-base font-semibold", "Could not load polls" }
                        p { class: "text-sm text-muted-foreground max-w-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-5 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                            onclick: move |_| feed.refresh.call(()),
                            "Try Again"
                        }
                    }
                } else if filtered_snapshot.is_empty() && !*feed.loading.read() {
                    if !raw_snapshot.is_empty() && (apply_wot || cur_format != PollFormatFilter::All) {
                        div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                PollIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold",
                                if apply_wot {
                                    "No polls from your Web of Trust on this page"
                                } else {
                                    "No matching polls on this page"
                                }
                            }
                            p { class: "text-sm text-muted-foreground max-w-sm",
                                "Try relaxing your filter or loading older polls."
                            }
                            div { class: "flex items-center gap-2",
                                if apply_wot {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                        onclick: move |_| wot_only.set(false),
                                        "Show all polls"
                                    }
                                }
                                if cur_format != PollFormatFilter::All {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                        onclick: move |_| format_filter.set(PollFormatFilter::All),
                                        "All Formats"
                                    }
                                }
                            }
                        }
                    } else if *feed.has_more.read() {
                        div { class: "text-center py-12 px-4 space-y-4",
                            p { class: "text-muted-foreground text-sm",
                                "No polls in recent results"
                            }
                            if feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| feed.retry_load_more.call(()),
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "px-5 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition disabled:opacity-50 cursor-pointer",
                                    disabled: *feed.loading_more.read(),
                                    onclick: move |_| feed.load_more.call(()),
                                    if *feed.loading_more.read() {
                                        "Loading older polls..."
                                    } else {
                                        "Load older polls"
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                PollIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold",
                                if active_tab == PollTab::Closed {
                                    "No closed polls yet"
                                } else {
                                    "No open polls yet"
                                }
                            }
                            p { class: "text-sm text-muted-foreground max-w-sm",
                                if cur_feed_type == FeedType::Following {
                                    "Polls from people you follow will appear here."
                                } else {
                                    "Public NIP-88 polls and Zap Polls across Nostr will appear here."
                                }
                            }
                            Link {
                                to: crate::routes::Route::PollNew {},
                                class: "px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition",
                                "Create a Poll"
                            }
                        }
                    }
                } else {
                    div { id: "{polls_list_id}", class: "divide-y divide-border",
                        if polls_window.top_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {polls_window.top_spacer_px:.0}px;",
                            }
                        }
                        for (offset, event) in visible_polls.iter().enumerate() {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{polls_window.start + offset}",
                                if event.kind == zap_kind {
                                    ZapPollCard {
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
                                        show_wot_cue: is_global,
                                        show_report_banner: is_global,
                                    }
                                } else {
                                    PollCard {
                                        event: event.clone(),
                                        precomputed_counts: interaction_counts
                                            .read()
                                            .get(&event.id.to_hex())
                                            .cloned(),
                                        show_wot_cue: is_global,
                                        show_report_banner: is_global,
                                    }
                                }
                            }
                        }
                        if polls_window.bottom_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {polls_window.bottom_spacer_px:.0}px;",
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
                                div { class: "flex items-center gap-3 text-muted-foreground text-sm",
                                    span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                    "Loading more..."
                                }
                            }
                        }
                    } else {
                        div { class: "p-8 flex justify-center",
                            p { class: "text-muted-foreground text-xs", "No more polls to load" }
                        }
                    }
                }
            }
        }
    }
}
