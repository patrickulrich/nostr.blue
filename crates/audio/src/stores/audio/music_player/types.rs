use crate::services::podcast_index::{Episode as PodcastIndexEpisode, PodcastFeed};
use crate::services::wavlake::WavlakeTrack;
use crate::stores::nostr_music::{NostrTrack, TrackSource, KIND_MUSIC_TRACK};
use crate::utils::event::build_naddr;
use crate::utils::radio::{select_best_stream, RadioStation, KIND_RADIO_STATION};
use serde::{Deserialize, Serialize};

/// Kind number for Music Vote events (addressable, one per user)
pub const KIND_MUSIC_VOTE: u16 = 33169;
/// Music track for the player (unified for Wavlake, Nostr music, and Podcasts)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MusicTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub media_url: String,
    pub album_art_url: Option<String>,
    pub artist_art_url: Option<String>,
    pub duration: Option<u32>,
    pub artist_id: Option<String>,
    pub album_id: Option<String>,
    pub artist_npub: Option<String>,
    /// Track source for routing zaps and links
    #[serde(default)]
    pub source: TrackSource,
    /// Total millisats earned (for unified hotness ranking)
    pub msat_total: Option<u64>,
    /// Created timestamp (for chronological sorting)
    pub created_at: Option<u64>,
    /// Whether this is a podcast episode (affects player UI controls)
    #[serde(default)]
    pub is_podcast: bool,
    /// Whether this is a live stream (no seeking, no duration, no progress bar)
    #[serde(default)]
    pub is_live_stream: bool,
    /// V4V payment info (for RSS podcasts with podcast:value tag)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_block: Option<crate::utils::podcast::ValueBlock>,
    /// Chapters URL (for RSS podcasts with podcast:chapters tag)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters_url: Option<String>,
    /// Transcripts (for accessibility)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcripts: Vec<crate::utils::podcast::TranscriptRef>,
    /// Show notes / episode description (optional, used in expanded player Show Notes tab)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Alternate enclosures for different formats/bitrates (`podcast:alternateEnclosure`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternate_enclosures: Vec<crate::services::podcast_rss::AlternateEnclosure>,
}

/// High-level playback profile governing UI controls, transport, speed,
/// monetization, auto-rewind, and Android AudioAttributes across all 8 `TrackSource`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlayerProfile {
    Podcast,
    LivePodcast,
    Music,
    LiveRadio,
    ScriptureBible,
    ScriptureQuran,
}

/// Deterministic capability matrix derived from [`MusicTrack::profile`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackCapabilities {
    pub profile: PlayerProfile,
    pub supports_variable_speed: bool,
    pub supports_seek: bool,
    pub supports_skip_buttons: bool,
    pub skip_back_secs: f64,
    pub skip_forward_secs: f64,
    pub supports_loop_shuffle: bool,
    pub supports_monetization: bool,
    pub monetization_label: &'static str,
    pub supports_smart_rewind: bool,
    pub supports_per_show_prefs: bool,
    pub supports_voice_boost: bool,
    pub supports_skip_silence: bool,
    pub supports_clip_maker: bool,
    pub android_content_type_speech: bool,
}

fn default_marker_toc() -> bool {
    true
}

/// Unified chapter / verse marker used by both Podcast JSON Chapters and Bible `audioTimings`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerMarker {
    pub start_time: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<f64>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub img: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub is_verse: bool,
    /// Podcasting 2.0 JSON Chapters 1.2 `toc` flag (`false` = silent chapter
    /// that updates artwork/URL/location without appearing in TOC or triggering
    /// `EndOfChapter` sleep-timer stops).
    #[serde(default = "default_marker_toc")]
    pub toc: bool,
}

/// Two-mode sleep timer state (countdown clock OR end of current track/chapter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SleepTimerState {
    #[default]
    Off,
    Countdown {
        ends_at_secs: u64,
        fade_started: bool,
    },
    EndOfTrack,
    EndOfChapter,
}

/// Per-show podcast playback preferences (persisted per canonical show key).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShowPlaybackPrefs {
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub skip_intro_secs: u32,
    #[serde(default)]
    pub skip_outro_secs: u32,
}

