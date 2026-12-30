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
    MusicTrackDetail { track_id: String },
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
    },
    RadioHome,
    RadioStationNew { edit_naddr: Option<String> },
    MusicTrackViewer { track_id: String },
    PlaylistViewer { naddr: String },
    PlaylistBody { event: Box<NostrEvent> },
    #[cfg(feature = "podcasts")]
    PodcastNostrViewer { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastEpisodeViewer { naddr: String },
    RadioViewer { naddr: String },
    PersistentMusicPlayer,
    MusicZapDialog,
    SettingsDownloads,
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
        AudioChunkArgs::MusicTrackDetail { track_id } => {
            rsx! { nostrblue_audio::routes::music::MusicTrackDetail { track_id } }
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
        } => {
            rsx! { nostrblue_audio::routes::podcast::PodcastRssEpisodeDetail { podcast_id, episode_id } }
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
        AudioChunkArgs::PodcastEpisodeViewer { naddr } => {
            rsx! { nostrblue_audio::components::viewers::podcast_episode_viewer::PodcastEpisodeViewer { naddr } }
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
pub fn MusicTrackDetail(track_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::MusicTrackDetail { track_id }, label: "Track".to_string() } }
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
pub fn PodcastRssEpisodeDetail(podcast_id: String, episode_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastRssEpisodeDetail { podcast_id, episode_id }, label: "Podcast Episode".to_string() } }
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
pub fn PodcastEpisodeViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: AUDIO_LOADER, args: AudioChunkArgs::PodcastEpisodeViewer { naddr }, label: "Podcast Episode".to_string() } }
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
