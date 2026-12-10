use crate::components::{ClientInitializing, MiniLiveStreamCard};
use crate::hooks::use_relay_subscription;
use crate::routes::video::live_discovery::{
    filter_live_streams_by_status, load_following_live_streams, load_global_live_streams,
    stream_matches_following, LiveStreamStatusFilter,
};
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, Timestamp};
use std::collections::HashSet;
use crate::hooks::use_stale_guard::use_stale_guard;

#[component]
pub fn VideosLive() -> Element {
    let mut following_streams = use_signal(Vec::<Event>::new);
    let mut loading_following = use_signal(|| false);
    let mut has_more_following = use_signal(|| true);
    let mut oldest_timestamp_following = use_signal(|| None::<u64>);
    let mut error_following = use_signal(|| None::<String>);
    let mut global_streams = use_signal(Vec::<Event>::new);
    let mut loading_global = use_signal(|| false);
    let mut has_more_global = use_signal(|| true);
    let mut oldest_timestamp_global = use_signal(|| None::<u64>);
    let mut error_global = use_signal(|| None::<String>);
    let mut status_filter = use_signal(|| LiveStreamStatusFilter::Live);
    let mut refresh_trigger = use_signal(|| 0);
    let request_id_following = use_stale_guard();
    let request_id_global = use_stale_guard();
    let mut last_loaded_following =
        use_signal(|| (0u32, LiveStreamStatusFilter::Live, 0usize));
    let mut last_loaded_global =
        use_signal(|| (0u32, LiveStreamStatusFilter::Live, 0usize));
    let mut followed_pubkeys_cache: Signal<Option<HashSet<String>>> = use_signal(|| None);
    use_effect(move || {
        let refresh = *refresh_trigger.read();
        let current_status = *status_filter.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        // Client-epoch subscription (round 4, Livelier fix): reading
        // NOSTR_CLIENT subscribes this effect to login/logout rebuilds, so
        // the page re-fetches on the NEW client instead of keeping results
        // from a fetch that raced the old (shutdown) pool — the swap kills
        // in-flight fetches silently (Ok(0), SDK inner.rs shutdown
        // handling). Same pattern as routes/music/artist.rs and the radio
        // fix (dbfbea85). The epoch (Arc ptr) keys the reload-suppression
        // dedup below; rebuild_client writes the signal before shutting the
        // old pool down, so this is never None mid-swap.
        let client_epoch = nostr_client::NOSTR_CLIENT
            .read()
            .as_ref()
            .map(|c| std::sync::Arc::as_ptr(c) as usize)
            .unwrap_or(0);
        if client_epoch == 0 {
            return;
        }
        // Relay readiness gate (canonical pattern, ref routes/dms.rs): must
        // run BEFORE the last_loaded_following dedup-set below so this
        // deferred re-run still counts as a fresh load.
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        let (last_refresh, last_status, last_client) = *last_loaded_following.peek();
        let has_data = !following_streams.peek().is_empty();
        let status_changed = current_status != last_status;
        let refresh_changed = refresh != last_refresh;
        let client_changed = client_epoch != last_client;
        if should_skip_reload(has_data, status_changed, refresh_changed, client_changed) {
            log::debug!("Skipping following streams re-load: data already present");
            return;
        }
        last_loaded_following.set((refresh, current_status, client_epoch));
        let current_id = request_id_following.bump();
        if !has_data {
            loading_following.set(true);
        }
        error_following.set(None);
        oldest_timestamp_following.set(None);
        has_more_following.set(true);
        spawn(async move {
            if request_id_following.current() != current_id {
                log::debug!("Discarding stale following streams request {}", current_id);
                return;
            }
            match load_following_live_streams(None, current_status).await {
                Ok((events, next_until, hit_limit, did_fallback, followed_pks)) => {
                    if did_fallback {
                        log::info!("No contacts, hiding Following streams section");
                        following_streams.set(Vec::new());
                    } else {
                        oldest_timestamp_following.set(next_until);
                        has_more_following.set(hit_limit);
                        following_streams.set(events);
                    }
                    // Cache followed pubkeys for real-time streaming
                    if let Some(pks) = followed_pks {
                        followed_pubkeys_cache.set(Some(pks));
                    }
                    loading_following.set(false);
                }
                Err(e) => {
                    error_following.set(Some(e));
                    loading_following.set(false);
                }
            }
        });
    });
    use_effect(move || {
        let refresh = *refresh_trigger.read();
        let current_status = *status_filter.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        // Client-epoch subscription — see the following-streams effect above.
        let client_epoch = nostr_client::NOSTR_CLIENT
            .read()
            .as_ref()
            .map(|c| std::sync::Arc::as_ptr(c) as usize)
            .unwrap_or(0);
        if client_epoch == 0 {
            return;
        }
        // Relay readiness gate — see the following-streams effect above.
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        let (last_refresh, last_status, last_client) = *last_loaded_global.peek();
        let has_data = !global_streams.peek().is_empty();
        let status_changed = current_status != last_status;
        let refresh_changed = refresh != last_refresh;
        let client_changed = client_epoch != last_client;
        if should_skip_reload(has_data, status_changed, refresh_changed, client_changed) {
            log::debug!("Skipping global streams re-load: data already present");
            return;
        }
        last_loaded_global.set((refresh, current_status, client_epoch));
        let current_id = request_id_global.bump();
        if !has_data {
            loading_global.set(true);
        }
        error_global.set(None);
        oldest_timestamp_global.set(None);
        has_more_global.set(true);
        spawn(async move {
            if request_id_global.current() != current_id {
                log::debug!("Discarding stale global streams request {}", current_id);
                return;
            }
            match load_global_live_streams(None, current_status).await {
                Ok((events, next_until, hit_limit)) => {
                    oldest_timestamp_global.set(next_until);
                    has_more_global.set(hit_limit);
                    global_streams.set(events);
                    loading_global.set(false);
                }
                Err(e) => {
                    error_global.set(Some(e));
                    loading_global.set(false);
                }
            }
        });
    });

    {
        // Also wait for user relays (None→Some transition, AGENTS.md pattern):
        // the hook (re)subscribes when the filter flips Some, so the realtime
        // sub targets the user's NIP-65 relays rather than the boot pool.
        // The filter is made when the gates pass, not on every render: a
        // `since` of "now" read in the render body moved it every second,
        // and the feed resubscribed.
        let stream_filter = use_memo(move || {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            let relays_ready = if *nostr_client::HAS_SIGNER.read() {
                *crate::stores::relay::USER_RELAYS_APPLIED.read()
            } else {
                true
            };
            (client_initialized && relays_ready).then(|| {
                Filter::new()
                    .kind(Kind::Custom(30311))
                    .since(Timestamp::from(crate::platform::timestamp::now_secs()))
                    .limit(0)
            })
        });
        use_relay_subscription(stream_filter.read().clone(), move |event: &nostr::event::Event| {
            let current_filter = *status_filter.peek();
            let followed = followed_pubkeys_cache.peek().clone();

            upsert_stream_event(
                &mut global_streams,
                event.clone(),
                current_filter,
            );

            if let Some(ref followed_set) = followed {
                if stream_matches_following(event, followed_set) {
                    upsert_stream_event(
                        &mut following_streams,
                        event.clone(),
                        current_filter,
                    );
                }
            }
        });
    }

    let mut load_more_following = move || {
        if *loading_following.read() || !*has_more_following.read() {
            return;
        }
        // Cached streams can paint before user relays are applied — don't
        // paginate against DEFAULT relays in that window (the load effect's
        // gate re-fires the full network load once ready).
        if *nostr_client::HAS_SIGNER.peek() && !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let until = *oldest_timestamp_following.read();
        let current_status = *status_filter.read();
        loading_following.set(true);
        spawn(async move {
            match load_following_live_streams(until, current_status).await {
                Ok((new_events, next_until, hit_limit, _did_fallback, _followed_pks)) => {
                    let existing_ids: std::collections::HashSet<_> = {
                        let current = following_streams.read();
                        current.iter().map(|e| e.id).collect()
                    };
                    let unique_events: Vec<_> = new_events
                        .into_iter()
                        .filter(|e| !existing_ids.contains(&e.id))
                        .collect();
                    oldest_timestamp_following.set(next_until);
                    has_more_following.set(hit_limit);
                    if !unique_events.is_empty() {
                        let mut current = following_streams.read().clone();
                        current.extend(unique_events);
                        following_streams.set(current);
                    }
                    loading_following.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load more following streams: {}", e);
                    loading_following.set(false);
                }
            }
        });
    };
    let mut load_more_global = move || {
        if *loading_global.read() || !*has_more_global.read() {
            return;
        }
        // Relay readiness guard — see load_more_following above.
        if *nostr_client::HAS_SIGNER.peek() && !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let until = *oldest_timestamp_global.read();
        let current_status = *status_filter.read();
        loading_global.set(true);
        spawn(async move {
            match load_global_live_streams(until, current_status).await {
                Ok((new_events, next_until, hit_limit)) => {
                    let existing_ids: std::collections::HashSet<_> = {
                        let current = global_streams.read();
                        current.iter().map(|e| e.id).collect()
                    };
                    let unique_events: Vec<_> = new_events
                        .into_iter()
                        .filter(|e| !existing_ids.contains(&e.id))
                        .collect();
                    oldest_timestamp_global.set(next_until);
                    has_more_global.set(hit_limit);
                    if !unique_events.is_empty() {
                        let mut current = global_streams.read().clone();
                        current.extend(unique_events);
                        global_streams.set(current);
                    }
                    loading_global.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load more global streams: {}", e);
                    loading_global.set(false);
                }
            }
        });
    };
    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "px-6 py-4 flex items-center justify-between max-w-[1600px] mx-auto",
                    h1 { class: "text-2xl font-bold flex items-center gap-3",
                        svg {
                            class: "w-7 h-7",
                            xmlns: "http://www.w3.org/2000/svg",
                            fill: "none",
                            view_box: "0 0 24 24",
                            stroke: "currentColor",
                            path {
                                stroke_linecap: "round",
                                stroke_linejoin: "round",
                                stroke_width: "2",
                                d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z",
                            }
                        }
                        "Live Streams"
                    }
                    div { class: "flex items-center gap-3",
                        if auth_store::AUTH_STATE.read().is_authenticated {
                            Link {
                                to: Route::LiveStreamNew {},
                                class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white font-medium rounded-lg transition",
                                "Create Stream"
                            }
                        }
                        button {
                            class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                            disabled: *loading_following.read() || *loading_global.read(),
                            onclick: move |_| {
                                let current = *refresh_trigger.read();
                                refresh_trigger.set(current + 1);
                            },
                            title: "Refresh",
                            if *loading_following.read() || *loading_global.read() {
                                span { class: "inline-block w-5 h-5 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                            } else {
                                crate::components::icons::RefreshIcon { class: "w-5 h-5" }
                            }
                        }
                    }
                }
            }
            div { class: "max-w-[1600px] mx-auto px-6 py-6",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*nostr_client::HAS_SIGNER.read()
                        && !*crate::stores::relay::USER_RELAYS_APPLIED.read())
                {
                    ClientInitializing {}
                } else {
                    div { class: "flex gap-2 mb-6",
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::Live { "px-4 py-2 bg-red-600 text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::Live),
                            "🔴 Live"
                        }
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::Upcoming { "px-4 py-2 bg-blue-600 text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::Upcoming),
                            "Upcoming"
                        }
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::All { "px-4 py-2 bg-primary text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::All),
                            "All"
                        }
                    }
                    if *loading_following.read() || !following_streams.read().is_empty()
                        || error_following.read().is_some()
                    {
                        div { class: "mb-12",
                            h2 { class: "text-xl font-bold mb-4", "Following" }
                            if *loading_following.read() && following_streams.read().is_empty() {
                                div { class: "flex items-center justify-center py-20",
                                    div { class: "w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                }
                            } else if let Some(err) = error_following.read().as_ref() {
                                div { class: "text-center py-20 text-muted-foreground",
                                    "Error loading streams: {err}"
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                    for event in following_streams.read().iter() {
                                        MiniLiveStreamCard {
                                            key: "{event.id}",
                                            event: event.clone(),
                                        }
                                    }
                                }
                                if *loading_following.read() {
                                    div { class: "flex items-center justify-center py-8",
                                        div { class: "w-6 h-6 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                    }
                                }
                                if *has_more_following.read() && !*loading_following.read() {
                                    div { class: "flex justify-center mt-6",
                                        button {
                                            class: "px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                            onclick: move |_| load_more_following(),
                                            "Load More"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div {
                        h2 { class: "text-xl font-bold mb-4", "Global" }
                        if *loading_global.read() && global_streams.read().is_empty() {
                            div { class: "flex items-center justify-center py-20",
                                div { class: "w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                            }
                        } else if let Some(err) = error_global.read().as_ref() {
                            div { class: "text-center py-20 text-muted-foreground",
                                "Error loading streams: {err}"
                            }
                        } else if global_streams.read().is_empty() {
                            div { class: "text-center py-20 text-muted-foreground",
                                "No global streams found"
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for event in global_streams.read().iter() {
                                    MiniLiveStreamCard {
                                        key: "{event.id}",
                                        event: event.clone(),
                                    }
                                }
                            }
                            if *loading_global.read() {
                                div { class: "flex items-center justify-center py-8",
                                    div { class: "w-6 h-6 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                }
                            }
                            if *has_more_global.read() && !*loading_global.read() {
                                div { class: "flex justify-center mt-6",
                                    button {
                                        class: "px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                        onclick: move |_| load_more_global(),
                                        "Load More"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Whether a live-streams load effect should skip re-fetching. Pure for
/// testability (round 4, Livelier fix). The `client_changed` arm is the
/// actual bug fix: after a login/logout client rebuild, in-flight fetches on
/// the old pool die silently (SDK returns Ok(0) on relay shutdown), so a
/// tab with data must re-load on the new client instead of keeping
/// pre-rebuild results forever.
fn should_skip_reload(
    has_data: bool,
    status_changed: bool,
    refresh_changed: bool,
    client_changed: bool,
) -> bool {
    has_data && !status_changed && !refresh_changed && !client_changed
}

fn get_stream_d_tag(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "d")
        .and_then(|tag| tag.content().map(|s| s.to_string()))
}

fn upsert_stream_event(
    streams: &mut Signal<Vec<Event>>,
    new_event: Event,
    status_filter: LiveStreamStatusFilter,
) {
    // First check if it passes the current filter
    let filtered_events = filter_live_streams_by_status(vec![new_event.clone()], status_filter);
    let filtered_event = match filtered_events.into_iter().next() {
        Some(e) => e,
        None => {
            // Event doesn't pass filter - remove it if it exists (status changed)
            let new_d_tag = get_stream_d_tag(&new_event);
            let new_pubkey = new_event.pubkey;
            streams
                .write()
                .retain(|e| !(e.pubkey == new_pubkey && get_stream_d_tag(e) == new_d_tag));
            return;
        }
    };

    let new_d_tag = get_stream_d_tag(&filtered_event);
    let new_pubkey = filtered_event.pubkey;

    let mut current = streams.write();
    // Find existing event with same pubkey + d-tag (replaceable event identity)
    if let Some(idx) = current
        .iter()
        .position(|e| e.pubkey == new_pubkey && get_stream_d_tag(e) == new_d_tag)
    {
        // Replace only if newer
        if filtered_event.created_at > current[idx].created_at {
            current[idx] = filtered_event;
            log::debug!("Updated existing stream");
        }
    } else {
        // New stream
        current.push(filtered_event);
        log::debug!("Added new stream via streaming");
    }
}


#[cfg(test)]
mod tests {
    use super::should_skip_reload;

    /// Data present, nothing changed → skip (the original behavior,
    /// preserved for the steady state).
    #[test]
    fn skips_when_data_present_and_nothing_changed() {
        assert!(should_skip_reload(true, false, false, false));
    }

    /// Data present but the client was rebuilt → reload. THE FIX: the
    /// pre-rebuild fetch may have raced the old pool's shutdown and
    /// silently returned nothing (Livelier bug — Global tab kept stale
    /// pool-only results across login).
    #[test]
    fn reloads_when_client_changed_even_with_data() {
        assert!(!should_skip_reload(true, false, false, true));
    }

    /// No data → always reload (first load, empty result after fallback…).
    #[test]
    fn reloads_when_no_data() {
        assert!(!should_skip_reload(false, false, false, false));
    }

    /// Status filter or explicit refresh → reload.
    #[test]
    fn reloads_on_status_or_refresh_change() {
        assert!(!should_skip_reload(true, true, false, false));
        assert!(!should_skip_reload(true, false, true, false));
    }
}
