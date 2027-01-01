//! Audio vertical (Music, Podcasts 2.0, Radio, persistent audio player)
//! route wrappers and coarse `wasm-split` boundary.
//!
//! All `/music/*`, `/podcast/*`, `/radio/*` routes, audio viewers, the
//! persistent bottom player, and `MusicZapDialog` dispatch through a single
//! `AUDIO_LOADER` split module (`module = "audio"`).

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static AUDIO_CHUNK_INIT: Once = Once::new();

fn ensure_audio_chunk_initialized() {
    AUDIO_CHUNK_INIT.call_once(|| {
        nostrblue_audio::init();
        nostrblue_audio::stores::audio::music_player::init_player();
        nostrblue_audio::stores::downloads::store::init_downloads();
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_audio::stores::audio::music_player::reset();
            #[cfg(feature = "podcasts")]
            nostrblue_audio::stores::audio::podcast_subscription::reset();
            nostrblue_audio::stores::audio::podcast_favorites::reset();
            nostrblue_audio::stores::audio::music_library::reset();
            nostrblue_audio::stores::audio::nostr_music::clear_caches();
            nostrblue_audio::stores::audio::radio_favorites::reset();
            nostrblue_audio::stores::audio::v4v_stream::reset();
        });
    });
}

#[cfg(test)]
pub fn ensure_audio_chunk_initialized_for_test() {
    ensure_audio_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum AudioChunkArgs {
    EnsureInit,
    MusicHome,
    MusicTracks,
    MusicAlbums,
    MusicArtists,
    MusicPlaylists,
    MusicRadio,
    MusicLeaderboard,
    MusicArtist { artist_id: String },
    MusicAlbum { album_id: String },
    MusicSearch { q: String },
    MusicTrackNew,
    MusicPlaylistNew,
    MusicRssAlbum { feed_id: u64 },
    MusicRssArtist { artist: String },
    MusicTrackDetail { track_id: String, t: Option<u64> },
    #[cfg(feature = "podcasts")]
    PodcastHome,
    #[cfg(feature = "podcasts")]
    PodcastTrending,
    #[cfg(feature = "podcasts")]
    PodcastEpisodeNew,
    #[cfg(feature = "podcasts")]
    PodcastRssFeedDetail { podcast_id: String },
    #[cfg(feature = "podcasts")]
    PodcastRssEpisodeDetail {
        podcast_id: String,
        episode_id: String,
        t: Option<u64>,
    },
    RadioHome,
    RadioStationNew { edit_naddr: Option<String> },
    MusicTrackViewer { track_id: String },
    PlaylistViewer { naddr: String },
    PlaylistBody { event: Box<NostrEvent> },
    #[cfg(feature = "podcasts")]
    PodcastNostrViewer { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastEpisodeViewer { naddr: String, t: Option<u64> },
    RadioViewer { naddr: String },
    PersistentMusicPlayer,
    MusicZapDialog,
    SettingsDownloads,
    RadioCardFromEvent { event: Box<NostrEvent>, naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastShowCardFromEvent { event: Box<NostrEvent>, naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastEpisodeCardFromEvent { event: Box<NostrEvent>, naddr: String },
    #[cfg(feature = "podcasts")]
    RssPodcastEpisodeEmbed { podcast_id: String, episode_id: String },
    #[cfg(feature = "podcasts")]
    RssPodcastShowEmbed { podcast_id: String },
    RssMusicAlbumEmbed { feed_id: String },
    MusicTrackEmbed { track_id: String },
    MusicAlbumEmbed { album_id: String },
}

fn render_audio_chunk(args: AudioChunkArgs) -> Element {
    ensure_audio_chunk_initialized();
    match args {
        AudioChunkArgs::EnsureInit => rsx! {},
        AudioChunkArgs::MusicHome => rsx! { nostrblue_audio::routes::music::MusicHome {} },
        AudioChunkArgs::MusicTracks => rsx! { nostrblue_audio::routes::music::MusicTracks {} },
        AudioChunkArgs::MusicAlbums => rsx! { nostrblue_audio::routes::music::MusicAlbums {} },
        AudioChunkArgs::MusicArtists => rsx! { nostrblue_audio::routes::music::MusicArtists {} },
        AudioChunkArgs::MusicPlaylists => {
            rsx! { nostrblue_audio::routes::music::MusicPlaylists {} }
        }
        AudioChunkArgs::MusicRadio => rsx! { nostrblue_audio::routes::music::MusicRadio {} },
        AudioChunkArgs::MusicLeaderboard => {
            rsx! { nostrblue_audio::routes::music::MusicLeaderboard {} }
        }
        AudioChunkArgs::MusicArtist { artist_id } => {
            rsx! { nostrblue_audio::routes::music::MusicArtist { artist_id } }
        }
        AudioChunkArgs::MusicAlbum { album_id } => {
            rsx! { nostrblue_audio::routes::music::MusicAlbum { album_id } }
        }
        AudioChunkArgs::MusicSearch { q } => {
            rsx! { nostrblue_audio::routes::music::MusicSearch { q } }
        }
        AudioChunkArgs::MusicTrackNew => rsx! { nostrblue_audio::routes::music::MusicTrackNew {} },
        AudioChunkArgs::MusicPlaylistNew => {
            rsx! { nostrblue_audio::routes::music::MusicPlaylistNew {} }
        }
        AudioChunkArgs::MusicRssAlbum { feed_id } => {
            rsx! { nostrblue_audio::routes::music::MusicRssAlbum { feed_id } }
        }
        AudioChunkArgs::MusicRssArtist { artist } => {
            rsx! { nostrblue_audio::routes::music::MusicRssArtist { artist } }
        }
        AudioChunkArgs::MusicTrackDetail { track_id, t } => {
            rsx! { nostrblue_audio::routes::music::MusicTrackDetail { track_id, t } }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastHome => rsx! { nostrblue_audio::routes::podcast::PodcastHome {} },
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastTrending => {
            rsx! { nostrblue_audio::routes::podcast::PodcastTrending {} }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastEpisodeNew => {
            rsx! { nostrblue_audio::routes::podcast::PodcastEpisodeNew {} }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastRssFeedDetail { podcast_id } => {
            rsx! { nostrblue_audio::routes::podcast::PodcastRssFeedDetail { podcast_id } }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastRssEpisodeDetail {
            podcast_id,
            episode_id,
            t,
        } => {
            rsx! { nostrblue_audio::routes::podcast::PodcastRssEpisodeDetail { podcast_id, episode_id, t } }
        }
        AudioChunkArgs::RadioHome => rsx! { nostrblue_audio::routes::radio::RadioHome {} },
        AudioChunkArgs::RadioStationNew { edit_naddr } => {
            rsx! { nostrblue_audio::routes::radio::RadioStationNew { edit_naddr } }
        }
        AudioChunkArgs::MusicTrackViewer { track_id } => {
            rsx! { nostrblue_audio::components::viewers::music_track_viewer::MusicTrackViewer { track_id } }
        }
        AudioChunkArgs::PlaylistViewer { naddr } => {
            rsx! { nostrblue_audio::components::viewers::playlist_viewer::PlaylistViewer { naddr } }
        }
        AudioChunkArgs::PlaylistBody { event } => {
            if let Ok(playlist) =
                nostrblue_audio::stores::audio::nostr_music::parse_playlist_event(&event)
            {
                rsx! {
                    div { class: "p-4",
                        nostrblue_audio::components::viewers::playlist_viewer::PlaylistBody { playlist }
                    }
                }
            } else {
                rsx! {}
            }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastNostrViewer { naddr } => {
            rsx! { nostrblue_audio::components::viewers::podcast_nostr_viewer::PodcastNostrViewer { naddr } }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastEpisodeViewer { naddr, t } => {
            rsx! { nostrblue_audio::components::viewers::podcast_episode_viewer::PodcastEpisodeViewer { naddr, t } }
        }
        AudioChunkArgs::RadioViewer { naddr } => {
            rsx! { nostrblue_audio::components::viewers::radio_viewer::RadioViewer { naddr } }
        }
        AudioChunkArgs::PersistentMusicPlayer => {
            rsx! { nostrblue_audio::components::music::PersistentMusicPlayer {} }
        }
        AudioChunkArgs::MusicZapDialog => {
            rsx! { nostrblue_audio::components::music::MusicZapDialog {} }
        }
        AudioChunkArgs::SettingsDownloads => {
            rsx! { crate::routes::settings::settings_downloads::SettingsDownloads {} }
        }
        AudioChunkArgs::RadioCardFromEvent { event, naddr } => {
            match nostrblue_audio::utils::audio::radio::RadioStation::from_event(&event) {
                Ok(station) => {
                    rsx! { nostrblue_audio::components::music::radio_card::RadioCard { station } }
                }
                Err(_) => {
                    rsx! {
                        Link {
                            to: crate::routes::Route::RadioStation { naddr },
                            class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                            crate::components::icons::RssIcon { class: "w-4 h-4" }
                            "View Radio Station"
                        }
                    }
                }
            }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastShowCardFromEvent { event, naddr } => {
            match crate::utils::podcast::parse_any_podcast_metadata(&event) {
                Ok(metadata) => {
                    let show =
                        nostrblue_audio::components::podcast::show_card::PodcastShow::from_nostr_metadata(
                            &metadata,
                        );
                    rsx! {
                        nostrblue_audio::components::podcast::show_card::PodcastShowCard {
                            show,
                            compact: true,
                        }
                    }
                }
                Err(_) => {
                    rsx! {
                        Link {
                            to: crate::routes::Route::PodcastNostrDetail { naddr },
                            class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                            crate::components::icons::MusicIcon { class: "w-4 h-4" }
                            "View Podcast"
                        }
                    }
                }
            }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::PodcastEpisodeCardFromEvent { event, naddr } => {
            match crate::utils::podcast::parse_any_episode(&event) {
                Ok(episode) => {
                    let display_episode =
                        nostrblue_audio::components::podcast::episode_card::DisplayEpisode::from_nostr_episode(
                            &episode,
                            "Podcast Episode",
                            None,
                        );
                    rsx! {
                        nostrblue_audio::components::podcast::episode_card::PodcastEpisodeCard {
                            episode: display_episode,
                            show_description: false,
                        }
                    }
                }
                Err(_) => {
                    rsx! {
                        Link {
                            to: crate::routes::Route::PodcastNostrEpisodeDetail { naddr, t: None },
                            class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                            crate::components::icons::MusicIcon { class: "w-4 h-4" }
                            "View Episode"
                        }
                    }
                }
            }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::RssPodcastEpisodeEmbed {
            podcast_id,
            episode_id,
        } => {
            rsx! { RssPodcastEpisodeEmbedInner { podcast_id, episode_id } }
        }
        #[cfg(feature = "podcasts")]
        AudioChunkArgs::RssPodcastShowEmbed { podcast_id } => {
            rsx! { RssPodcastShowEmbedInner { podcast_id } }
        }
        AudioChunkArgs::RssMusicAlbumEmbed { feed_id } => {
            rsx! { RssMusicAlbumEmbedInner { feed_id } }
        }
        AudioChunkArgs::MusicTrackEmbed { track_id } => {
            rsx! { MusicTrackEmbedInner { track_id } }
        }
        AudioChunkArgs::MusicAlbumEmbed { album_id } => {
            rsx! { MusicAlbumEmbedInner { album_id } }
        }
    }
}

fn audio_embed_skeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-4 bg-muted border border-border rounded-lg animate-pulse",
            div { class: "w-12 h-12 bg-muted-foreground/30 rounded-lg shrink-0" }
            div { class: "flex-1 min-w-0",
                div { class: "h-4 bg-muted-foreground/30 rounded w-3/4 mb-2" }
                div { class: "h-3 bg-muted-foreground/20 rounded w-1/2" }
            }
        }
    }
}

fn audio_embed_compact_card(
    image: Option<&str>,
    title: &str,
    subtitle: &str,
    on_play: impl FnMut(MouseEvent) + 'static,
) -> Element {
    let image = image.map(str::to_string);
    let title = title.to_string();
    let subtitle = subtitle.to_string();
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-center gap-3 p-3 border border-border rounded-lg bg-card hover:bg-accent/10 transition",
                div { class: "w-12 h-12 rounded bg-muted shrink-0 overflow-hidden",
                    if let Some(ref img) = image {
                        img {
                            src: "{img}",
                            alt: "{title}",
                            class: "w-full h-full object-cover",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center",
                            crate::components::icons::MusicIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    p { class: "font-medium text-sm truncate", "{title}" }
                    p { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
                }
                button {
                    class: "shrink-0 w-9 h-9 rounded-full bg-primary text-primary-foreground flex items-center justify-center hover:bg-primary/90 transition",
                    onclick: on_play,
                    crate::components::icons::PlayIcon { class: "w-4 h-4" }
                }
            }
        }
    }
}

fn audio_embed_error_card(err: &str, label: &str, route: crate::routes::Route) -> Element {
    rsx! {
        div { class: "my-2 p-3 border border-border rounded-lg bg-card",
            p { class: "text-sm text-muted-foreground mb-2", "{err}" }
            Link {
                to: route,
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                crate::components::icons::MusicIcon { class: "w-4 h-4" }
                "View {label}"
            }
        }
    }
}

#[cfg(feature = "podcasts")]
#[component]
fn RssPodcastEpisodeEmbedInner(podcast_id: String, episode_id: String) -> Element {
    use crate::services::podcast_index;
    use nostrblue_audio::components::podcast::episode_card::{DisplayEpisode, PodcastEpisodeCard};

    let podcast_id_for_link = podcast_id.clone();
    let episode_id_for_link = episode_id.clone();
    let resource: Resource<Result<DisplayEpisode, String>> = use_resource(move || {
        let podcast_id = podcast_id.clone();
        let episode_id = episode_id.clone();
        async move {
            let decoded_episode_id = urlencoding::decode(&episode_id)
                .map(|s| s.into_owned())
                .unwrap_or(episode_id);
            let feed_id = podcast_id
                .parse::<u64>()
                .map_err(|_| "Invalid podcast ID format".to_string())?;
            let create_minimal_feed =
                |ep: &podcast_index::Episode, feed_id: u64| -> podcast_index::PodcastFeed {
                    podcast_index::PodcastFeed {
                        id: feed_id,
                        title: ep.feed_title.clone().unwrap_or_default(),
                        url: ep.feed_url.clone().unwrap_or_default(),
                        original_url: None,
                        link: None,
                        description: None,
                        author: None,
                        owner_name: None,
                        image: ep.feed_image.clone(),
                        artwork: None,
                        language: None,
                        itunes_id: None,
                        podcast_guid: ep.podcast_guid.clone(),
                        categories: None,
                        episode_count: None,
                        trending_score: None,
                        value: None,
                        ..Default::default()
                    }
                };
            if let Ok(ep_id) = decoded_episode_id.parse::<u64>() {
                if let Ok(ep) = podcast_index::get_episode_by_id(ep_id).await {
                    let feed = podcast_index::get_podcast_by_id(feed_id)
                        .await
                        .unwrap_or_else(|e| {
                            log::warn!("Feed fetch failed but episode found: {}", e);
                            create_minimal_feed(&ep, feed_id)
                        });
                    return Ok(DisplayEpisode::from_podcast_index_episode(&ep, &feed));
                }
            } else if let Ok((ep, feed_opt)) =
                podcast_index::get_episode_by_guid(&decoded_episode_id, None).await
                && ep.feed_id == Some(feed_id)
            {
                let feed = match feed_opt {
                    Some(f) => f,
                    None => podcast_index::get_podcast_by_id(feed_id)
                        .await
                        .unwrap_or_else(|_| create_minimal_feed(&ep, feed_id)),
                };
                return Ok(DisplayEpisode::from_podcast_index_episode(&ep, &feed));
            }
            let feed = podcast_index::get_podcast_by_id(feed_id)
                .await
                .map_err(|e| format!("Failed to fetch podcast: {}", e))?;
            const MAX_PAGES: u32 = 5;
            const PAGE_SIZE: u32 = 100;
            for page in 0..MAX_PAGES {
                let fetch_count = PAGE_SIZE * (page + 1);
                let episodes =
                    podcast_index::get_episodes_by_feed_id(feed_id, Some(fetch_count), None)
                        .await
                        .map_err(|e| format!("Failed to fetch episodes: {}", e))?;
                let start_idx = if page == 0 {
                    0
                } else {
                    (PAGE_SIZE * page) as usize
                };
                let episodes_to_check = if start_idx < episodes.len() {
                    &episodes[start_idx..]
                } else {
                    break;
                };
                if let Some(ep) = episodes_to_check
                    .iter()
                    .find(|e| e.id.to_string() == decoded_episode_id)
                {
                    return Ok(DisplayEpisode::from_podcast_index_episode(ep, &feed));
                }
                if episodes.len() < fetch_count as usize {
                    break;
                }
            }
            Err(format!(
                "Episode not found (searched {} episodes)",
                MAX_PAGES * PAGE_SIZE,
            ))
        }
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => audio_embed_skeleton(),
                Some(Err(err)) => rsx! {
                    div { class: "p-3 border border-border rounded-lg bg-card",
                        p { class: "text-sm text-muted-foreground mb-2", "{err}" }
                        Link {
                            to: crate::routes::Route::PodcastRssEpisodeDetail {
                                podcast_id: podcast_id_for_link.clone(),
                                episode_id: episode_id_for_link.clone(),
                                t: None,
                            },
                            class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                            crate::components::icons::MusicIcon { class: "w-4 h-4" }
                            "View Episode"
                        }
                    }
                },
                Some(Ok(display)) => rsx! {
                    PodcastEpisodeCard { episode: display.clone(), show_description: false }
                },
            }
        }
    }
}

#[cfg(feature = "podcasts")]
#[component]
fn RssPodcastShowEmbedInner(podcast_id: String) -> Element {
    use crate::services::podcast_index;
    use nostrblue_audio::components::podcast::show_card::{PodcastShow, PodcastShowCard};

    let podcast_id_for_link = podcast_id.clone();
    let resource: Resource<Result<PodcastShow, String>> = use_resource(move || {
        let podcast_id = podcast_id.clone();
        async move {
            let feed_id = podcast_id
                .parse::<u64>()
                .map_err(|_| "Invalid podcast ID format".to_string())?;
            let feed = podcast_index::get_podcast_by_id(feed_id)
                .await
                .map_err(|e| e.to_string())?;
            let value = feed.value.as_ref().and_then(|v| {
                let model = v.model.as_ref()?;
                Some(crate::utils::podcast::ValueBlock {
                    value_type: model
                        .model_type
                        .clone()
                        .unwrap_or_else(|| "lightning".to_string()),
                    method: model
                        .method
                        .clone()
                        .unwrap_or_else(|| "keysend".to_string()),
                    suggested: model.suggested.as_ref().and_then(|s| s.parse().ok()),
                    recipients: v
                        .destinations
                        .iter()
                        .filter_map(|d| {
                            Some(crate::utils::podcast::ValueRecipient {
                                name: d.name.clone(),
                                custom_key: d.custom_key.clone(),
                                custom_value: d.custom_value.clone(),
                                recipient_type: d
                                    .dest_type
                                    .clone()
                                    .unwrap_or_else(|| "node".to_string()),
                                address: d.address.clone()?,
                                split: d.split.unwrap_or(0),
                                fee: d.fee,
                            })
                        })
                        .collect(),
                    time_splits: Vec::new(),
                })
            });
            Ok(PodcastShow {
                id: feed.id.to_string(),
                title: feed.title.clone(),
                author: feed.author.clone().or(feed.owner_name.clone()),
                description: feed.description.clone(),
                image: feed.get_image().map(str::to_string),
                episode_count: feed.episode_count.map(|c| c as usize),
                source: crate::utils::podcast::PodcastSource::Rss {
                    feed_url: feed.url.clone(),
                    guid: feed.podcast_guid.clone().unwrap_or_default(),
                    podcast_id: Some(feed.id),
                },
                value,
                categories: feed
                    .categories
                    .as_ref()
                    .map(|c| c.values().cloned().collect())
                    .unwrap_or_default(),
                explicit: false,
            })
        }
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => audio_embed_skeleton(),
                Some(Err(_)) => rsx! {
                    Link {
                        to: crate::routes::Route::PodcastRssFeedDetail {
                            podcast_id: podcast_id_for_link.clone(),
                        },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        crate::components::icons::MusicIcon { class: "w-4 h-4" }
                        "View Podcast"
                    }
                },
                Some(Ok(show)) => rsx! {
                    PodcastShowCard { show: show.clone(), compact: true }
                },
            }
        }
    }
}

#[allow(clippy::type_complexity)]
#[component]
fn RssMusicAlbumEmbedInner(feed_id: String) -> Element {
    use crate::services::podcast_index;
    use nostrblue_audio::stores::audio::music_player::{self, MusicTrack};

    let feed_id_for_link = feed_id.clone();
    let resource: Resource<
        Result<(podcast_index::PodcastFeed, Vec<podcast_index::Episode>), String>,
    > = use_resource(move || {
        let fid = feed_id.clone();
        async move {
            let id = fid
                .parse::<u64>()
                .map_err(|_| "Invalid album ID".to_string())?;
            let feed = podcast_index::get_podcast_by_id(id)
                .await
                .map_err(|e| e.to_string())?;
            let episodes = podcast_index::get_episodes_by_feed_id(id, Some(100), None)
                .await
                .unwrap_or_default();
            Ok((feed, episodes))
        }
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => audio_embed_skeleton(),
                Some(Err(err)) => audio_embed_error_card(
                    err,
                    "Album",
                    crate::routes::Route::MusicRssAlbum {
                        feed_id: feed_id_for_link.parse().unwrap_or(0),
                    },
                ),
                Some(Ok((feed, episodes))) => {
                    let title = feed.title.clone();
                    let image = feed.get_image().map(String::from);
                    let artist = feed
                        .author
                        .clone()
                        .unwrap_or_else(|| "Unknown Artist".to_string());
                    let count = episodes.len() as u64;
                    audio_embed_compact_card(
                        image.as_deref(),
                        &title,
                        &format!(
                            "{} · {} {}",
                            artist,
                            count,
                            if count == 1 { "track" } else { "tracks" }
                        ),
                        move |_: MouseEvent| {
                            if let Some(Ok((f, eps))) = resource.read_unchecked().as_ref() {
                                let tracks: Vec<MusicTrack> = eps
                                    .iter()
                                    .map(|ep| MusicTrack::from_rss_music_track(ep, f, None))
                                    .collect();
                                if let Some(first) = tracks.first().cloned() {
                                    music_player::play_track(first, Some(tracks), Some(0));
                                }
                            }
                        },
                    )
                }
            }
        }
    }
}

#[component]
fn MusicTrackEmbedInner(track_id: String) -> Element {
    use nostrblue_audio::components::viewers::music_track_viewer::fetch_track;
    use nostrblue_audio::stores::audio::music_player::{self, MusicTrack};

    let track_id_for_link = track_id.clone();
    let resource: Resource<Result<MusicTrack, String>> = use_resource(move || {
        let id = track_id.clone();
        async move { fetch_track(&id).await }
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => audio_embed_skeleton(),
                Some(Err(err)) => audio_embed_error_card(
                    err,
                    "Track",
                    crate::routes::Route::MusicTrackDetail {
                        track_id: track_id_for_link,
                        t: None,
                    },
                ),
                Some(Ok(track)) => {
                    let title = track.title.clone();
                    let artist = track.artist.clone();
                    let image = track.album_art_url.clone();
                    let track_clone = track.clone();
                    audio_embed_compact_card(
                        image.as_deref(),
                        &title,
                        &artist,
                        move |_: MouseEvent| {
                            music_player::play_track(track_clone.clone(), None, None);
                        },
                    )
                }
            }
        }
    }
}

#[component]
fn MusicAlbumEmbedInner(album_id: String) -> Element {
    use crate::services::wavlake;
    use nostrblue_audio::stores::audio::music_player::{self, MusicTrack};

    let album_id_for_link = album_id.clone();
    let resource: Resource<Result<wavlake::WavlakeAlbum, String>> = use_resource(move || {
        let id = album_id.clone();
        async move { wavlake::get_album(&id).await }
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => audio_embed_skeleton(),
                Some(Err(err)) => audio_embed_error_card(
                    err,
                    "Album",
                    crate::routes::Route::MusicAlbum {
                        album_id: album_id_for_link,
                    },
                ),
                Some(Ok(album)) => {
                    let title = album.title.clone();
                    let image = album.album_art_url.clone();
                    let artist = album.artist.clone();
                    let count = album.tracks.len();
                    audio_embed_compact_card(
                        image.as_deref(),
                        &title,
                        &format!(
                            "{} · {} {}",
                            artist,
                            count,
                            if count == 1 { "track" } else { "tracks" }
                        ),
                        move |_: MouseEvent| {
                            if let Some(Ok(a)) = resource.read_unchecked().as_ref() {
                                let tracks: Vec<MusicTrack> =
                                    a.tracks.iter().map(|t| t.clone().into()).collect();
                                if let Some(first) = tracks.first().cloned() {
                                    music_player::play_track(first, Some(tracks), Some(0));
                                }
                            }
                        },
                    )
                }
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static AUDIO_LOADER: AudioChunkArgs,
    module = "audio",
    entry = render_audio_chunk
);

/// Ensure the `audio` split chunk is loaded and has registered `PlaybackCommandPort`.
pub async fn ensure_audio_loaded() -> bool {
    if !AUDIO_LOADER.load().await {
        return false;
    }
    let _ = AUDIO_LOADER.try_call(AudioChunkArgs::EnsureInit);
    true
}

#[component]
pub fn MusicHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicHome, label: "Music".to_string() } }
}
#[component]
pub fn MusicTracks() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTracks, label: "Music Tracks".to_string() } }
}
#[component]
pub fn MusicAlbums() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicAlbums, label: "Music Albums".to_string() } }
}
#[component]
pub fn MusicArtists() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicArtists, label: "Music Artists".to_string() } }
}
#[component]
pub fn MusicPlaylists() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicPlaylists, label: "Playlists".to_string() } }
}
#[component]
pub fn MusicRadio() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicRadio, label: "Music Radio".to_string() } }
}
#[component]
pub fn MusicLeaderboard() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicLeaderboard, label: "Music Leaderboard".to_string() } }
}
#[component]
pub fn MusicArtist(artist_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicArtist { artist_id }, label: "Artist".to_string() } }
}
#[component]
pub fn MusicAlbum(album_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicAlbum { album_id }, label: "Album".to_string() } }
}
#[component]
pub fn MusicSearch(q: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicSearch { q }, label: "Music Search".to_string() } }
}
#[component]
pub fn MusicTrackNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTrackNew, label: "Upload Track".to_string() } }
}
#[component]
pub fn MusicPlaylistNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicPlaylistNew, label: "New Playlist".to_string() } }
}
#[component]
pub fn MusicRssAlbum(feed_id: u64) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicRssAlbum { feed_id }, label: "Album".to_string() } }
}
#[component]
pub fn MusicRssArtist(artist: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicRssArtist { artist }, label: "Artist".to_string() } }
}
#[component]
pub fn MusicTrackDetail(track_id: String, #[props(default)] t: Option<u64>) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTrackDetail { track_id, t }, label: "Track".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastHome, label: "Podcasts".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastTrending() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastTrending, label: "Trending Podcasts".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastEpisodeNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastEpisodeNew, label: "New Episode".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastRssFeedDetail(podcast_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastRssFeedDetail { podcast_id }, label: "Podcast".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastRssEpisodeDetail(
    podcast_id: String,
    episode_id: String,
    #[props(default)] t: Option<u64>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastRssEpisodeDetail { podcast_id, episode_id, t }, label: "Podcast Episode".to_string() } }
}
#[component]
pub fn RadioHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RadioHome, label: "Radio".to_string() } }
}
#[component]
pub fn RadioStationNew(edit_naddr: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RadioStationNew { edit_naddr }, label: "New Radio Station".to_string() } }
}
#[component]
pub fn MusicTrackViewerLazy(track_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTrackViewer { track_id }, label: "Track".to_string() } }
}
#[component]
pub fn PlaylistViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PlaylistViewer { naddr }, label: "Playlist".to_string() } }
}
#[component]
pub fn PlaylistBodyLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PlaylistBody { event }, label: "Playlist".to_string(), compact: true } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastNostrViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastNostrViewer { naddr }, label: "Podcast".to_string() } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastEpisodeViewerLazy(naddr: String, #[props(default)] t: Option<u64>) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastEpisodeViewer { naddr, t }, label: "Podcast Episode".to_string() } }
}
#[component]
pub fn RadioViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RadioViewer { naddr }, label: "Radio Station".to_string() } }
}
#[component]
pub fn PersistentMusicPlayerLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PersistentMusicPlayer, label: "Audio Player".to_string(), compact: true } }
}
#[component]
pub fn MusicZapDialogLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicZapDialog, label: "Music Zap".to_string(), compact: true } }
}
#[component]
pub fn SettingsDownloadsLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::SettingsDownloads, label: "Downloads".to_string() } }
}
#[component]
pub fn RadioCardFromEventLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RadioCardFromEvent { event, naddr }, label: "Radio Station".to_string(), compact: true } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastShowCardFromEventLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastShowCardFromEvent { event, naddr }, label: "Podcast".to_string(), compact: true } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastEpisodeCardFromEventLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastEpisodeCardFromEvent { event, naddr }, label: "Podcast Episode".to_string(), compact: true } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn RssPodcastEpisodeEmbedLazy(podcast_id: String, episode_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RssPodcastEpisodeEmbed { podcast_id, episode_id }, label: "Podcast Episode".to_string(), compact: true } }
}
#[cfg(feature = "podcasts")]
#[component]
pub fn RssPodcastShowEmbedLazy(podcast_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RssPodcastShowEmbed { podcast_id }, label: "Podcast".to_string(), compact: true } }
}
#[component]
pub fn RssMusicAlbumEmbedLazy(feed_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::RssMusicAlbumEmbed { feed_id }, label: "Album".to_string(), compact: true } }
}
#[component]
pub fn MusicTrackEmbedLazy(track_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTrackEmbed { track_id }, label: "Track".to_string(), compact: true } }
}
#[component]
pub fn MusicAlbumEmbedLazy(album_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicAlbumEmbed { album_id }, label: "Album".to_string(), compact: true } }
}
