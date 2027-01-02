//! Audio vertical (`nostrblue-audio`):
//! Music, Podcasts 2.0, Radio, persistent audio player, V4V streaming/boosts,
//! and unified offline media downloads.

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

use dioxus::prelude::ReadableExt;

pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths};

pub mod components;
pub mod routes;
pub mod services;
pub mod stores;
pub mod utils;

static INIT: Once = Once::new();

struct AudioDownloadsRuntimePort;

impl lifecycle::DownloadsRuntimePort for AudioDownloadsRuntimePort {
    #[cfg(feature = "native")]
    fn local_url_for_rel(&self, rel: &str) -> Option<String> {
        stores::downloads::server::local_url_for_rel(rel)
    }

    #[cfg(feature = "native")]
    fn media_dir(&self) -> std::path::PathBuf {
        stores::downloads::resolver::media_dir()
    }

    fn is_wifi_only(&self) -> bool {
        stores::downloads::store::current_wifi_only()
    }
}

struct AudioPlaybackPort;

fn audio_req_to_music_track(
    req: lifecycle::AudioTrackRequest,
) -> stores::audio::music_player::MusicTrack {
    use stores::audio::nostr_music::TrackSource;
    let source = match req.source {
        lifecycle::AudioSourceMeta::Bible {
            translation,
            book,
            chapter,
            reader,
        } => TrackSource::Bible {
            translation,
            book,
            chapter,
            reader,
        },
        lifecycle::AudioSourceMeta::Quran {
            surah,
            ayah,
            reciter,
        } => TrackSource::Quran {
            reciter,
            surah,
            ayah: Some(ayah),
        },
        lifecycle::AudioSourceMeta::Generic => TrackSource::RssMusic {
            feed_id: 0,
            feed_url: req.audio_url.clone(),
            episode_id: req.id.parse::<u64>().unwrap_or(0),
            album_title: req.album.clone().unwrap_or_default(),
            artist: Some(req.artist.clone()),
        },
    };
    stores::audio::music_player::MusicTrack {
        id: req.id,
        title: req.title,
        artist: req.artist,
        album: req.album,
        media_url: req.audio_url,
        album_art_url: req.cover_url,
        artist_art_url: None,
        duration: req.duration_secs.map(|d| d as u32),
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source,
        msat_total: None,
        created_at: None,
        is_podcast: req.is_podcast,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    }
}

fn request_stop_at_end(req: &lifecycle::AudioTrackRequest) -> bool {
    req.stop_at_end
        || matches!(
            req.source,
            lifecycle::AudioSourceMeta::Bible { .. } | lifecycle::AudioSourceMeta::Quran { .. }
        )
}

impl lifecycle::PlaybackCommandPort for AudioPlaybackPort {
    fn play_track(&self, req: lifecycle::AudioTrackRequest) {
        let stop_at_end = request_stop_at_end(&req);
        stores::audio::music_player::play_track_with_stop_at_end(
            audio_req_to_music_track(req),
            None,
            None,
            stop_at_end,
        );
    }

    fn play_track_at(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
        start_secs: f64,
    ) {
        let stop_at_end = request_stop_at_end(&req);
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        stores::audio::music_player::play_track_at_with_stop_at_end(
            audio_req_to_music_track(req),
            q,
            start_index,
            start_secs,
            stop_at_end,
        );
    }

    fn play_or_toggle(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        let stop_at_end = request_stop_at_end(&req);
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        stores::audio::music_player::play_or_toggle_track_with_stop_at_end(
            audio_req_to_music_track(req),
            q,
            start_index,
            stop_at_end,
        );
    }

    fn play_track_with_queue(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        let stop_at_end = request_stop_at_end(&req);
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        stores::audio::music_player::play_track_with_stop_at_end(
            audio_req_to_music_track(req),
            q,
            start_index,
            stop_at_end,
        );
    }

    fn append_to_queue(&self, tracks: Vec<lifecycle::AudioTrackRequest>) {
        stores::audio::music_player::append_to_playlist(
            tracks.into_iter().map(audio_req_to_music_track).collect(),
        );
    }

    fn set_active_markers(&self, track_id: String, markers: Vec<lifecycle::PlaybackMarker>) {
        let converted = markers
            .into_iter()
            .map(|m| stores::audio::music_player::PlayerMarker {
                start_time: m.start_time,
                end_time: None,
                title: m.title,
                img: m.img,
                url: m.url,
                is_verse: m.is_verse,
                toc: true,
            })
            .collect();
        stores::audio::music_player::set_active_markers(track_id, converted);
    }

    fn set_stop_at_end(&self, stop_at_end: bool) {
        stores::audio::music_player::MUSIC_PLAYER
            .write()
            .stop_at_end = stop_at_end;
    }

    fn pause(&self) {
        stores::audio::music_player::pause_if_playing();
    }

    fn toggle_play_pause(&self) {
        stores::audio::music_player::toggle_play();
    }

    fn seek_to(&self, position_secs: f64) {
        stores::audio::music_player::seek_to(position_secs);
    }

    fn is_playing_id(&self, id: &str) -> bool {
        let state = stores::audio::music_player::MUSIC_PLAYER.peek();
        state.is_playing
            && state
                .current_track
                .as_ref()
                .is_some_and(|t| t.id == id)
    }
}

/// Idempotently register `nostrblue-audio` runtime hooks.
pub fn init() {
    INIT.call_once(|| {
        lifecycle::register_downloads_runtime_port(Arc::new(AudioDownloadsRuntimePort));
        lifecycle::register_playback_port(Arc::new(AudioPlaybackPort));
    });
}
