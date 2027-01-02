//! Video, Verts & Live Streaming vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `/videos/*`, `/videos/live/*`, video composers, video/livestream viewers,
//! and the floating `LiveMiniPlayer` dispatch through a single `VIDEO_LIVE_LOADER`
//! split module (`module = "video_live"`).

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static VIDEO_LIVE_CHUNK_INIT: Once = Once::new();

fn ensure_video_live_chunk_initialized() {
    VIDEO_LIVE_CHUNK_INIT.call_once(|| {
        nostrblue_video_live::init();
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_video_live::stores::live_store::reset_account_state();
            nostrblue_video_live::stores::video_store::reset_account_state();
        });
        lifecycle::register_vertical_trim_hook(|level| {
            nostrblue_video_live::stores::verts_prefetch::trim_prefetch_cache(level);
        });
    });
}

#[cfg(test)]
pub fn ensure_video_live_chunk_initialized_for_test() {
    ensure_video_live_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum VideoLiveChunkArgs {
    Videos,
    VideosVerts,
    VideosLive,
    VideosLiveTag { tag: String },
    LiveStreamNew,
    VideoNewLandscape,
    VideoNewPortrait,
    VideoViewer { video_id: String },
    VideoListViewer { naddr: String },
    LiveStreamViewer { note_id: String },
    LiveMiniPlayer,
    VideoCard { event: Box<NostrEvent> },
    LiveStreamCard { event: Box<NostrEvent> },
    LiveStreamCoordRenderer { address: String },
    LiveChatContextCard { event: Box<NostrEvent> },
    LiveRaidCard { event: Box<NostrEvent> },
    LiveClipCard { event: Box<NostrEvent> },
}

fn render_video_live_chunk(args: VideoLiveChunkArgs) -> Element {
    ensure_video_live_chunk_initialized();
    match args {
        VideoLiveChunkArgs::Videos => rsx! { nostrblue_video_live::routes::video::Videos {} },
        VideoLiveChunkArgs::VideosVerts => {
            rsx! { nostrblue_video_live::routes::video::VideosVerts {} }
        }
        VideoLiveChunkArgs::VideosLive => {
            rsx! { nostrblue_video_live::routes::video::VideosLive {} }
        }
        VideoLiveChunkArgs::VideosLiveTag { tag } => {
            rsx! { nostrblue_video_live::routes::video::VideosLiveTag { tag } }
        }
        VideoLiveChunkArgs::LiveStreamNew => {
            rsx! { nostrblue_video_live::routes::video::LiveStreamNew {} }
        }
        VideoLiveChunkArgs::VideoNewLandscape => {
            rsx! { nostrblue_video_live::routes::video_new_landscape::VideoNewLandscape {} }
        }
        VideoLiveChunkArgs::VideoNewPortrait => {
            rsx! { nostrblue_video_live::routes::video_new_portrait::VideoNewPortrait {} }
        }
        VideoLiveChunkArgs::VideoViewer { video_id } => {
            rsx! { nostrblue_video_live::components::viewers::video_viewer::VideoViewer { video_id } }
        }
        VideoLiveChunkArgs::VideoListViewer { naddr } => {
            rsx! { nostrblue_video_live::components::viewers::video_list_viewer::VideoListViewer { naddr } }
        }
        VideoLiveChunkArgs::LiveStreamViewer { note_id } => {
            rsx! { nostrblue_video_live::components::viewers::livestream_viewer::LiveStreamViewer { note_id } }
        }
        VideoLiveChunkArgs::LiveMiniPlayer => {
            rsx! { nostrblue_video_live::components::live::LiveMiniPlayer {} }
        }
        VideoLiveChunkArgs::VideoCard { event } => {
            rsx! { nostrblue_video_live::components::video_card::VideoCard { event: *event } }
        }
        VideoLiveChunkArgs::LiveStreamCard { event } => {
            rsx! { nostrblue_video_live::components::live::LiveStreamCard { event: *event } }
        }
        VideoLiveChunkArgs::LiveStreamCoordRenderer { address } => {
            rsx! { nostrblue_video_live::components::live::LiveStreamCoordRenderer { address } }
        }
        VideoLiveChunkArgs::LiveChatContextCard { event } => {
            rsx! { nostrblue_video_live::components::live::LiveChatContextCard { event: *event } }
        }
        VideoLiveChunkArgs::LiveRaidCard { event } => {
            rsx! { nostrblue_video_live::components::live::LiveRaidCard { event: *event } }
        }
        VideoLiveChunkArgs::LiveClipCard { event } => {
            rsx! { nostrblue_video_live::components::live::LiveClipCard { event: *event } }
        }
    }
}

crate::define_vertical_loader!(
    pub static VIDEO_LIVE_LOADER: VideoLiveChunkArgs,
    module = "video_live",
    entry = render_video_live_chunk
);

#[component]
pub fn Videos() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::Videos, label: "Videos".to_string() } }
}
#[component]
pub fn VideosVerts() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideosVerts, label: "Verts".to_string() } }
}
#[component]
pub fn VideosLive() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideosLive, label: "Live Streams".to_string() } }
}
#[component]
pub fn VideosLiveTag(tag: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideosLiveTag { tag }, label: "Live Streams".to_string() } }
}
#[component]
pub fn LiveStreamNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveStreamNew, label: "New Live Stream".to_string() } }
}
#[component]
pub fn VideoNewLandscape() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideoNewLandscape, label: "New Video".to_string() } }
}
#[component]
pub fn VideoNewPortrait() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideoNewPortrait, label: "New Short Video".to_string() } }
}
#[component]
pub fn VideoViewerLazy(video_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideoViewer { video_id }, label: "Video".to_string() } }
}
#[component]
pub fn VideoListViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideoListViewer { naddr }, label: "Video Playlist".to_string() } }
}
#[component]
pub fn LiveStreamViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveStreamViewer { note_id }, label: "Live Stream".to_string() } }
}
#[component]
pub fn LiveMiniPlayerLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveMiniPlayer, label: "Live Mini Player".to_string(), compact: true } }
}
#[component]
pub fn VideoCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::VideoCard { event }, label: "Video".to_string(), compact: true } }
}
#[component]
pub fn LiveStreamCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveStreamCard { event }, label: "Live Stream".to_string(), compact: true } }
}
#[component]
pub fn LiveStreamCoordRendererLazy(address: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveStreamCoordRenderer { address }, label: "Live Stream".to_string(), compact: true } }
}
#[component]
pub fn LiveChatContextCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveChatContextCard { event }, label: "Live Chat".to_string(), compact: true } }
}
#[component]
pub fn LiveRaidCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveRaidCard { event }, label: "Live Raid".to_string(), compact: true } }
}
#[component]
pub fn LiveClipCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: VIDEO_LIVE_LOADER, args: VideoLiveChunkArgs::LiveClipCard { event }, label: "Live Clip".to_string(), compact: true } }
}
