//! Unified video playback surface and discovery card components.

pub mod cards;
pub mod playback_surface;

pub use cards::{LandscapeVideoCard, SaveToVideoListModal, VertsGridCard, VideoGridSkeleton};
pub use playback_surface::{
    video_get_snapshot, video_seek_to, video_set_muted, video_set_playback_rate,
    video_set_quality_level, video_toggle_fullscreen, video_toggle_pip, video_toggle_play_pause,
    VideoPlaybackSnapshot, VideoPreloadMode, VideoQualityLevel, VideoSurface, VideoSurfaceMode,
};
