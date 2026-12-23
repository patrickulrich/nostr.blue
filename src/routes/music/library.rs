use crate::components::{icons, TrackCard, TrackCardSkeleton};
use crate::routes::Route;
use crate::services::podcast_index;
use crate::services::wavlake::WavlakeAPI;
use crate::stores::audio::podcast_favorites;
use crate::stores::auth_store;
use crate::stores::music_library::{self, MusicLibraryItem};
use crate::stores::music_player::MusicTrack;
use crate::stores::nostr_client;
use crate::stores::nostr_music::{self, TrackSource};
use crate::stores::relay;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Filter, FromBech32, Kind, PublicKey};
use nostrblue_protocol::audio::pc20_favorites::Pc20Medium;
use std::collections::HashMap;
use std::sync::Arc;

/// Library tab — shows the user's saved tracks (NIP-51 `kind 30003` music-library),
/// cross-app Podcasting 2.0 `kind 10333` favorited music albums & playlists, and
/// offline downloaded music (accessible even when signed out!).
#[component]
pub fn MusicLibrarySection() -> Element {
    let is_authenticated = auth_store::is_authenticated();
    let items = use_memo(music_library::get_items);
    let pc20_music_guids = use_memo(|| podcast_favorites::favorite_feed_guids(Pc20Medium::Music));
    let pc20_playlist_guids =
        use_memo(|| podcast_favorites::favorite_feed_guids(Pc20Medium::MusicPlaylist));
    let mut show_downloads = use_signal(|| !is_authenticated);

    // Kick off library & kind 10333 fetch once client, signer, and user relays are ready.
    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *relay::USER_RELAYS_APPLIED.read();
        let loaded = music_library::MUSIC_LIBRARY.read().loaded;
        let loading = music_library::MUSIC_LIBRARY.read().loading;
        if client_ready && has_signer && relays_applied && !loaded && !loading {
            spawn(async move {
                if let Err(e) = music_library::fetch_music_library().await {
                    log::error!("Failed to fetch music library: {}", e);
                }
            });
        }
        let pc20_loaded = podcast_favorites::PC20_FAVORITES.read().loaded;
        let pc20_loading = podcast_favorites::PC20_FAVORITES.read().loading;
        if client_ready && has_signer && relays_applied && !pc20_loaded && !pc20_loading {
            spawn(async move {
                let _ = podcast_favorites::fetch_favorites().await;
            });
        }
    });

    // Batched hydration of ALL saved library tracks (eliminates N+1 relay/HTTP calls).
    let hydrated_map = use_resource(move || {
        let current_items = items();
        let client_ready = nostr_client::get_client().is_some();
        let has_signer = nostr_client::has_signer();
        async move {
            let map = hydrate_library_batch(&current_items, client_ready, has_signer).await;
            #[cfg(feature = "android_auto")]
            if !map.is_empty() {
                let mut tracks: Vec<MusicTrack> = current_items
                    .iter()
                    .filter_map(|it| map.get(&it.key()).cloned())
                    .take(100)
                    .collect();
                crate::stores::downloads::resolver::rewrite_playlist(&mut tracks);
                if let Ok(json) = serde_json::to_string(&tracks) {
                    std::mem::drop(tokio::task::spawn_blocking(move || {
                        let _ = crate::platform::android_media::save_browse_cache(
                            "music_library",
                            &json,
                        );
                    }));
                }
            }
            map
        }
    });

    // Batched resolution of kind 10333 favorited music albums & musicL playlists.
    let pc20_feeds = use_resource(move || {
        let mut guids = pc20_music_guids();
        guids.extend(pc20_playlist_guids());
        let has_signer = nostr_client::has_signer();
        async move {
            if !has_signer || guids.is_empty() {
                return Vec::<podcast_index::PodcastFeed>::new();
            }
            match podcast_index::get_podcasts_batch_by_guid(&guids).await {
                Ok(map) => guids.into_iter().filter_map(|g| map.get(&g).cloned()).collect(),
                Err(_) => Vec::new(),
            }
        }
    });

    let downloads_active = *show_downloads.read();
    let saved_items = items();
    let is_loading = music_library::is_loading();

    if !is_authenticated {
        return rsx! {
            div { class: "space-y-6",
                div { class: "flex items-center justify-between gap-2 py-2",
                    span { class: "text-sm text-muted-foreground", "Offline Downloads" }
                    crate::components::downloads::DownloadedFilterChip {
                        active: true,
                        ontoggle: move |_| {},
                    }
                }
                crate::components::downloads::DownloadedMusicList {}
                div { class: "text-center py-8 border border-border rounded-xl bg-card/60 space-y-2",
                    h3 { class: "text-base font-semibold", "Sign in to sync your cloud library" }
                    p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                        "Save tracks, albums, and playlists across devices with Nostr (kind 30003 & kind 10333)."
                    }
                }
            }
        };
    }

    if downloads_active {
        return rsx! {
            div { class: "space-y-4",
                div { class: "flex items-center justify-between gap-2 py-2",
                    span { class: "text-sm text-muted-foreground", "Offline Music" }
                    crate::components::downloads::DownloadedFilterChip {
                        active: true,
                        ontoggle: move |_| show_downloads.set(false),
                    }
                }
                crate::components::downloads::DownloadedMusicList {}
            }
        };
    }

    let pc20_resolved = pc20_feeds.read().clone().unwrap_or_default();

    if is_loading && saved_items.is_empty() && pc20_resolved.is_empty() {
        return rsx! {
            div { class: "space-y-4",
                div { class: "flex items-center justify-end py-2",
                    crate::components::downloads::DownloadedFilterChip {
                        active: false,
                        ontoggle: move |_| show_downloads.set(true),
                    }
                }
                div { class: "space-y-1",
                    for i in 0..6 {
                        TrackCardSkeleton { key: "{i}" }
                    }
                }
            }
        };
    }

    if saved_items.is_empty() && pc20_resolved.is_empty() {
        return rsx! {
            div { class: "space-y-4",
                div { class: "flex items-center justify-end py-2",
                    crate::components::downloads::DownloadedFilterChip {
                        active: false,
                        ontoggle: move |_| show_downloads.set(true),
                    }
                }
                div { class: "text-center py-16 space-y-4",
                    div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                        icons::MusicIcon { class: "w-6 h-6" }
                    }
                    h3 { class: "text-lg font-semibold", "Your library is empty" }
                    p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                        "Tap the + button on any track or follow a V4V album to build your library."
                    }
                }
            }
        };
    }

    let hydrated = hydrated_map.read().clone().unwrap_or_default();
    let full_playlist: Arc<Vec<MusicTrack>> = Arc::new(
        saved_items
            .iter()
            .filter_map(|item| hydrated.get(&item.key()).cloned())
            .collect(),
    );

    rsx! {
        div { class: "space-y-6",
            div { class: "flex items-center justify-between gap-2 py-2",
                span { class: "text-sm text-muted-foreground",
                    "{saved_items.len()} saved track(s)"
                    if !pc20_resolved.is_empty() {
                        " · {pc20_resolved.len()} followed album(s)"
                    }
                }
                crate::components::downloads::DownloadedFilterChip {
                    active: false,
                    ontoggle: move |_| show_downloads.set(true),
                }
            }

            if !pc20_resolved.is_empty() {
                div { class: "space-y-2",
                    h3 { class: "text-sm font-semibold text-muted-foreground uppercase tracking-wider",
                        "Followed V4V Albums & Playlists (Kind 10333)"
                    }
                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-3",
                        for feed in pc20_resolved.iter() {
                            Link {
                                key: "{feed.id}",
                                to: Route::MusicRssAlbum { feed_id: feed.id },
                                class: "group rounded-xl border border-border bg-card overflow-hidden hover:border-primary/50 transition",
                                div { class: "aspect-square bg-muted overflow-hidden",
                                    if let Some(img) = feed.get_image() {
                                        img {
                                            src: "{img}",
                                            alt: "{feed.title}",
                                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                            loading: "lazy",
                                            referrerpolicy: "no-referrer",
                                        }
                                    } else {
                                        div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                            icons::MusicIcon { class: "w-10 h-10" }
                                        }
                                    }
                                }
                                div { class: "p-2.5",
                                    div { class: "text-sm font-medium truncate", "{feed.title}" }
                                    if let Some(ref author) = feed.author {
                                        div { class: "text-xs text-muted-foreground truncate", "{author}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !saved_items.is_empty() {
                div { class: "divide-y divide-border/50",
                    for item in saved_items.iter() {
                        {
                            let key = item.key();
                            if let Some(track) = hydrated.get(&key) {
                                rsx! {
                                    TrackCard {
                                        key: "{key}",
                                        track: track.clone(),
                                        show_album: true,
                                        show_sats: true,
                                        playlist: Some(full_playlist.clone()),
                                    }
                                }
                            } else if hydrated_map.read().is_none() {
                                rsx! {
                                    TrackCardSkeleton { key: "{key}" }
                                }
                            } else if let Some(fallback) = fallback_track(item) {
                                rsx! {
                                    TrackCard {
                                        key: "{key}",
                                        track: fallback,
                                        show_album: true,
                                        show_sats: false,
                                        playlist: None,
                                    }
                                }
                            } else {
                                rsx! {
                                    div {
                                        key: "{key}",
                                        class: "py-3 px-2 flex items-center justify-between text-xs text-muted-foreground",
                                        span { class: "truncate", "Unavailable track ({key})" }
                                        button {
                                            r#type: "button",
                                            class: "px-2 py-1 rounded hover:bg-destructive/10 hover:text-destructive transition",
                                            onclick: {
                                                let remove_key = key.clone();
                                                move |_| {
                                                    let k = remove_key.clone();
                                                    spawn(async move {
                                                        let _ = music_library::remove_track(&k).await;
                                                    });
                                                }
                                            },
                                            "Remove"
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

/// Batch-hydrate all saved music library items with grouped Nostr filters and
/// concurrent HTTP lookups (eliminates N+1 relay/API storms).
async fn hydrate_library_batch(
    items: &[MusicLibraryItem],
    client_ready: bool,
    has_signer: bool,
) -> HashMap<String, MusicTrack> {
    let mut out: HashMap<String, MusicTrack> = HashMap::new();
    if items.is_empty() {
        return out;
    }

    // 1. Batched Nostr music tracks (kind 36787).
    let mut nostr_coords: Vec<(String, String)> = Vec::new();
    let mut radio_coords: Vec<(String, String)> = Vec::new();
    let mut legacy_pod_coords: Vec<(String, String)> = Vec::new();
    let mut f4_event_ids: Vec<String> = Vec::new();
    let mut http_items: Vec<MusicLibraryItem> = Vec::new();

    for item in items {
        match &item.source {
            TrackSource::Nostr { pubkey, d_tag, .. } => {
                nostr_coords.push((pubkey.clone(), d_tag.clone()));
            }
            TrackSource::Radio { pubkey, d_tag, .. } => {
                radio_coords.push((pubkey.clone(), d_tag.clone()));
            }
            TrackSource::NostrPodcast { pubkey, addr, .. } => match addr {
                crate::stores::nostr_music::PodcastAddr::Legacy { d_tag, .. } => {
                    legacy_pod_coords.push((pubkey.clone(), d_tag.clone()));
                }
                crate::stores::nostr_music::PodcastAddr::F4 { event_id } => {
                    f4_event_ids.push(event_id.clone());
                }
            },
            _ => http_items.push(item.clone()),
        }
    }

    if client_ready && !nostr_coords.is_empty() {
        let fetched = nostr_music::fetch_nostr_tracks_batch(&nostr_coords).await;
        for (coord, track) in fetched {
            out.insert(coord, track.into());
        }
    }

    // 2. Batched Radio stations (kind 31237) + Nostr podcast episodes (kind 30054 / kind 54).
    if client_ready && (!radio_coords.is_empty() || !legacy_pod_coords.is_empty() || !f4_event_ids.is_empty()) {
        let mut filters: Vec<Filter> = Vec::new();
        for (kind_num, coords) in [(31237u16, &radio_coords), (30054u16, &legacy_pod_coords)] {
            let mut by_author: HashMap<String, Vec<String>> = HashMap::new();
            for (pk, d) in coords {
                by_author.entry(pk.clone()).or_default().push(d.clone());
            }
            for (pk_hex, mut d_tags) in by_author {
                d_tags.sort();
                d_tags.dedup();
                if let Ok(pk) = PublicKey::from_hex(&pk_hex).or_else(|_| PublicKey::from_bech32(&pk_hex)) {
                    filters.push(
                        Filter::new()
                            .kind(Kind::from(kind_num))
                            .author(pk)
                            .identifiers(d_tags),
                    );
                }
            }
        }
        let parsed_ids: Vec<EventId> = f4_event_ids
            .iter()
            .filter_map(|hex| EventId::from_hex(hex).ok())
            .collect();
        if !parsed_ids.is_empty() {
            filters.push(Filter::new().ids(parsed_ids));
        }
        if !filters.is_empty()
            && let Ok(events) = nostr_client::fetch(
                nostr_client::FetchTarget::Auto(filters),
                nostr_client::FetchProfile::Std,
            )
            .await
        {
            for ev in events {
                match ev.kind.as_u16() {
                    31237 => {
                        if let Ok(station) = crate::utils::radio::RadioStation::from_event(&ev) {
                            let key = station.coordinate.clone();
                            out.insert(key, MusicTrack::from(station));
                        }
                    }
                    30054 | 54 => {
                        if let Ok(ep) = nostrblue_protocol::audio::podcast::parse_podcast_episode(&ev)
                        {
                            let key = if ev.kind.as_u16() == 54 {
                                ep.event_id.clone()
                            } else {
                                ep.coordinate.clone()
                            };
                            let display =
                                crate::stores::audio::podcast_episode::DisplayEpisode::from_nostr_episode(
                                    &ep,
                                    "Nostr Podcast",
                                    ep.image.as_deref(),
                                );
                            out.insert(key, display.to_music_track());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. Concurrent HTTP hydration for Wavlake, RSS Music, and RSS Podcast items.
    let futs = http_items.into_iter().map(|item| async move {
        let key = item.key();
        let resolved = hydrate_http_item(&item, has_signer).await;
        (key, resolved)
    });
    for (key, maybe_track) in futures::future::join_all(futs).await {
        if let Some(track) = maybe_track {
            out.insert(key, track);
        }
    }

    // Ensure any track already downloaded locally is resolvable even offline.
    for item in items {
        let key = item.key();
        if !out.contains_key(&key)
            && let Some(dl) = crate::stores::downloads::store::DOWNLOADS
                .peek()
                .items
                .iter()
                .find(|d| d.track.id == item.track_id || music_library::track_key(&d.track) == key)
        {
            out.insert(key, dl.track.clone());
        }
    }

    out
}

async fn hydrate_http_item(item: &MusicLibraryItem, has_signer: bool) -> Option<MusicTrack> {
    match &item.source {
        TrackSource::Wavlake { .. } => {
            let api = WavlakeAPI::new();
            match api.get_track(&item.track_id).await {
                Ok(wt) => Some(wt.into()),
                Err(_) => fallback_track(item),
            }
        }
        TrackSource::RssMusic { episode_id, .. } => {
            if !has_signer {
                return fallback_track(item);
            }
            match podcast_index::get_episode_by_id(*episode_id).await {
                Ok(ep) => {
                    let feed = if let Some(fid) = ep.feed_id {
                        podcast_index::get_podcast_by_id(fid).await.ok()
                    } else {
                        None
                    }
                    .unwrap_or_else(|| podcast_index::PodcastFeed {
                        id: ep.feed_id.unwrap_or(0),
                        title: ep.feed_title.clone().unwrap_or_default(),
                        url: ep.feed_url.clone().unwrap_or_default(),
                        image: ep.feed_image.clone(),
                        podcast_guid: ep.podcast_guid.clone(),
                        ..Default::default()
                    });
                    Some(MusicTrack::from_rss_music_track(&ep, &feed, None))
                }
                Err(_) => fallback_track(item),
            }
        }
        TrackSource::RssPodcast { episode_guid, .. } => {
            if !has_signer {
                return fallback_track(item);
            }
            match podcast_index::get_episode_by_guid(episode_guid, None).await {
                Ok((ep, feed_opt)) => {
                    let feed = feed_opt.unwrap_or_else(|| podcast_index::PodcastFeed {
                        id: ep.feed_id.unwrap_or(0),
                        title: ep.feed_title.clone().unwrap_or_default(),
                        url: ep.feed_url.clone().unwrap_or_default(),
                        image: ep.feed_image.clone(),
                        podcast_guid: ep.podcast_guid.clone(),
                        ..Default::default()
                    });
                    Some(
                        crate::stores::audio::podcast_episode::DisplayEpisode::from_podcast_index_episode(&ep, &feed)
                            .to_music_track(),
                    )
                }
                Err(_) => fallback_track(item),
            }
        }
        _ => fallback_track(item),
    }
}

/// Build a minimal, possibly non-playable `MusicTrack` from cached display
/// fields (used when the source API can't be reached for an item).
fn fallback_track(item: &MusicLibraryItem) -> Option<MusicTrack> {
    let title = item.title.clone()?;
    Some(MusicTrack {
        id: item.track_id.clone(),
        title,
        artist: item.artist.clone().unwrap_or_default(),
        album: None,
        media_url: String::new(),
        album_art_url: item.album_art_url.clone(),
        artist_art_url: None,
        duration: None,
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source: item.source.clone(),
        msat_total: None,
        created_at: None,
        is_podcast: false,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    })
}
