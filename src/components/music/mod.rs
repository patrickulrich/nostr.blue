//! Music components
//!
//! This module contains components for music playback,
//! discovery, albums, artists, tracks, and radio.

pub const FALLBACK_ART_URL: &str = "https://api.dicebear.com/7.x/shapes/svg?seed=music";

/// Where a card is drawn: in a list, as a row; or on a shelf, as a square
/// cover.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CardLayout {
    #[default]
    Row,
    Cover,
}

pub mod add_to_playlist_sheet;
pub mod album_card;
pub mod artist_card;
pub mod player;
pub mod playlist_card;
pub mod radio_card;
pub mod source_tabs;
pub mod track_card;
pub mod zap_dialog;
pub use album_card::{album_key, AlbumCard, AlbumCardSkeleton};
pub use artist_card::{artist_key, ArtistCard, ArtistCardSkeleton};
pub use player::PersistentMusicPlayer;
pub use playlist_card::{PlaylistCard, PlaylistCardSkeleton};
pub use radio_card::{RadioCard, RadioCardSkeleton};
pub use source_tabs::{DiscoveryTab, DiscoveryTabs};
pub use track_card::{ExploreTrackCard, ExploreTrackCardSkeleton, TrackCard, TrackCardSkeleton};
pub use zap_dialog::MusicZapDialog;