/// Runtime DSP availability/status for spoken-word speech enhancement
/// (Voice Boost & Skip Silence) surfaced honestly in `AudioControlsSheet`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioDspStatus {
    /// Android ExoPlayer / LoudnessEnhancer native DSP (unaffected by browser CORS).
    Native,
    /// Web/Desktop Web Audio API DSP graph is attached and actively processing audio.
    WebAudioActive,
    /// Current remote stream host lacks CORS headers; Web Audio cannot process it safely.
    CrossOriginRestricted,
    /// Current browser/WebView lacks Web Audio API support.
    Unsupported,
    /// Neither Voice Boost nor Skip Silence is active on the current track.
    #[default]
    Inactive,
}

/// Nested overlay/sheet active inside the global audio player.
/// Dismissed by Android hardware Back before collapsing `PlayerExpanded`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivePlayerSheet {
    #[default]
    None,
    SpeedPopover,
    SleepTimer,
    AudioControls,
    Queue,
    ClipMaker,
    AlternateEnclosures,
}
pub(super) fn parse_wavlake_release_date(raw: Option<&str>) -> Option<u64> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        let secs = dt.timestamp();
        return (secs >= 0).then_some(secs as u64);
    }
    let date_part = s.split('T').next().unwrap_or(s);
    if let Ok(date) = chrono::NaiveDate::parse_from_str(date_part, "%Y-%m-%d")
        && let Some(dt) = date.and_hms_opt(0, 0, 0)
    {
        let secs = dt.and_utc().timestamp();
        return (secs >= 0).then_some(secs as u64);
    }
    None
}

impl From<WavlakeTrack> for MusicTrack {
    fn from(track: WavlakeTrack) -> Self {
        let msat_total = track.msat_total.parse::<u64>().ok();
        let created_at = parse_wavlake_release_date(track.release_date.as_deref());
        Self {
            id: track.id.clone(),
            title: track.title,
            artist: track.artist,
            album: Some(track.album_title),
            media_url: track.media_url,
            album_art_url: Some(track.album_art_url),
            artist_art_url: Some(track.artist_art_url),
            duration: Some(track.duration),
            artist_id: Some(track.artist_id.clone()),
            album_id: Some(track.album_id.clone()),
            artist_npub: track.artist_npub,
            source: TrackSource::Wavlake {
                artist_id: track.artist_id,
                album_id: track.album_id,
            },
            msat_total,
            created_at,
            is_podcast: false,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        }
    }
}
impl From<NostrTrack> for MusicTrack {
    fn from(track: NostrTrack) -> Self {
        let artist = if let Some(profile) = crate::stores::profiles::get_profile(&track.pubkey) {
            profile
                .display_name
                .filter(|s| !s.is_empty())
                .or_else(|| profile.name.filter(|s| !s.is_empty()))
                .unwrap_or_default()
        } else {
            crate::stores::profiles::queue_profile_request(track.pubkey.clone());
            String::new()
        };
        Self {
            id: track.coordinate.clone(),
            title: track.title,
            artist,
            album: None,
            media_url: track.url,
            album_art_url: track.image.clone(),
            artist_art_url: track.image,
            duration: track.duration,
            artist_id: None,
            album_id: None,
            artist_npub: Some(track.pubkey.clone()),
            source: TrackSource::Nostr {
                coordinate: track.coordinate,
                pubkey: track.pubkey,
                d_tag: track.d_tag,
            },
            msat_total: None,
            created_at: Some(track.created_at),
            is_podcast: false,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        }
    }
}
impl From<RadioStation> for MusicTrack {
    fn from(station: RadioStation) -> Self {
        let best_stream = select_best_stream(&station.streams);
        let media_url = best_stream.map(|s| s.url.clone()).unwrap_or_default();
        let subtitle = station
            .location
            .clone()
            .or_else(|| station.country_code.clone())
            .or_else(|| station.genres.first().cloned())
            .unwrap_or_else(|| "Live Radio".to_string());
        Self {
            id: station.coordinate.clone(),
            title: station.name.clone(),
            artist: subtitle,
            album: None,
            media_url,
            album_art_url: station.thumbnail.clone(),
            artist_art_url: station.thumbnail,
            duration: None,
            artist_id: None,
            album_id: None,
            artist_npub: Some(station.pubkey.clone()),
            source: TrackSource::Radio {
                coordinate: station.coordinate,
                pubkey: station.pubkey,
                d_tag: station.d_tag,
                station_name: station.name,
            },
            msat_total: None,
            created_at: Some(station.created_at),
            is_podcast: false,
            is_live_stream: true,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: station.description,
            alternate_enclosures: Vec::new(),
        }
    }
}
impl MusicTrack {
    /// Classify this track into its deterministic [`PlayerProfile`].
    pub fn profile(&self) -> PlayerProfile {
        match &self.source {
            TrackSource::RssPodcast { .. } | TrackSource::NostrPodcast { .. } => {
                if self.is_live_stream {
                    PlayerProfile::LivePodcast
                } else {
                    PlayerProfile::Podcast
                }
            }
            TrackSource::Wavlake { .. }
            | TrackSource::Nostr { .. }
            | TrackSource::RssMusic { .. } => PlayerProfile::Music,
            TrackSource::Radio { .. } => PlayerProfile::LiveRadio,
            TrackSource::Bible { .. } => PlayerProfile::ScriptureBible,
            TrackSource::Quran { .. } => PlayerProfile::ScriptureQuran,
        }
    }

