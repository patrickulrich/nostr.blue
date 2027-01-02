//! Canonical identity & grouping keys for the unified offline audio layer.
//!
//! Tracks arrive from multiple surfaces (Podcast Index API, direct RSS sync,
//! Nostr inline embeds, Wavlake, Bible API, Quran API). This module produces a
//! single canonical track ID and collection/show key for every `TrackSource`,
//! while preserving lookup compatibility with legacy IDs already stored in
//! existing `downloads.db` rows.

use crate::stores::audio::music_player::MusicTrack;
use crate::stores::audio::nostr_music::{PodcastAddr, TrackSource};

/// Normalize a feed URL for deterministic keying: trim whitespace, lowercase
/// scheme + authority, drop default `:80` / `:443` ports, and trim trailing `/`.
pub fn normalize_feed_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = reqwest::Url::parse(trimmed) {
        let is_default_port = matches!(
            (parsed.scheme(), parsed.port()),
            ("http", Some(80)) | ("https", Some(443))
        );
        if is_default_port {
            let _ = parsed.set_port(None);
        }
        let mut normalized = parsed.to_string();
        while normalized.ends_with('/') && normalized.len() > parsed.scheme().len() + 3 {
            normalized.pop();
        }
        return normalized;
    }
    trimmed.trim_end_matches('/').to_string()
}

/// Canonical track ID for an RSS podcast episode.
///
/// Prefers the normalized feed URL + episode GUID so Podcast Index episodes,
/// direct RSS-synced episodes, and inline embeds resolve to the exact same ID.
/// Falls back to numeric `podcast_id` only when `feed_url` is absent.
pub fn canonical_rss_podcast_id(
    feed_url: &str,
    podcast_id: Option<u64>,
    episode_guid: &str,
) -> String {
    let norm_url = normalize_feed_url(feed_url);
    let guid = episode_guid.trim();
    if !norm_url.is_empty() {
        format!("rss-podcast:{norm_url}:{guid}")
    } else if let Some(pid) = podcast_id {
        format!("rss-podcast:{pid}:{guid}")
    } else {
        format!("rss-podcast:unknown:{guid}")
    }
}

/// Canonical offline storage ID for any playable `MusicTrack`.
pub fn canonical_track_id(track: &MusicTrack) -> String {
    match &track.source {
        TrackSource::RssPodcast {
            feed_url,
            podcast_id,
            episode_guid,
            ..
        } => canonical_rss_podcast_id(feed_url, *podcast_id, episode_guid),
        TrackSource::NostrPodcast { addr, .. } => match addr {
            PodcastAddr::Legacy { coordinate, .. } => format!("nostr-podcast:{coordinate}"),
            PodcastAddr::F4 { event_id } => format!("nostr-podcast:f4:{event_id}"),
        },
        TrackSource::RssMusic {
            feed_id,
            feed_url,
            episode_id,
            ..
        } => {
            let norm = normalize_feed_url(feed_url);
            if !norm.is_empty() {
                format!("rss-music:{norm}:{episode_id}")
            } else {
                format!("rss-music:{feed_id}:{episode_id}")
            }
        }
        TrackSource::Nostr { coordinate, .. } => coordinate.clone(),
        TrackSource::Wavlake { .. } => format!("wavlake:{}", track.id),
        TrackSource::Radio { coordinate, .. } => coordinate.clone(),
        TrackSource::Bible {
            translation,
            book,
            chapter,
            reader,
        } => format!(
            "bible:{}:{}:{}:{}",
            translation.to_ascii_lowercase(),
            book.to_ascii_uppercase(),
            chapter,
            reader.to_ascii_lowercase()
        ),
        TrackSource::Quran { reciter, surah, ayah } => {
            // Preserve per-ayah uniqueness embedded in `track.id` (e.g. `quran-{surah}-{reciter}-{ayah}`).
            if track.id.starts_with("quran-") {
                track.id.clone()
            } else if let Some(a) = ayah {
                format!("quran:{}:{}:{}", reciter.to_ascii_lowercase(), surah, a)
            } else {
                format!("quran:{}:{}:{}", reciter.to_ascii_lowercase(), surah, track.id)
            }
        }
    }
}

/// Return all IDs that may match a track in existing storage/progress tables,
/// ordered from canonical ID first to legacy/current `track.id` fallbacks.
pub fn lookup_id_candidates(track: &MusicTrack) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    let canonical = canonical_track_id(track);
    if !canonical.is_empty() {
        out.push(canonical);
    }
    if !track.id.is_empty() && !out.contains(&track.id) {
        out.push(track.id.clone());
    }
    match &track.source {
        TrackSource::RssPodcast {
            podcast_id,
            episode_guid,
            feed_url,
            ..
        } => {
            if let Some(pid) = podcast_id {
                let legacy_pi = format!("rss-podcast:{pid}:{episode_guid}");
                if !out.contains(&legacy_pi) {
                    out.push(legacy_pi);
                }
                let legacy_embed = format!("pi-ep-{episode_guid}");
                if !out.contains(&legacy_embed) {
                    out.push(legacy_embed);
                }
            }
            if !feed_url.is_empty() {
                let raw_rss = format!("rss-podcast:{feed_url}:{episode_guid}");
                if !out.contains(&raw_rss) {
                    out.push(raw_rss);
                }
            }
        }
        TrackSource::NostrPodcast { addr, .. } => match addr {
            PodcastAddr::Legacy { coordinate, .. } => {
                if !out.contains(coordinate) {
                    out.push(coordinate.clone());
                }
            }
            PodcastAddr::F4 { event_id } => {
                if !out.contains(event_id) {
                    out.push(event_id.clone());
                }
            }
        },
        TrackSource::Wavlake { .. } if !track.id.is_empty() && !out.contains(&track.id) => {
            out.push(track.id.clone());
        }
        _ => {}
    }
    out
}

