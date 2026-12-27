pub use nostrblue_shared_ui::components::viewer_shell::{
    ViewerError, ViewerHeader, ViewerLoading, ViewerNotFound, ViewerShell,
};

pub mod music_track_viewer;
pub mod playlist_viewer;
#[cfg(feature = "podcasts")]
pub mod podcast_episode_viewer;
#[cfg(feature = "podcasts")]
pub mod podcast_nostr_viewer;
pub mod radio_viewer;

pub use music_track_viewer::MusicTrackViewer;
pub use playlist_viewer::PlaylistViewer;
#[cfg(feature = "podcasts")]
pub use podcast_episode_viewer::PodcastEpisodeViewer;
#[cfg(feature = "podcasts")]
pub use podcast_nostr_viewer::PodcastNostrViewer;
pub use radio_viewer::RadioViewer;