    /// Derive the full capability contract governing player controls, speed,
    /// monetization, auto-rewind, and Android audio attributes.
    pub fn capabilities(&self) -> TrackCapabilities {
        let profile = self.profile();
        match profile {
            PlayerProfile::Podcast => TrackCapabilities {
                profile,
                supports_variable_speed: true,
                supports_seek: true,
                supports_skip_buttons: true,
                skip_back_secs: 15.0,
                skip_forward_secs: 30.0,
                supports_loop_shuffle: false,
                supports_monetization: true,
                monetization_label: if self.value_block.is_some() {
                    "Boost"
                } else {
                    "Zap"
                },
                supports_smart_rewind: true,
                supports_per_show_prefs: true,
                supports_voice_boost: true,
                supports_skip_silence: true,
                supports_clip_maker: true,
                android_content_type_speech: true,
            },
            PlayerProfile::LivePodcast => TrackCapabilities {
                profile,
                supports_variable_speed: false,
                supports_seek: false,
                supports_skip_buttons: false,
                skip_back_secs: 0.0,
                skip_forward_secs: 0.0,
                supports_loop_shuffle: false,
                supports_monetization: true,
                monetization_label: if self.value_block.is_some() {
                    "Boost"
                } else {
                    "Zap"
                },
                supports_smart_rewind: false,
                supports_per_show_prefs: false,
                supports_voice_boost: true,
                supports_skip_silence: false,
                supports_clip_maker: false,
                android_content_type_speech: true,
            },
            PlayerProfile::Music => TrackCapabilities {
                profile,
                supports_variable_speed: false,
                supports_seek: true,
                supports_skip_buttons: false,
                skip_back_secs: 0.0,
                skip_forward_secs: 0.0,
                supports_loop_shuffle: true,
                supports_monetization: true,
                monetization_label: if self.value_block.is_some() {
                    "Boost"
                } else {
                    "Zap"
                },
                supports_smart_rewind: false,
                supports_per_show_prefs: false,
                supports_voice_boost: false,
                supports_skip_silence: false,
                supports_clip_maker: true,
                android_content_type_speech: false,
            },
            PlayerProfile::LiveRadio => TrackCapabilities {
                profile,
                supports_variable_speed: false,
                supports_seek: false,
                supports_skip_buttons: false,
                skip_back_secs: 0.0,
                skip_forward_secs: 0.0,
                supports_loop_shuffle: false,
                supports_monetization: true,
                monetization_label: "Zap Station",
                supports_smart_rewind: false,
                supports_per_show_prefs: false,
                supports_voice_boost: false,
                supports_skip_silence: false,
                supports_clip_maker: false,
                android_content_type_speech: false,
            },
            PlayerProfile::ScriptureBible => TrackCapabilities {
                profile,
                supports_variable_speed: true,
                supports_seek: true,
                supports_skip_buttons: true,
                skip_back_secs: 15.0,
                skip_forward_secs: 15.0,
                supports_loop_shuffle: false,
                supports_monetization: false,
                monetization_label: "",
                supports_smart_rewind: false,
                supports_per_show_prefs: false,
                supports_voice_boost: true,
                supports_skip_silence: true,
                supports_clip_maker: false,
                android_content_type_speech: true,
            },
            PlayerProfile::ScriptureQuran => TrackCapabilities {
                profile,
                supports_variable_speed: true,
                supports_seek: true,
                supports_skip_buttons: true,
                skip_back_secs: 15.0,
                skip_forward_secs: 15.0,
                supports_loop_shuffle: false,
                supports_monetization: false,
                monetization_label: "",
                supports_smart_rewind: false,
                supports_per_show_prefs: false,
                supports_voice_boost: true,
                supports_skip_silence: false,
                supports_clip_maker: false,
                android_content_type_speech: true,
            },
        }
    }