/// Canonical show / album / scripture grouping key for offline browsing and
/// per-show settings (playback speed, skip intro/outro, auto-download).
pub fn canonical_collection_key(track: &MusicTrack) -> Option<String> {
    match &track.source {
        TrackSource::RssPodcast {
            feed_url,
            podcast_id,
            ..
        } => {
            let norm = normalize_feed_url(feed_url);
            if !norm.is_empty() {
                Some(format!("rss:{norm}"))
            } else {
                podcast_id.map(|id| format!("rss:id:{id}"))
            }
        }
        TrackSource::NostrPodcast { pubkey, addr, .. } => Some(match addr {
            PodcastAddr::Legacy { coordinate, .. } => format!("nostr:{coordinate}"),
            PodcastAddr::F4 { .. } => format!("nostr:f4:{pubkey}"),
        }),
        TrackSource::RssMusic {
            feed_url, feed_id, ..
        } => {
            let norm = normalize_feed_url(feed_url);
            if !norm.is_empty() {
                Some(format!("rssmusic:{norm}"))
            } else {
                Some(format!("rssmusic:id:{feed_id}"))
            }
        }
        TrackSource::Wavlake { album_id, .. } if !album_id.is_empty() => {
            Some(format!("wavlake:album:{album_id}"))
        }
        TrackSource::Nostr { pubkey, .. } => Some(format!("nostr:music:{pubkey}")),
        TrackSource::Bible {
            translation, book, ..
        } => Some(format!(
            "bible:{}:{}",
            translation.to_ascii_lowercase(),
            book.to_ascii_uppercase()
        )),
        TrackSource::Quran { reciter, surah, .. } => {
            Some(format!("quran:{}:{}", reciter.to_ascii_lowercase(), surah))
        }
        TrackSource::Radio { .. } | TrackSource::Wavlake { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rss_track(id: &str, feed_url: &str, pid: Option<u64>, guid: &str) -> MusicTrack {
        MusicTrack {
            id: id.to_string(),
            title: "Ep 1".to_string(),
            artist: "Show".to_string(),
            album: Some("Show".to_string()),
            media_url: "https://cdn.example.com/ep1.mp3".to_string(),
            album_art_url: None,
            artist_art_url: None,
            duration: Some(1800),
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source: TrackSource::RssPodcast {
                feed_url: feed_url.to_string(),
                podcast_id: pid,
                episode_guid: guid.to_string(),
                podcast_title: "Show".to_string(),
            },
            msat_total: None,
            created_at: Some(1_700_000_000),
            is_podcast: true,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        }
    }

    #[test]
    fn rss_podcast_canonical_id_matches_across_pi_rss_and_embed() {
        let from_rss = sample_rss_track(
            "rss-podcast:https://example.com/feed.xml:guid-42",
            "https://example.com/feed.xml",
            None,
            "guid-42",
        );
        let from_pi = sample_rss_track(
            "rss-podcast:999:12345",
            "HTTPS://Example.COM:443/feed.xml/",
            Some(999),
            "guid-42",
        );
        let from_embed = sample_rss_track(
            "pi-ep-12345",
            "https://example.com/feed.xml",
            Some(999),
            "guid-42",
        );
        let c1 = canonical_track_id(&from_rss);
        let c2 = canonical_track_id(&from_pi);
        let c3 = canonical_track_id(&from_embed);
        assert_eq!(c1, c2);
        assert_eq!(c2, c3);
        assert_eq!(c1, "rss-podcast:https://example.com/feed.xml:guid-42");

        // Legacy IDs remain in lookup candidates so existing SQLite rows still hit.
        let cands = lookup_id_candidates(&from_pi);
        assert!(cands.contains(&c1));
        assert!(cands.contains(&"rss-podcast:999:12345".to_string()));
        assert!(cands.contains(&"rss-podcast:999:guid-42".to_string()));
    }

    #[test]
    fn scripture_collection_keys_are_distinct_from_podcasts() {
        let mut bible = sample_rss_track("bible-BSB-JHN-3-gilbert", "", None, "");
        bible.source = TrackSource::Bible {
            translation: "BSB".to_string(),
            book: "jhn".to_string(),
            chapter: 3,
            reader: "Gilbert".to_string(),
        };
        assert_eq!(canonical_track_id(&bible), "bible:bsb:JHN:3:gilbert");
        assert_eq!(
            canonical_collection_key(&bible).as_deref(),
            Some("bible:bsb:JHN")
        );

        let mut quran = sample_rss_track("quran-1-ar.alafasy-1", "", None, "");
        quran.source = TrackSource::Quran {
            reciter: "ar.alafasy".to_string(),
            surah: 1,
            ayah: Some(1),
        };
        assert_eq!(canonical_track_id(&quran), "quran-1-ar.alafasy-1");
        assert_eq!(
            canonical_collection_key(&quran).as_deref(),
            Some("quran:ar.alafasy:1")
        );
    }
}
