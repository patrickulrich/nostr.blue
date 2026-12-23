//! Music components
//!
//! This module contains components for music playback,
//! discovery, albums, artists, tracks, and radio.

pub const FALLBACK_ART_URL: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'%3E%3Crect width='100' height='100' fill='%232e1065'/%3E%3Ccircle cx='35' cy='40' r='26' fill='%237c3aed' fill-opacity='0.6'/%3E%3Ccircle cx='68' cy='62' r='22' fill='%23a855f7' fill-opacity='0.5'/%3E%3C/svg%3E";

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
pub use add_to_playlist_sheet::AddToPlaylistSheet;
pub use album_card::{album_key, AlbumCard, AlbumCardSkeleton};
pub use artist_card::{artist_key, ArtistCard, ArtistCardSkeleton};
pub use player::PersistentMusicPlayer;
pub use playlist_card::{PlaylistCard, PlaylistCardSkeleton};
pub use radio_card::{RadioCard, RadioCardSkeleton};
pub use source_tabs::{DiscoveryTab, DiscoveryTabs};
pub use track_card::{ExploreTrackCard, ExploreTrackCardSkeleton, TrackCard, TrackCardSkeleton};
pub use zap_dialog::MusicZapDialog;