    /// Context subtitle shown in `PlayerBar` / `PlayerExpanded` (e.g.
    /// `John 3 · Verse 16 · Hays`, `Surah Al-Baqarah · Ayah 255`, or active chapter).
    pub fn context_subtitle(&self, active_marker: Option<&PlayerMarker>) -> String {
        match &self.source {
            TrackSource::Bible { reader, .. } => {
                if let Some(m) = active_marker {
                    format!("{} · {} · {}", self.title, m.title, reader)
                } else {
                    format!("{} · {}", self.title, reader)
                }
            }
            TrackSource::Quran { ayah, .. } => {
                if let Some(a) = ayah {
                    let surah_label = self.album.as_deref().unwrap_or(&self.title);
                    format!("{surah_label} · Ayah {a}")
                } else {
                    self.artist.clone()
                }
            }
            _ => {
                if let Some(m) = active_marker {
                    format!("{} · {}", m.title, self.artist)
                } else {
                    self.artist.clone()
                }
            }
        }
    }
    /// Get route to the podcast show page (for podcasts) or artist page (for music)
    pub fn get_show_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            #[cfg(feature = "podcasts")]
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::show_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_detail(&(naddr)));
                }
                None
            }
            #[cfg(feature = "podcasts")]
            TrackSource::RssPodcast { podcast_id, .. } => {
                podcast_id.map(|id| crate::route_paths::podcast_rss_feed_detail(&(id.to_string())))
            }
            TrackSource::Wavlake { artist_id, .. } => Some(crate::route_paths::music_artist(&(artist_id.clone()))),
            TrackSource::RssMusic { artist, .. } => artist.as_ref().map(|a| crate::route_paths::music_rss_artist(&(a.clone()))),
            _ => None,
        }
    }
    /// Get route to the episode/track detail page
    pub fn get_episode_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            #[cfg(feature = "podcasts")]
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::episode_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_episode_detail(&(naddr)));
                }
                None
            }
            #[cfg(feature = "podcasts")]
            TrackSource::RssPodcast {
                podcast_id,
                episode_guid,
                ..
            } => podcast_id.map(|id| {
                crate::route_paths::podcast_rss_episode_detail(
                    &id.to_string(),
                    urlencoding::encode(episode_guid).as_ref(),
                )
            }),
            _ => None,
        }
    }
    /// Get route to the track detail page (for music tracks)
    pub fn get_track_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            TrackSource::Wavlake { .. } => Some(crate::route_paths::music_track_detail(&(self.id.clone()))),
            TrackSource::Nostr { pubkey, d_tag, .. } => {
                use nostr::prelude::*;
                if let Ok(pk) = PublicKey::from_hex(pubkey) {
                    let coord = nostr::nips::nip01::Coordinate::new(
                        nostr::event::Kind::from(KIND_MUSIC_TRACK),
                        pk,
                    )
                    .identifier(d_tag);
                    let nip19_coord = nostr::nips::nip19::Nip19Coordinate::new(coord, vec![]);
                    if let Ok(naddr) = nip19_coord.to_bech32() {
                        return Some(crate::route_paths::music_track_detail(&(naddr)));
                    }
                }
                None
            }
            TrackSource::RssMusic {
                feed_id,
                episode_id,
                ..
            } => Some(crate::route_paths::music_track_detail(&(format!("rss:{}:{}", feed_id, episode_id)))),
            TrackSource::Radio { pubkey, d_tag, .. } => {
                crate::utils::radio::build_station_naddr(pubkey, d_tag)
                    .map(|naddr| crate::route_paths::radio_station(&(naddr)))
            }
            #[cfg(feature = "scripture")]
            TrackSource::Bible {
                translation,
                book,
                chapter,
                ..
            } => Some(crate::route_paths::faith_bible_chapter(&(translation.clone()), &(book.clone()), *chapter, None)),
            #[cfg(feature = "scripture")]
            TrackSource::Quran { surah, ayah, .. } => Some(crate::route_paths::faith_quran_surah(*surah, *ayah)),
            _ => None,
        }
    }
    pub fn share_url(&self) -> String {
        match &self.source {
            TrackSource::Wavlake { .. } => {
                format!("https://nostr.blue/music/track/{}", self.id)
            }
            TrackSource::Nostr { pubkey, d_tag, .. } => {
                build_naddr(KIND_MUSIC_TRACK, pubkey, d_tag)
                    .map(|n| format!("https://nostr.blue/music/track/{}", n))
                    .unwrap_or_else(|| format!("https://nostr.blue/music/track/{}", self.id))
            }
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                crate::stores::nostr_music::episode_share_bech32(pubkey, addr)
                    .map(|n| format!("https://nostr.blue/podcast/nostr/episode/{}", n))
                    .unwrap_or_else(|| {
                        format!("https://nostr.blue/podcast/nostr/episode/{}", self.id)
                    })
            }
            TrackSource::RssPodcast {
                podcast_id,
                episode_guid,
                feed_url,
                ..
            } => {
                let id_str = podcast_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| feed_url.clone());
                format!(
                    "https://nostr.blue/podcast/rss/episode/{}/{}",
                    urlencoding::encode(&id_str),
                    urlencoding::encode(episode_guid),
                )
            }
            TrackSource::RssMusic {
                feed_id, episode_id, ..
            } => {
                format!(
                    "https://nostr.blue/music/track/rss:{}:{}",
                    feed_id, episode_id,
                )
            }
            TrackSource::Radio { pubkey, d_tag, .. } => {
                crate::utils::radio::build_station_naddr(pubkey, d_tag)
                    .or_else(|| build_naddr(KIND_RADIO_STATION, pubkey, d_tag))
                    .map(|n| format!("https://nostr.blue/radio/{}", n))
                    .unwrap_or_else(|| format!("https://nostr.blue/radio/{}", self.id))
            }
            TrackSource::Bible {
                translation,
                book,
                chapter,
                ..
            } => {
                format!(
                    "https://nostr.blue/faith/bible/{}/{}/{}",
                    translation, book, chapter
                )
            }
            TrackSource::Quran { surah, ayah, .. } => match ayah {
                Some(a) => format!("https://nostr.blue/faith/quran/{}?ayah={}", surah, a),
                None => format!("https://nostr.blue/faith/quran/{}", surah),
            },
        }
    }
    fn resolve_image_url<'a>(
        episode: &'a PodcastIndexEpisode,
        feed: &'a PodcastFeed,
        chart_image: Option<&'a str>,
    ) -> Option<&'a str> {
        episode
            .image
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(chart_image.filter(|s| !s.is_empty()))
            .or(episode.feed_image.as_deref().filter(|s| !s.is_empty()))
            .or(feed.get_image())
    }

    /// Create MusicTrack from RSS music album track (Podcast Index medium="music")
    pub fn from_rss_music_track(
        episode: &PodcastIndexEpisode,
        feed: &PodcastFeed,
        chart_image: Option<&str>,
    ) -> Self {
        let value_block = episode.value.as_ref().or(feed.value.as_ref()).map(|v| {
            let model = v.model.as_ref();
            crate::utils::podcast::ValueBlock {
                value_type: model
                    .and_then(|m| m.model_type.clone())
                    .unwrap_or_else(|| "lightning".to_string()),
                method: model
                    .and_then(|m| m.method.clone())
                    .unwrap_or_else(|| "keysend".to_string()),
                suggested: model
                    .and_then(|m| m.suggested.as_ref())
                    .and_then(|s| s.parse().ok()),
                recipients: v
                    .destinations
                    .iter()
                    .map(|d| crate::utils::podcast::ValueRecipient {
                        name: d.name.clone(),
                        recipient_type: d.dest_type.clone().unwrap_or_else(|| "node".to_string()),
                        address: d.address.clone().unwrap_or_default(),
                        custom_key: d.custom_key.clone(),
                        custom_value: d.custom_value.clone(),
                        split: d.split.unwrap_or(100),
                        fee: d.fee,
                    })
                    .collect(),
                time_splits: Vec::new(),
            }
        });
        Self {
            id: episode.id.to_string(),
            title: episode.title.clone(),
            artist: feed.author.clone().unwrap_or_else(|| feed.title.clone()),
            album: Some(feed.title.clone()),
            media_url: episode.enclosure_url.clone().unwrap_or_default(),
            album_art_url: Self::resolve_image_url(episode, feed, chart_image).map(String::from),
            artist_art_url: feed.get_image().filter(|s| !s.is_empty()).map(String::from),
            duration: episode.duration.map(|d| d as u32),
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source: TrackSource::RssMusic {
                feed_id: feed.id,
                feed_url: feed.url.clone(),
                episode_id: episode.id,
                album_title: feed.title.clone(),
                artist: feed.author.clone(),
            },
            msat_total: None,
            created_at: episode.date_published.map(|d| d as u64),
            is_podcast: false,
            is_live_stream: false,
            value_block,
            chapters_url: episode.chapters_url.clone(),
            transcripts: Vec::new(),
            description: episode.description.clone(),
            alternate_enclosures: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub enum PlayerViewMode {
    #[default]
    Bar,
    Expanded,
    Floating,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopMode {
    #[default]
    None,
    Queue,
    Track,
}

impl LoopMode {
    pub fn next(self) -> Self {
        match self {
            LoopMode::None => LoopMode::Queue,
            LoopMode::Queue => LoopMode::Track,
            LoopMode::Track => LoopMode::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track_with_source(source: TrackSource) -> MusicTrack {
        MusicTrack {
            id: "t1".to_string(),
            title: "Test".to_string(),
            artist: "Reader".to_string(),
            album: None,
            media_url: "https://example.com/audio.mp3".to_string(),
            album_art_url: None,
            artist_art_url: None,
            duration: None,
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source,
            msat_total: None,
            created_at: None,
            is_podcast: false,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        }
    }

    #[test]
    fn scripture_share_urls_use_canonical_faith_paths() {
        let bible = track_with_source(TrackSource::Bible {
            translation: "BSB".to_string(),
            book: "JHN".to_string(),
            chapter: 3,
            reader: "Gilbert".to_string(),
        });
        assert_eq!(bible.share_url(), "https://nostr.blue/faith/bible/BSB/JHN/3");

        let quran_surah = track_with_source(TrackSource::Quran {
            reciter: "ar.alafasy".to_string(),
            surah: 2,
            ayah: None,
        });
        assert_eq!(quran_surah.share_url(), "https://nostr.blue/faith/quran/2");

        let quran_ayah = track_with_source(TrackSource::Quran {
            reciter: "ar.alafasy".to_string(),
            surah: 2,
            ayah: Some(255),
        });
        assert_eq!(
            quran_ayah.share_url(),
            "https://nostr.blue/faith/quran/2?ayah=255"
        );
    }
}

