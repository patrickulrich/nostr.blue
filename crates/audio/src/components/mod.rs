pub use nostrblue_shared_ui::components::*;
pub use nostrblue_shared_ui::ports::{
    is_target_pinned_reactive, LoginModal, PinReferencePort, PinSaveButton, PinToBoardModal,
    ShareKind, ShareModal, ShareTarget, ZapModal,
};

pub mod downloads;
pub mod music;
#[cfg(feature = "podcasts")]
pub mod podcast;
pub mod viewers;

pub use downloads::{DownloadButton, DownloadedFilterChip, DownloadedMusicList};
#[cfg(feature = "podcasts")]
pub use downloads::{DownloadedShowsList, ShowAutoDownloadButton};

pub use music::{
    album_key, artist_key, AddToPlaylistSheet, AlbumCard, AlbumCardSkeleton, ArtistCard,
    ArtistCardSkeleton, CardLayout, DiscoveryTab, DiscoveryTabs, ExploreTrackCard,
    ExploreTrackCardSkeleton, MusicZapDialog, PersistentMusicPlayer, PlaylistCard,
    PlaylistCardSkeleton, RadioCard, RadioCardSkeleton, TrackCard, TrackCardSkeleton,
};

#[cfg(feature = "podcasts")]
pub use podcast::{
    DisplayEpisode, FeaturedSoundbite, InlineCredits, OpmlModal, PodcastAddFeedModal,
    PodcastChapters, PodcastEpisodeCard, PodcastEpisodeCardSkeleton, PodcastEpisodeList,
    PodcastPersons, PodcastShow, PodcastShowCard, PodcastSoundbites, PodcastTranscript, V4VInfo,
};

pub use viewers::{MusicTrackViewer, PlaylistViewer, RadioViewer};
#[cfg(feature = "podcasts")]
pub use viewers::{PodcastEpisodeViewer, PodcastNostrViewer};
