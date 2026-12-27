use nostrblue_protocol::CompactSortExt;
use super::ViewerHeader;
use crate::components::icons::{self, MoreHorizontalIcon};
use crate::components::{ConfirmModal, ShareKind, ShareModal, ShareTarget, UserAvatar};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::{MapQuery, Route};
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack, MUSIC_PLAYER};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::radio::{
    delete_radio_station_with_event_id, fetch_station_by_naddr, fetch_station_observation,
    rank_streams, RadioStation as RadioStationData, StationHealthSummary, StationObservedTrack,
    KIND_RADIO_STATION,
};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{
    Event as NostrEvent, EventBuilder, EventId, Filter, Kind, PublicKey, SingleLetterTag, Tag,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Fetch NIP-22 `kind 1111` comments targeting a radio station by addressable
/// coordinate (`#A` / `#a`) and event id (`#e`) across `wss://relay.wavefunc.live`
/// and the general `READ` pool.
async fn fetch_station_comments(
    coordinate: &str,
    event_id_hex: &str,
) -> Result<Vec<NostrEvent>, String> {
    let mut filters = vec![
        Filter::new()
            .kind(Kind::Comment)
            .custom_tag(SingleLetterTag::UPPERCASE_A, coordinate.to_string())
            .limit(100),
        Filter::new()
            .kind(Kind::Comment)
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), coordinate.to_string())
            .limit(100),
    ];
    if let Ok(eid) = EventId::from_hex(event_id_hex) {
        filters.push(Filter::new().kind(Kind::Comment).event(eid).limit(100));
    }
    let events = nostr_client::fetch_radio_events_multi(filters, Duration::from_secs(8)).await?;
    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    for ev in events {
        if ev.kind == Kind::Comment {
            by_id.insert(ev.id, ev);
        }
    }
    let mut sorted: Vec<NostrEvent> = by_id.into_values().collect();
    sorted.sort_compact_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(sorted)
}

/// Publish a NIP-22 `kind 1111` comment on a radio station (WaveFunc interop
/// tags: `A`, `K`, `P`, `a`, `k`, `p`, `e`) to both user write relays and the
/// dedicated radio relay.
async fn publish_station_comment(
    station: &RadioStationData,
    content: &str,
) -> Result<NostrEvent, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("Comment cannot be empty".to_string());
    }
    let kind_str = KIND_RADIO_STATION.to_string();
    let mut tags = vec![
        Tag::custom("A", vec![station.coordinate.clone()]),
        Tag::custom("K", vec![kind_str.clone()]),
        Tag::custom("P", vec![station.pubkey.clone()]),
        Tag::custom("a", vec![station.coordinate.clone()]),
        Tag::custom("k", vec![kind_str]),
        Tag::custom("p", vec![station.pubkey.clone()]),
    ];
    if let Ok(eid) = EventId::from_hex(&station.event_id) {
        tags.push(Tag::event(eid));
    }
    let builder = EventBuilder::new(Kind::Comment, trimmed).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign comment: {e}"))?;
    if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::ensure_radio_relay_connected(&client).await;
    }
    let targets = crate::stores::relay::radio_publish_target_relays();
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue_and_await(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
        Some(targets),
        metadata,
    )
    .await?;
    Ok(event)
}

