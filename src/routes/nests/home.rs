use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    RadioIcon, RefreshIcon, SearchIcon, SettingsIcon, WavesIcon, XIcon,
};
use crate::components::nests::{NestCard, NestCardSkeleton, NestEndedCompactCard};
use crate::components::wot::WotTogglePill;
use crate::components::PublishQueueIndicator;
use crate::hooks::{use_relay_subscription, use_stale_guard};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles;
use crate::stores::social::wot_store;
use crate::utils::nips::nip53::{
    is_joinable, is_within_ended_window, is_within_planned_window, nest_effective_status,
    parse_meeting_space, LiveStatus, MeetingSpace, RoomStatus,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NestsFilterTab {
    All,
    Live,
    Following,
    Scheduled,
    Ended,
}

#[component]
pub fn NestsHome() -> Element {
    let mut spaces = use_signal(Vec::<MeetingSpace>::new);
    let mut loading = use_signal(|| true);
    let mut fetch_error = use_signal(|| None::<String>);
    let mut presence_details = use_signal(HashMap::<String, HashMap<String, u64>>::new);
    let mut follows = use_signal(HashSet::<String>::new);
    let mut blocked = use_signal(HashSet::<String>::new);
    let mut active_tab = use_signal(|| NestsFilterTab::All);
    let mut search_query = use_signal(String::new);
    let mut selected_tag = use_signal(|| None::<String>);
    let mut wot_only = use_signal(|| false);
    let mut refreshing = use_signal(|| false);

    let rooms_guard = use_stale_guard();
    let refresh_trigger = use_stale_guard();

    // Fetch follows + blocked lists on mount.
    use_effect(move || {
        let client_initialized = *CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            if let Some(pk) = crate::stores::auth_store::get_pubkey() {
                if let Ok(contacts) = nostr_client::fetch_contacts(pk).await {
                    follows.set(contacts.into_iter().collect());
                }
                if let Ok(blocked_list) = nostr_client::get_blocked_users().await {
                    blocked.set(blocked_list.into_iter().collect());
                }
            }
        });
    });

    // SWR rooms fetch (DB cache -> full relay merge) with readiness gate & stale guard.
    use_effect(move || {
        let _refresh_tick = refresh_trigger.track();
        let client_initialized = *CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !relays_applied {
            return;
        }
        let stamp = rooms_guard.bump();
        spawn(async move {
            crate::stores::relay::wait_for_user_relays(
                std::time::Duration::from_secs(5),
                "nests fetch",
            )
            .await;
            if rooms_guard.is_stale(stamp) {
                return;
            }
            let is_first_load = spaces.read().is_empty();
            if is_first_load {
                loading.set(true);
            }
            fetch_error.set(None);
            let now_secs = crate::platform::timestamp::now_secs();
            let filter = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(30312))
                .limit(300)
                .since(Timestamp::from(now_secs.saturating_sub(7 * 24 * 60 * 60)));

            if let Ok(db_events) = nostr_client::query_nest_db_cache(filter.clone()).await
                && !db_events.is_empty()
                && !rooms_guard.is_stale(stamp)
            {
                let now = crate::platform::timestamp::now_secs();
                let parsed = parse_and_gate_feed_events(db_events, now);
                if !parsed.is_empty() {
                    spaces.set(dedup_by_coordinate(parsed));
                }
            }

            match nostr_client::fetch_nest_events(filter, std::time::Duration::from_secs(15)).await
            {
                Ok(events) => {
                    if !rooms_guard.is_stale(stamp) {
                        let now = crate::platform::timestamp::now_secs();
                        let parsed = parse_and_gate_feed_events(events, now);
                        let deduped = dedup_by_coordinate(parsed);
                        crate::stores::live_store::record_observed_live_nests(
                            &deduped,
                            &HashMap::new(),
                        );
                        spaces.set(deduped);
                    }
                }
                Err(e) => {
                    log::error!("Failed to fetch meeting spaces: {}", e);
                    if !rooms_guard.is_stale(stamp) && spaces.peek().is_empty() {
                        fetch_error.set(Some(format!("Unable to load audio rooms: {e}")));
                    }
                }
            }
            if !rooms_guard.is_stale(stamp) {
                loading.set(false);
                refreshing.set(false);
            }
        });
    });

    // Live-tail subscription for kind 30312 Meeting Spaces.
    {
        let rooms_filter = use_memo(|| {
            let now = crate::platform::timestamp::now_secs();
            Some(
                Filter::new()
                    .kind(Kind::Custom(30312))
                    .limit(300)
                    .since(Timestamp::from(now.saturating_sub(7 * 24 * 60 * 60))),
            )
        });
        use_relay_subscription(rooms_filter(), move |event: &nostr::event::Event| {
            if event.kind.as_u16() != 30312 {
                return;
            }
            let Ok(space) = parse_meeting_space(event) else {
                return;
            };
            if !is_joinable(&space) {
                return;
            }
            let now = crate::platform::timestamp::now_secs();
            if !is_within_planned_window(&space, now) || !is_within_ended_window(&space, now) {
                return;
            }
            {
                let current = spaces.read();
                if let Some(existing) = current.iter().find(|s| s.coordinate == space.coordinate)
                    && existing.created_at >= space.created_at
                {
                    return;
                }
            }
            let mut current = spaces.write();
            if let Some(existing) = current.iter_mut().find(|s| s.coordinate == space.coordinate) {
                if space.created_at > existing.created_at {
                    *existing = space;
                }
            } else {
                current.push(space);
            }
        });
    }

    // 30s presence polling (pool + room-specific relays for active rooms).
    {
        let mut presence_poll_task: Signal<Option<dioxus::core::Task>> = use_signal(|| None);
        let mut task_slot = presence_poll_task;
        use_drop(move || {
            if let Some(t) = task_slot.write().take() {
                t.cancel();
            }
        });
        use_hook(move || {
            let task = spawn(async move {
                loop {
                    crate::stores::relay::wait_for_user_relays(
                        std::time::Duration::from_secs(5),
                        "nests presence poll",
                    )
                    .await;
                    let now = crate::platform::timestamp::now_secs();
                    let filter = nostr::filter::Filter::new()
                        .kind(nostr::event::Kind::Custom(10312))
                        .limit(500)
                        .since(Timestamp::from(now.saturating_sub(10 * 60)));
                    let mut updates: Vec<(String, String, u64)> =
                        match nostr_client::get_client() {
                            Some(client) => {
                                let mut fetched = match nostr_client::fetch_with_client(
                                    &client,
                                    nostr_client::FetchTarget::Auto(vec![filter.clone()]),
                                    nostr_client::FetchProfile::Slow,
                                )
                                .await
                                {
                                    Ok(events) => events,
                                    Err(e) => {
                                        log::warn!("Nest presence poll failed: {}", e);
                                        Vec::new()
                                    }
                                };
                                let (extra_relays, active_coords): (Vec<RelayUrl>, Vec<String>) = {
                                    let current = spaces.peek();
                                    let mut relay_set = HashSet::new();
                                    let mut relays = Vec::new();
                                    let mut coords = Vec::new();
                                    for sp in current.iter() {
                                        if sp.status == RoomStatus::Closed {
                                            continue;
                                        }
                                        coords.push(sp.coordinate.clone());
                                        for r in &sp.relays {
                                            if relays.len() >= 8 {
                                                break;
                                            }
                                            if let Ok(parsed) = RelayUrl::parse(r)
                                                && relay_set.insert(parsed.clone())
                                            {
                                                relays.push(parsed);
                                            }
                                        }
                                    }
                                    (relays, coords)
                                };
                                if !extra_relays.is_empty() && !active_coords.is_empty() {
                                    let targeted_filter = nostr::filter::Filter::new()
                                        .kind(nostr::event::Kind::Custom(10312))
                                        .custom_tags(
                                            nostr::filter::SingleLetterTag::LOWERCASE_A,
                                            active_coords,
                                        )
                                        .since(Timestamp::from(now.saturating_sub(10 * 60)))
                                        .limit(200);
                                    let targets: Vec<(RelayUrl, Vec<Filter>)> = extra_relays
                                        .into_iter()
                                        .map(|u| (u, vec![targeted_filter.clone()]))
                                        .collect();
                                    if let Ok(extra_events) = nostr_client::fetch_with_client(
                                        &client,
                                        nostr_client::FetchTarget::Targeted(targets),
                                        nostr_client::FetchProfile::Fast,
                                    )
                                    .await
                                    {
                                        fetched.extend(extra_events);
                                    }
                                }
                                fetched
                                    .into_iter()
                                    .filter_map(|event| {
                                        if event.kind.as_u16() != 10312 {
                                            return None;
                                        }
                                        let coord = event
                                            .tags
                                            .iter()
                                            .find(|t| {
                                                t.as_slice().first().map(|s| s.as_str())
                                                    == Some("a")
                                            })
                                            .and_then(|t| t.as_slice().get(1).cloned())?;
                                        Some((
                                            coord,
                                            event.pubkey.to_hex(),
                                            event.created_at.as_secs(),
                                        ))
                                    })
                                    .collect()
                            }
                            None => Vec::new(),
                        };
                    updates.sort_compact_by_key(|(_, _, ts)| *ts);
                    if !updates.is_empty() {
                        let active_counts: HashMap<String, usize> = {
                            let mut details = presence_details.write();
                            for (coord, pk, ts) in updates {
                                let room_map = details.entry(coord).or_default();
                                let entry = room_map.entry(pk).or_insert(0);
                                if ts > *entry {
                                    *entry = ts;
                                }
                            }
                            details
                                .iter()
                                .map(|(coord, map)| {
                                    let active = map
                                        .values()
                                        .filter(|&&ts| now.saturating_sub(ts) <= 600)
                                        .count();
                                    (coord.clone(), active)
                                })
                                .collect()
                        };
                        let current_spaces = spaces.peek().clone();
                        crate::stores::live_store::record_observed_live_nests(
                            &current_spaces,
                            &active_counts,
                        );
                    }
                    crate::platform::timer::sleep_ms(30_000).await;
                }
            });
            presence_poll_task.set(Some(task));
        });
    }

    // Derive filtered & bucketed rooms plus active hashtag rail.
    let mut live_rooms: Vec<(MeetingSpace, LiveStatus, Option<u64>, u32)> = Vec::new();
    let mut scheduled_rooms: Vec<(MeetingSpace, LiveStatus, Option<u64>, u32)> = Vec::new();
    let mut ended_rooms: Vec<(MeetingSpace, LiveStatus, Option<u64>, u32)> = Vec::new();
    let mut tag_counts: HashMap<String, usize> = HashMap::new();

    {
        let current_spaces = spaces.read();
        let details = presence_details.read();
        let blocked_set = blocked.read();
        let follows_set = follows.read();
        let query_lc = search_query.read().trim().to_ascii_lowercase();
        let active_tag = selected_tag.read().clone();
        let wot_filter_on = *wot_only.read() && wot_store::is_wot_active();
        let tab = *active_tab.read();
        let now = crate::platform::timestamp::now_secs();

        for space in current_spaces.iter() {
            if blocked_set.contains(&space.pubkey) {
                continue;
            }
            // Collect hashtags from non-closed rooms for the topic rail.
            if space.status != RoomStatus::Closed {
                for t in &space.hashtags {
                    let clean = t.trim().trim_start_matches('#').to_ascii_lowercase();
                    if !clean.is_empty() {
                        *tag_counts.entry(clean).or_insert(0) += 1;
                    }
                }
            }
            if wot_filter_on && !wot_store::is_known_or_trusted(&space.pubkey) {
                continue;
            }
            if tab == NestsFilterTab::Following && follows_participating(space, &follows_set) == 0 {
                continue;
            }
            if let Some(ref wanted_tag) = active_tag
                && !space
                    .hashtags
                    .iter()
                    .any(|t| t.trim().trim_start_matches('#').eq_ignore_ascii_case(wanted_tag))
            {
                continue;
            }
            if !query_lc.is_empty() {
                let host_name = profiles::get_profile(&space.pubkey)
                    .and_then(|m| m.display_name.or(m.name))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let matches_query = space.room_name.to_ascii_lowercase().contains(&query_lc)
                    || space
                        .summary
                        .as_deref()
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&query_lc))
                    || host_name.contains(&query_lc)
                    || space
                        .hashtags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&query_lc));
                if !matches_query {
                    continue;
                }
            }

            let room_details = details.get(&space.coordinate);
            let last_presence = room_details.and_then(|m| m.values().max().copied());
            let participant_count = room_details
                .map(|m| {
                    m.values()
                        .filter(|&&t| now.saturating_sub(t) < 360)
                        .count() as u32
                })
                .unwrap_or(0);
            let status = nest_effective_status(space.status, last_presence, space.created_at, now);
            match status {
                LiveStatus::Live => {
                    live_rooms.push((space.clone(), status, last_presence, participant_count))
                }
                LiveStatus::Planned => {
                    scheduled_rooms.push((space.clone(), status, last_presence, participant_count))
                }
                LiveStatus::Ended => {
                    ended_rooms.push((space.clone(), status, last_presence, participant_count))
                }
            }
        }
    }

    {
        let follows_set = follows.read();
        live_rooms.sort_compact_by(|a, b| {
            let a_follows = follows_participating(&a.0, &follows_set);
            let b_follows = follows_participating(&b.0, &follows_set);
            b_follows
                .cmp(&a_follows)
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| b.0.created_at.cmp(&a.0.created_at))
        });
    }
    scheduled_rooms.sort_compact_by(|a, b| {
        let a_starts = a.0.starts.unwrap_or(u64::MAX);
        let b_starts = b.0.starts.unwrap_or(u64::MAX);
        a_starts.cmp(&b_starts)
    });
    ended_rooms.sort_compact_by_key(|b| std::cmp::Reverse(b.0.created_at));

    let mut top_tags: Vec<(String, usize)> = tag_counts.into_iter().collect();
    top_tags.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_tags.truncate(14);

    let tab = *active_tab.read();
    let show_live = matches!(
        tab,
        NestsFilterTab::All | NestsFilterTab::Live | NestsFilterTab::Following
    ) && !live_rooms.is_empty();
    let show_scheduled = matches!(
        tab,
        NestsFilterTab::All | NestsFilterTab::Scheduled | NestsFilterTab::Following
    ) && !scheduled_rooms.is_empty();
    let show_ended = matches!(
        tab,
        NestsFilterTab::All | NestsFilterTab::Ended | NestsFilterTab::Following
    ) && !ended_rooms.is_empty();
    let is_empty = !show_live && !show_scheduled && !show_ended;
    let live_count = live_rooms.len();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player bg-background",
            // Unified 52px frosted header + underline tab bar (Design System §8A)
            div { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top nb-audio-header",
                // Row 1: 52px identity + search + WoT + refresh + servers (NO redundant + Create button)
                div { class: "h-[52px] px-3 sm:px-4 max-w-[1440px] mx-auto flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "flex items-center gap-2 min-w-0",
                            RadioIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                            h1 { class: "text-lg font-bold tracking-tight nb-font-editorial text-foreground truncate",
                                "Nests"
                            }
                        }
                    }

                    // Desktop inline search bar
                    div { class: "hidden md:flex items-center relative flex-1 max-w-sm",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            placeholder: "Filter rooms, hosts, #topics…",
                            value: "{search_query.read()}",
                            oninput: move |e| search_query.set(e.value()),
                            class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/60 border border-border/60 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| search_query.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        WotTogglePill {
                            active: *wot_only.read(),
                            compact: true,
                            on_toggle: move |_| {
                                let cur = *wot_only.peek();
                                wot_only.set(!cur);
                            },
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh Nests",
                            title: "Refresh rooms",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                refreshing.set(true);
                                refresh_trigger.bump();
                            },
                            RefreshIcon {
                                class: if *refreshing.read() {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        Link {
                            to: Route::NestServers {},
                            title: "Audio servers (Kind 10112)",
                            aria_label: "Audio servers",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            SettingsIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                // Row 2: Underline tabs
                div { class: "px-3 sm:px-4 max-w-[1440px] mx-auto flex items-center gap-1 overflow-x-auto scrollbar-hide",
                    for (t_val, label) in [
                        (NestsFilterTab::All, "All"),
                        (NestsFilterTab::Live, "Live Now"),
                        (NestsFilterTab::Following, "Following"),
                        (NestsFilterTab::Scheduled, "Scheduled"),
                        (NestsFilterTab::Ended, "Ended"),
                    ] {
                        {
                            let is_active = tab == t_val;
                            rsx! {
                                button {
                                    key: "tab-{label}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-3 py-2 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap inline-flex items-center gap-1.5 cursor-pointer"
                                    } else {
                                        "px-3 py-2 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap inline-flex items-center gap-1.5 transition cursor-pointer"
                                    },
                                    onclick: move |_| active_tab.set(t_val),
                                    span { "{label}" }
                                    if t_val == NestsFilterTab::Live && live_count > 0 {
                                        span { class: "px-1.5 py-0.5 rounded-full bg-red-500/15 text-red-600 dark:text-red-400 text-[10px] font-bold leading-none",
                                            "{live_count}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Mobile search + Hashtag pill rail
            div { class: "max-w-[1440px] mx-auto px-4 pt-3 space-y-2.5",
                div { class: "md:hidden relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        placeholder: "Filter rooms, hosts, #topics…",
                        value: "{search_query.read()}",
                        oninput: move |e| search_query.set(e.value()),
                        class: "w-full pl-9 pr-8 py-2 rounded-full bg-muted/60 border border-border/60 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                    }
                    if !search_query.read().is_empty() {
                        button {
                            r#type: "button",
                            aria_label: "Clear search",
                            class: "absolute right-3 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| search_query.set(String::new()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }

                if !top_tags.is_empty() {
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-1",
                        button {
                            r#type: "button",
                            class: if selected_tag.read().is_none() {
                                "px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 cursor-pointer"
                            } else {
                                "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                            },
                            onclick: move |_| selected_tag.set(None),
                            "All topics"
                        }
                        for (tag, _count) in &top_tags {
                            {
                                let is_sel = selected_tag.read().as_deref() == Some(tag.as_str());
                                let tag_clone = tag.clone();
                                rsx! {
                                    button {
                                        key: "topic-{tag}",
                                        r#type: "button",
                                        class: if is_sel {
                                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            if is_sel {
                                                selected_tag.set(None);
                                            } else {
                                                selected_tag.set(Some(tag_clone.clone()));
                                            }
                                        },
                                        "#{tag}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Content body
            div { class: "max-w-[1440px] mx-auto px-4 py-4 space-y-8",
                if let Some(ref err) = *fetch_error.read() {
                    div { class: "p-6 rounded-2xl bg-card border border-destructive/30 text-center space-y-3",
                        div { class: "w-12 h-12 mx-auto rounded-2xl nb-orb-surface flex items-center justify-center text-destructive",
                            RadioIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                refreshing.set(true);
                                refresh_trigger.bump();
                            },
                            "Retry"
                        }
                    }
                } else if *loading.read() && is_empty {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                        for i in 0..8 {
                            NestCardSkeleton { key: "skel-{i}" }
                        }
                    }
                } else if is_empty {
                    div { class: "flex flex-col items-center justify-center py-20 px-4 text-center space-y-4",
                        div { class: "w-16 h-16 rounded-3xl nb-orb-surface flex items-center justify-center text-primary",
                            WavesIcon { class: "w-8 h-8".to_string() }
                        }
                        div { class: "space-y-1 max-w-sm",
                            h3 { class: "text-base font-bold text-foreground",
                                if selected_tag.read().is_some() || !search_query.read().is_empty() || *wot_only.read() {
                                    "No matching audio Nests"
                                } else {
                                    "No live audio Nests right now"
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                if selected_tag.read().is_some() || !search_query.read().is_empty() || *wot_only.read() {
                                    "Try clearing your filters or start a new decentralized audio room."
                                } else {
                                    "Host an open decentralized audio room powered by Media over QUIC."
                                }
                            }
                        }
                        div { class: "flex items-center gap-2.5 flex-wrap justify-center",
                            if selected_tag.read().is_some() || !search_query.read().is_empty() || *wot_only.read() {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        selected_tag.set(None);
                                        search_query.set(String::new());
                                        wot_only.set(false);
                                        active_tab.set(NestsFilterTab::All);
                                    },
                                    "Clear Filters"
                                }
                            }
                            Link {
                                to: Route::NestCreate { naddr: None },
                                class: "px-5 py-2.5 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold shadow-xs transition",
                                "Start an Audio Nest"
                            }
                        }
                    }
                } else {
                    if show_live {
                        section { class: "space-y-3",
                            div { class: "flex items-center gap-2",
                                span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                                h2 { class: "text-xs font-bold text-red-500 uppercase tracking-wider",
                                    "Live Now ({live_rooms.len()})"
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                for (space, status, _last_presence, count) in &live_rooms {
                                    NestCard {
                                        key: "{space.coordinate}",
                                        space: space.clone(),
                                        presence_count: Some(*count),
                                        display_status: *status,
                                    }
                                }
                            }
                        }
                    }

                    if show_scheduled {
                        section { class: "space-y-3",
                            h2 { class: "text-xs font-bold text-blue-500 uppercase tracking-wider",
                                "Scheduled ({scheduled_rooms.len()})"
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                for (space, status, _, _) in &scheduled_rooms {
                                    NestCard {
                                        key: "{space.coordinate}",
                                        space: space.clone(),
                                        display_status: *status,
                                    }
                                }
                            }
                        }
                    }

                    if show_ended {
                        section { class: "space-y-3",
                            h2 { class: "text-xs font-bold text-muted-foreground uppercase tracking-wider",
                                "Recently Ended ({ended_rooms.len()})"
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3",
                                for (space, _status, _, _) in &ended_rooms {
                                    NestEndedCompactCard {
                                        key: "{space.coordinate}",
                                        space: space.clone(),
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

fn follows_participating(space: &MeetingSpace, follows: &HashSet<String>) -> u32 {
    let mut count = 0u32;
    if follows.contains(&space.pubkey) {
        count += 1;
    }
    for provider in &space.providers {
        if follows.contains(&provider.pubkey) {
            count += 1;
        }
    }
    count
}

fn parse_and_gate_feed_events(events: Vec<nostr::event::Event>, now: u64) -> Vec<MeetingSpace> {
    events
        .iter()
        .filter_map(|e| parse_meeting_space(e).ok())
        .filter(is_joinable)
        .filter(|ms| is_within_planned_window(ms, now))
        .filter(|ms| is_within_ended_window(ms, now))
        .collect()
}

fn dedup_by_coordinate(spaces: Vec<MeetingSpace>) -> Vec<MeetingSpace> {
    let mut by_coord: HashMap<String, MeetingSpace> = HashMap::new();
    for space in spaces {
        by_coord
            .entry(space.coordinate.clone())
            .and_modify(|existing| {
                if space.created_at > existing.created_at {
                    *existing = space.clone();
                }
            })
            .or_insert(space);
    }
    let mut result: Vec<MeetingSpace> = by_coord.into_values().collect();
    result.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    result
}