#[component]
pub fn RadioViewer(naddr: String) -> Element {
    let mut station = use_signal(|| None::<RadioStationData>);
    let mut is_loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut selected_stream_idx = use_signal(|| 0usize);
    let mut is_menu_open = use_signal(|| false);
    let mut is_broadcasting = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut health = use_signal(|| None::<StationHealthSummary>);
    let mut observed_track = use_signal(|| None::<StationObservedTrack>);
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut comments_loading = use_signal(|| false);
    let mut comment_input = use_signal(String::new);
    let mut comment_submitting = use_signal(|| false);
    let load_guard = use_stale_guard();
    let toast = consume_toast();
    let nav = navigator();

    // Lazy, detached favorites load gated on `HAS_SIGNER` so the heart reflects
    // the user's list without opening a radio WebSocket during login warmup.
    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        if client_ready
            && has_signer
            && matches!(
                crate::stores::audio::radio_favorites::RADIO_FAVORITES
                    .peek()
                    .status,
                crate::stores::audio::radio_favorites::RadioFavoritesStatus::Idle
                    | crate::stores::audio::radio_favorites::RadioFavoritesStatus::Failed(_)
            )
        {
            crate::platform::spawn::spawn_forever_catch_unwind("radio_favorites_load", async {
                let _ = crate::stores::audio::radio_favorites::load().await;
            });
        }
    });

    let naddr_clone = naddr.clone();
    use_effect(use_reactive(&naddr_clone, move |naddr_val| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized || nostr_client::NOSTR_CLIENT.read().is_none() {
            return;
        }
        let stamp = load_guard.bump();
        is_loading.set(true);
        error.set(None);
        health.set(None);
        observed_track.set(None);
        comments.set(Vec::new());
        spawn(async move {
            match fetch_station_by_naddr(&naddr_val).await {
                Ok(fetched_station) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    let best_idx = rank_streams(&fetched_station.streams)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    selected_stream_idx.set(best_idx);
                    let coord = fetched_station.coordinate.clone();
                    let event_id = fetched_station.event_id.clone();
                    station.set(Some(fetched_station));
                    is_loading.set(false);

                    // Fetch advisory health/now-playing & NIP-22 comments in parallel.
                    comments_loading.set(true);
                    let (obs_res, comments_res) = futures::future::join(
                        fetch_station_observation(&coord),
                        fetch_station_comments(&coord, &event_id),
                    )
                    .await;
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    health.set(obs_res.0);
                    if let Some(ref obs) = obs_res.1 {
                        // Bridge kind 31239 observed track info into MUSIC_PLAYER.now_playing
                        // when this station is active (brings live titles to Icecast/MP3 streams).
                        let playing_this = MUSIC_PLAYER
                            .peek()
                            .current_track
                            .as_ref()
                            .is_some_and(|t| t.id == coord);
                        if playing_this {
                            let np = crate::utils::radio::NowPlaying {
                                title: obs.title.clone(),
                                artist: obs.artist.clone(),
                                album_art: None,
                            };
                            if np.has_data() {
                                music_player::set_now_playing(Some(np));
                            }
                        }
                    }
                    observed_track.set(obs_res.1);
                    if let Ok(loaded_comments) = comments_res {
                        let author_pks: Vec<String> = loaded_comments
                            .iter()
                            .map(|e| e.pubkey.to_hex())
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect();
                        if !author_pks.is_empty() {
                            spawn(async move {
                                let _ = profiles::fetch_profiles_batch(author_pks).await;
                            });
                        }
                        comments.set(loaded_comments);
                    }
                    comments_loading.set(false);
                }
                Err(e) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    log::error!("Failed to fetch radio station: {}", e);
                    error.set(Some(e));
                    is_loading.set(false);
                }
            }
        });
    }));
    let is_playing = use_memo(move || {
        let station_coord = station.read().as_ref().map(|s| s.coordinate.clone());
        let Some(station_coord) = station_coord else {
            return false;
        };
        let store = MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == station_coord && store.is_playing().cloned()
        } else {
            false
        }
    });

    // Bridge observed kind 31239 track metadata whenever playback starts on this station.
    use_effect(move || {
        let active = *is_playing.read();
        let obs = observed_track.read().clone();
        if active
            && let Some(obs) = obs
        {
            let np = crate::utils::radio::NowPlaying {
                title: obs.title.clone(),
                artist: obs.artist.clone(),
                album_art: None,
            };
            if np.has_data() && MUSIC_PLAYER.peek().now_playing.is_none() {
                music_player::set_now_playing(Some(np));
            }
        }
    });

    // Live NIP-22 kind 1111 station chat subscription via sanctioned `use_relay_subscription_to`.
    let live_chat_filter = {
        let coord = station.read().as_ref().map(|s| s.coordinate.clone());
        coord.map(|c| {
            Filter::new()
                .kind(Kind::Custom(1111))
                .custom_tag(
                    nostr::filter::SingleLetterTag::from_char('A').unwrap(),
                    c,
                )
                .since(nostr::types::time::Timestamp::from(
                    crate::platform::timestamp::now_secs(),
                ))
        })
    };
    let live_chat_relays = crate::stores::relay::radio_publish_target_relays();
    crate::hooks::use_relay_subscription_to(live_chat_filter, None, live_chat_relays, move |ev| {
        if ev.kind == Kind::Custom(1111) {
            let mut list = comments.peek().clone();
            if !list.iter().any(|existing| existing.id == ev.id) {
                let pk = ev.pubkey.to_hex();
                list.push(ev.clone());
                comments.set(list);
                spawn(async move {
                    let _ = profiles::fetch_profile(pk).await;
                });
            }
        }
    });

    rsx! {
        // Root onclick closes the overflow menu on any outside click. Clicks on
        // child controls (play, stream selector) intentionally call
        // `stop_propagation()` where needed so they don't dismiss the menu
        // mid-interaction; other clicks bubble up and close it.
        div {
            class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            onclick: move |_| {
                if *is_menu_open.read() {
                    is_menu_open.set(false);
                }
            },
            ViewerHeader {
                back_to: Some(Route::RadioHome {}),
                title: "Radio Station".to_string(),
                z_index: "z-30",
                actions: if station.read().is_some() {
                    Some(rsx! {
                        div { class: "relative",
                            button {
                                class: "p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_menu_open.set(!is_menu_open());
                                },
                                MoreHorizontalIcon { class: "h-5 w-5".to_string(), filled: false }
                            }
                            if *is_menu_open.read() {
                                div {
                                    class: "absolute right-0 mt-2 w-52 bg-background border border-border rounded-lg shadow-lg z-50 py-1",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                    },
                                    if let Some(s) = station.read().as_ref() {
                                        {
                                            let is_own = auth_store::get_pubkey()
                                                .map(|pk| pk == s.pubkey)
                                                .unwrap_or(false);
                                            let naddr_val =
                                                crate::utils::audio::radio::station_share_naddr(
                                                    s, &naddr,
                                                );
                                            let event_id_hex = s.event_id.clone();
                                            let toast_api = toast;
                                            rsx! {
                                                if is_own {
                                                    Link {
                                                        to: Route::RadioStationNew { edit_naddr: Some(naddr_val.clone()) },
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                        onclick: move |_| is_menu_open.set(false),
                                                        "Edit Station"
                                                    }
                                                }
                                                button {
                                                    class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                    disabled: *is_broadcasting.read(),
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        if *is_broadcasting.read() { return; }
                                                        let eid = event_id_hex.clone();
                                                        let toast_api = toast_api;
                                                        is_broadcasting.set(true);
                                                        is_menu_open.set(false);
                                                        spawn(async move {
                                                            let Ok(parsed_eid) = EventId::from_hex(&eid) else {
                                                                toast_api.error(
                                                                    "Invalid station event ID".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                );
                                                                is_broadcasting.set(false);
                                                                return;
                                                            };
                                                            // Check local DB first (instant), then dual-path radio fetch
                                                            // (includes GOSSIP-only `wss://relay.wavefunc.live`).
                                                            let mut raw_event_opt = None;
                                                            if let Some(client) = nostr_client::get_client()
                                                                && let Ok(Some(ev)) = client.database().event_by_id(&parsed_eid).await
                                                            {
                                                                raw_event_opt = Some(ev);
                                                            }
                                                            if raw_event_opt.is_none() {
                                                                let filter = Filter::new().id(parsed_eid).limit(1);
                                                                if let Ok(events) = nostr_client::fetch_radio_events(filter, Duration::from_secs(10)).await {
                                                                    raw_event_opt = events.into_iter().next();
                                                                }
                                                            }
                                                            if let Some(raw_event) = raw_event_opt {
                                                                let mut relay_urls = crate::stores::relay::radio_publish_target_relays();
                                                                if crate::stores::relay::e2e_override::active_e2e_relay().is_none() {
                                                                    relay_urls.extend(crate::stores::relay::BROADCAST_RELAYS.read().clone());
                                                                }
                                                                relay_urls.retain(|url| !crate::stores::relay::is_relay_blocked(url));
                                                                let mut seen = HashSet::new();
                                                                relay_urls.retain(|url| seen.insert(crate::services::admission_policy::relay_key(url)));
                                                                if relay_urls.is_empty() {
                                                                    toast_api.warning(
                                                                        "No relays configured".to_string(),
                                                                        ToastOptions::new()
                                                                            .description("Add write relays or broadcast relays in Settings")
                                                                            .duration(Duration::from_secs(3))
                                                                            .permanent(false),
                                                                    );
                                                                } else {
                                                                    match nostr_client::broadcast_presigned_event(raw_event, relay_urls).await {
                                                                        Ok(result) => {
                                                                            if result.is_success() {
                                                                                toast_api.success(
                                                                                    "Broadcast queued".to_string(),
                                                                                    ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                                );
                                                                            } else {
                                                                                toast_api.error(
                                                                                    "Broadcast failed".to_string(),
                                                                                    ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                                );
                                                                            }
                                                                        }
                                                                        Err(e) => {
                                                                            toast_api.error(
                                                                                "Broadcast failed".to_string(),
                                                                                ToastOptions::new().description(e).duration(Duration::from_secs(3)).permanent(false),
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                            } else {
                                                                toast_api.error(
                                                                    "Event not found on relays".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                );
                                                            }
                                                            is_broadcasting.set(false);
                                                        });
                                                    },
                                                    if *is_broadcasting.read() { "Broadcasting..." } else { "Broadcast" }
                                                }
                                                button {
                                                    class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        is_menu_open.set(false);
                                                        show_share_modal.set(true);
                                                    },
                                                    "Share Station"
                                                }
                                                button {
                                                    class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        let naddr_str = naddr_val.clone();
                                                        let toast_api = toast_api;
                                                        spawn(async move {
                                                            let text = format!("nostr:{}", naddr_str);
                                                            match crate::platform::clipboard::copy_to_clipboard(&text).await {
                                                                Ok(()) => {
                                                                    toast_api.success(
                                                                        "Copied to clipboard".to_string(),
                                                                        ToastOptions::new().duration(Duration::from_secs(2)).permanent(false),
                                                                    );
                                                                }
                                                                Err(e) => {
                                                                    log::error!("Failed to copy: {:?}", e);
                                                                    toast_api.error(
                                                                        "Failed to copy".to_string(),
                                                                        ToastOptions::new().description("Could not access clipboard".to_string()).duration(Duration::from_secs(2)).permanent(false),
                                                                    );
                                                                }
                                                            }
                                                        });
                                                        is_menu_open.set(false);
                                                    },
                                                    "Copy Station ID"
                                                }
                                                if is_own {
                                                    button {
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm text-red-500",
                                                        disabled: *is_deleting.read(),
                                                        onclick: move |e: MouseEvent| {
                                                            e.stop_propagation();
                                                            show_delete_confirm.set(true);
                                                        },
                                                        if *is_deleting.read() { "Deleting..." } else { "Delete" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    })
                } else {
                    None
                },
            }
            div { class: "p-4 max-w-2xl mx-auto",
                if *is_loading.read() {
                    div { class: "animate-pulse space-y-6",
                        div { class: "aspect-square max-w-sm mx-auto bg-muted rounded-xl" }
                        div { class: "space-y-3",
                            div { class: "h-8 bg-muted rounded w-3/4 mx-auto" }
                            div { class: "h-4 bg-muted rounded w-1/2 mx-auto" }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-12 text-center",
                        div { class: "w-16 h-16 rounded-full bg-destructive/10 flex items-center justify-center mb-4",
                            span { class: "text-destructive text-2xl", "!" }
                        }
                        p { class: "text-lg font-medium text-destructive", "Failed to load station" }
                        p { class: "text-sm text-muted-foreground mt-1", "{err}" }
                        Link {
                            to: Route::RadioHome {},
                            class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            "Back to Stations"
                        }
                    }
                } else if let Some(s) = station.read().as_ref() {
                    div { class: "space-y-6",
                        div { class: "relative aspect-square max-w-sm mx-auto",
                            img {
                                src: s.thumbnail
                                    .clone()
                                    .unwrap_or_else(|| {
                                        nostrblue_protocol::identicon::shapes_data_url("radio")
                                    }),
                                alt: "{s.name}",
                                class: "w-full h-full object-cover rounded-xl shadow-lg",
                            }
                            if *is_playing.read() {
                                div { class: "absolute top-4 left-4 inline-flex items-center gap-1.5 px-2 py-1 rounded-full bg-red-500 text-white text-sm font-bold",
                                    span { class: "w-2 h-2 rounded-full bg-white animate-pulse" }
                                    "LIVE"
                                }
                            }
                            button {
                                class: "absolute inset-0 flex items-center justify-center bg-black/30 hover:bg-black/50 transition rounded-xl group",
                                onclick: {
                                    let play_station = s.clone();
                                    let stream_idx = *selected_stream_idx.read();
                                    move |_| {
                                        let player_state = MUSIC_PLAYER.read();
                                        if let Some(ref current) = player_state.current_track
                                            && current.id == play_station.coordinate && player_state.is_playing {
                                                drop(player_state);
                                                music_player::toggle_play();
                                                return;
                                            }
                                        drop(player_state);
                                        music_player::play_radio_station(
                                            &play_station,
                                            Some(stream_idx),
                                        );
                                    }
                                },
                                div {
                                    class: "w-20 h-20 rounded-full bg-primary flex items-center justify-center text-primary-foreground shadow-lg group-hover:scale-110 transition",
                                    if *is_playing.read() {
                                        icons::PauseIcon { class: "w-5 h-5" }
                                    } else {
                                        icons::PlayIcon { class: "w-5 h-5" }
                                    }
                                }
                            }
                        }
                        div { class: "text-center space-y-2",
                            h1 { class: "text-2xl font-bold", "{s.name}" }
                            if let Some(location) = s.location.as_ref().or(s.country_code.as_ref()) {
                                Link {
                                    to: Route::Maps {
                                        query: MapQuery::search(location.clone()).with_label(&s.name),
                                    },
                                    class: "inline-flex items-center gap-1 text-muted-foreground hover:text-primary hover:underline transition",
                                    icons::MapPinIcon { class: "w-3.5 h-3.5" }
                                    "{location}"
                                }
                            }
                            if let Some(obs_health) = health.read().as_ref() {
                                {
                                    let (badge_cls, label) = match obs_health.status.as_str() {
                                        "up" => ("bg-emerald-500/15 text-emerald-500", "Signal Online"),
                                        "degraded" => ("bg-amber-500/15 text-amber-500", "Signal Degraded"),
                                        "down" => ("bg-red-500/15 text-red-500", "Signal Down"),
                                        _ => ("bg-muted text-muted-foreground", "Signal Unknown"),
                                    };
                                    let score_pct = obs_health.score.round() as u32;
                                    let latency_label = obs_health
                                        .latency_ms
                                        .map(|ms| format!(" · {}ms", ms))
                                        .unwrap_or_default();
                                    rsx! {
                                        div { class: "flex flex-wrap items-center justify-center gap-2 pt-1",
                                            span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-xs font-medium {badge_cls}",
                                                "{label} · {score_pct}/100{latency_label}"
                                            }
                                            if obs_health.insecure {
                                                span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-xs bg-amber-500/15 text-amber-500",
                                                    "HTTP stream"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(track_line) = observed_track
                                .read()
                                .as_ref()
                                .and_then(|t| t.display_string())
                            {
                                p { class: "text-xs text-primary font-medium",
                                    "Now playing: {track_line}"
                                }
                            }
                            if !s.genres.is_empty() {
                                div { class: "flex flex-wrap justify-center gap-2 mt-3",
                                    for genre in s.genres.iter() {
                                        span { class: "px-3 py-1 bg-muted rounded-full text-sm",
                                            "{genre}"
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(desc) = s.description.as_ref() {
                            div { class: "bg-muted/50 rounded-lg p-4",
                                p { class: "text-sm text-muted-foreground", "{desc}" }
                            }
                        }
                        if s.streams.len() > 1 {
                            div { class: "space-y-2",
                                h3 { class: "text-sm font-medium text-muted-foreground",
                                    "Stream Quality"
                                }
                                div { class: "grid gap-2",
                                    for (idx , stream) in s.streams.iter().enumerate() {
                                        button {
                                            key: "{idx}",
                                            class: if *selected_stream_idx.read() == idx { "flex items-center justify-between p-3 rounded-lg border-2 border-primary bg-primary/10" } else { "flex items-center justify-between p-3 rounded-lg border border-border hover:border-primary/50 transition" },
                                            onclick: {
                                                let switch_station = s.clone();
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    selected_stream_idx.set(idx);
                                                    let is_this_station_active = MUSIC_PLAYER
                                                        .read()
                                                        .current_track
                                                        .as_ref()
                                                        .is_some_and(|cur| cur.id == switch_station.coordinate);
                                                    if is_this_station_active {
                                                        music_player::play_radio_station(
                                                            &switch_station,
                                                            Some(idx),
                                                        );
                                                    }
                                                }
                                            },
                                            div { class: "flex items-center gap-3",
                                                span { class: "font-medium",
                                                    "{stream.format.display_name()}"
                                                }
                                                if let Some(bitrate) = stream.bitrate() {
                                                    span { class: "text-sm text-muted-foreground",
                                                        "{bitrate} kbps"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2",
                                                if stream.url.trim().to_lowercase().starts_with("https://") {
                                                    span { class: "text-[10px] px-1.5 py-0.5 bg-emerald-500/15 text-emerald-500 rounded font-medium uppercase",
                                                        "HTTPS"
                                                    }
                                                } else if stream.url.trim().to_lowercase().starts_with("http://") {
                                                    span { class: "text-[10px] px-1.5 py-0.5 bg-amber-500/15 text-amber-500 rounded font-medium uppercase",
                                                        "HTTP"
                                                    }
                                                }
                                                if stream.is_primary {
                                                    span { class: "text-xs px-2 py-0.5 bg-primary/20 text-primary rounded-full",
                                                        "Primary"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(website) = s.website.as_ref().filter(|w| is_valid_http_url(w)) {
                            a {
                                href: "{website}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "flex items-center justify-center gap-2 w-full p-3 bg-muted rounded-lg hover:bg-muted/80 transition",
                                icons::ExternalLinkIcon { class: "w-4 h-4" }
                                "Visit Website"
                            }
                        }
                        div { class: "pt-4 flex gap-2",
                            {
                                let has_signer = *nostr_client::HAS_SIGNER.read();
                                let is_fav = crate::stores::audio::radio_favorites::is_favorite(
                                    &s.coordinate,
                                );
                                rsx! {
                                    button {
                                        class: if is_fav {
                                            "flex items-center justify-center gap-2 flex-1 p-3 bg-red-500/10 text-red-500 rounded-lg hover:bg-red-500/20 transition font-medium disabled:opacity-50 disabled:cursor-not-allowed"
                                        } else {
                                            "flex items-center justify-center gap-2 flex-1 p-3 bg-muted rounded-lg hover:bg-muted/80 transition font-medium disabled:opacity-50 disabled:cursor-not-allowed"
                                        },
                                        disabled: !has_signer,
                                        title: if has_signer { "Toggle favorite" } else { "Sign in to favorite stations" },
                                        onclick: {
                                            let fav_station = s.clone();
                                            let toast_api = toast;
                                            move |_| {
                                                let fav_station = fav_station.clone();
                                                spawn(async move {
                                                    match crate::stores::audio::radio_favorites::toggle_favorite(&fav_station).await {
                                                        Ok(true) => {
                                                            toast_api.success(
                                                                "Added to favorites".to_string(),
                                                                ToastOptions::new()
                                                                    .description(format!("{} saved to your favorite stations", fav_station.name))
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                        Ok(false) => {
                                                            toast_api.success(
                                                                "Removed from favorites".to_string(),
                                                                ToastOptions::new()
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                        Err(e) => {
                                                            toast_api.error(
                                                                "Error".to_string(),
                                                                ToastOptions::new()
                                                                    .description(format!("Failed to toggle favorite: {e}"))
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                    }
                                                });
                                            }
                                        },
                                        crate::components::icons::HeartIcon {
                                            class: "w-5 h-5".to_string(),
                                            filled: is_fav,
                                        }
                                        if is_fav { "Favorited" } else { "Favorite" }
                                    }
                                }
                            }
                            button {
                                class: "flex items-center justify-center gap-2 flex-1 p-3 bg-amber-500/10 text-amber-500 rounded-lg hover:bg-amber-500/20 transition font-medium",
                                onclick: {
                                    let zap_station = s.clone();
                                    move |_| {
                                        let music_track: MusicTrack = zap_station.clone().into();
                                        music_player::show_zap_dialog_for_track(Some(music_track));
                                    }
                                },
                                icons::ZapIcon { class: "w-5 h-5" }
                                "Zap"
                            }
                        }
                        div { class: "pt-6 border-t border-border space-y-4",
                            {
                                let comment_count = comments.read().len();
                                let has_signer = *nostr_client::HAS_SIGNER.read();
                                let station_for_comment = s.clone();
                                let toast_for_comment = toast;
                                rsx! {
                                    div { class: "flex items-center justify-between",
                                        h3 { class: "text-lg font-semibold",
                                            if comment_count > 0 {
                                                "Comments ({comment_count})"
                                            } else {
                                                "Comments"
                                            }
                                        }
                                    }
                                    if has_signer {
                                        form {
                                            class: "flex gap-2",
                                            onsubmit: move |e: Event<FormData>| {
                                                e.prevent_default();
                                                if *comment_submitting.read() {
                                                    return;
                                                }
                                                let body = comment_input.read().trim().to_string();
                                                if body.is_empty() {
                                                    return;
                                                }
                                                comment_submitting.set(true);
                                                let st = station_for_comment.clone();
                                                let toast_api = toast_for_comment;
                                                spawn(async move {
                                                    match publish_station_comment(&st, &body).await {
                                                        Ok(ev) => {
                                                            comment_input.set(String::new());
                                                            let mut next = comments.read().clone();
                                                            if !next.iter().any(|c| c.id == ev.id) {
                                                                next.push(ev);
                                                                comments.set(next);
                                                            }
                                                            toast_api.success(
                                                                "Comment posted".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)).permanent(false),
                                                            );
                                                        }
                                                        Err(err) => {
                                                            toast_api.error(
                                                                "Comment failed".to_string(),
                                                                ToastOptions::new().description(err).duration(Duration::from_secs(3)).permanent(false),
                                                            );
                                                        }
                                                    }
                                                    comment_submitting.set(false);
                                                });
                                            },
                                            input {
                                                r#type: "text",
                                                class: "flex-1 px-3 py-2 bg-muted border border-border rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                                placeholder: "Leave a comment about this station...",
                                                value: "{comment_input}",
                                                oninput: move |e| comment_input.set(e.value()),
                                            }
                                            button {
                                                r#type: "submit",
                                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium hover:bg-primary/90 transition disabled:opacity-50",
                                                disabled: *comment_submitting.read() || comment_input.read().trim().is_empty(),
                                                if *comment_submitting.read() { "Posting..." } else { "Post" }
                                            }
                                        }
                                    } else {
                                        div { class: "px-3.5 py-2.5 rounded-xl bg-muted/50 border border-border/60 text-xs text-muted-foreground",
                                            "Sign in with a Nostr account to join the live station chat."
                                        }
                                    }
                                    if *comments_loading.read() && comments.read().is_empty() {
                                        p { class: "text-sm text-muted-foreground py-4 text-center",
                                            "Loading comments..."
                                        }
                                    } else if comments.read().is_empty() {
                                        p { class: "text-sm text-muted-foreground py-4 text-center",
                                            "No comments yet. Be the first to share your thoughts!"
                                        }
                                    } else {
                                        div { class: "space-y-3",
                                            for comment_ev in comments.read().iter() {
                                                {
                                                    let pk_hex = comment_ev.pubkey.to_hex();
                                                    let profile = profiles::get_profile(&pk_hex);
                                                    let author_name = profile
                                                        .as_ref()
                                                        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                                        .unwrap_or_else(|| {
                                                            let short_end = pk_hex.len().min(8);
                                                            format!("{}...", &pk_hex[..short_end])
                                                        });
                                                    let avatar = profile.as_ref().and_then(|p| p.picture.clone());
                                                    let rel_time = crate::utils::time::format_relative_time(comment_ev.created_at);
                                                    let body = comment_ev.content.clone();
                                                    let comment_id = comment_ev.id.to_hex();
                                                    let profile_pk = PublicKey::from_hex(&pk_hex)
                                                        .ok()
                                                        .map(|_| pk_hex.clone());
                                                    rsx! {
                                                        div {
                                                            key: "{comment_id}",
                                                            class: "p-3 rounded-lg bg-muted/40 border border-border/60 space-y-1.5",
                                                            div { class: "flex items-center justify-between gap-2",
                                                                div { class: "flex items-center gap-2 min-w-0",
                                                                    UserAvatar {
                                                                        picture: avatar,
                                                                        name: author_name.clone(),
                                                                        class: "w-6 h-6 rounded-full".to_string(),
                                                                        disc_class: "bg-accent text-foreground text-[10px] font-bold".to_string(),
                                                                        alt: author_name.clone(),
                                                                        author_pubkey: profile_pk,
                                                                    }
                                                                    Link {
                                                                        to: Route::AddressViewer {
                                                                            address: crate::utils::nips::nip19_urls::profile_route_id(&pk_hex),
                                                                        },
                                                                        class: "text-sm font-medium truncate hover:underline hover:text-primary",
                                                                        "{author_name}"
                                                                    }
                                                                }
                                                                span { class: "text-xs text-muted-foreground shrink-0", "{rel_time}" }
                                                            }
                                                            p { class: "text-sm whitespace-pre-wrap break-words", "{body}" }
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
                }
            }
            if *show_share_modal.read() {
                if let Some(s) = station.read().as_ref() {
                    {
                        let naddr_val = crate::utils::audio::radio::station_share_naddr(s, &naddr);
                        rsx! {
                            ShareModal {
                                target: ShareTarget::content(
                                    s.name.clone(),
                                    format!("https://nostr.blue/radio/{}", naddr_val),
                                    ShareKind::RadioStation,
                                    s.thumbnail.clone(),
                                    None,
                                ),
                                on_close: move |_| show_share_modal.set(false),
                            }
                        }
                    }
                }
            }
            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: "Delete Station?".to_string(),
                    message: "This will publish a deletion request to your relays. There is no guarantee that all relays will honor this request or that the station will be permanently removed.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    on_confirm: move |_| {
                        show_delete_confirm.set(false);
                        is_deleting.set(true);
                        let (coord, event_id) = station
                            .read()
                            .as_ref()
                            .map(|s| (s.coordinate.clone(), Some(s.event_id.clone())))
                            .unwrap_or_default();
                        let toast_api = toast;
                        let nav_clone = nav;
                        spawn(async move {
                            match delete_radio_station_with_event_id(&coord, event_id.as_deref()).await {
                                Ok(_) => {
                                    toast_api.success(
                                        "Deletion requested".to_string(),
                                        ToastOptions::new()
                                            .description("A deletion request has been sent to your relays")
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    );
                                    nav_clone.push(Route::RadioHome {});
                                }
                                Err(e) => {
                                    toast_api.error(
                                        "Error".to_string(),
                                        ToastOptions::new()
                                            .description(format!("Failed to delete: {e}"))
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    );
                                }
                            }
                            is_deleting.set(false);
                        });
                    },
                    on_cancel: move |_| {
                        show_delete_confirm.set(false);
                    },
                }
            }
        }
    }
}
