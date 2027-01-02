//! Pure podcast episode DTO and conversions to `MusicTrack`.
//!
//! Lives in `stores::audio` so background download sync and audio playback
//! never depend upward on UI components. Route helpers stay alongside the
//! episode card component (`components::podcast::episode_card`).
#![cfg_attr(not(any(feature = "podcasts", feature = "native")), allow(dead_code))]

use crate::services::podcast_index::{Episode as PodcastIndexEpisode, PodcastFeed};
use crate::services::podcast_rss::{RssEpisode, RssPodcast};
use crate::stores::music_player::MusicTrack;
use crate::stores::nostr_music::{PodcastAddr, TrackSource};
use crate::utils::podcast::{
    FundingLink, Person, PodcastEpisode, Soundbite, TranscriptRef, ValueBlock,
};

/// Unified podcast episode for display and playback.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayEpisode {
    /// Unique identifier
    pub id: String,
    /// Episode title
    pub title: String,
    /// Episode description/show notes
    pub description: Option<String>,
    /// Episode image URL
    pub image: Option<String>,
    /// Audio URL
    pub audio_url: String,
    /// Duration in seconds
    pub duration: Option<u64>,
    /// Publication date string
    pub pub_date: Option<String>,
    /// Created/published timestamp (seconds since epoch) for sorting
    pub created_at: u64,
    /// Season number
    pub season: Option<u32>,
    /// Episode number
    pub episode_number: Option<u32>,
    /// Chapters URL (JSON format)
    pub chapters_url: Option<String>,
    /// Has transcript available
    pub has_transcript: bool,
    /// Podcast title (for display)
    pub podcast_title: String,
    /// Podcast image (fallback)
    pub podcast_image: Option<String>,
    /// Track source for player
    pub source: TrackSource,
    /// V4V configuration
    pub value: Option<ValueBlock>,
    /// Transcripts for the episode
    pub transcripts: Vec<TranscriptRef>,
    /// Soundbites for previews
    pub soundbites: Vec<Soundbite>,
    /// Episode-level persons/guests
    pub persons: Vec<Person>,
    /// Episode location (`podcast:location`)
    pub location: Option<String>,
    /// Alternate enclosures (`podcast:alternateEnclosure`)
    pub alternate_enclosures: Vec<crate::services::podcast_rss::AlternateEnclosure>,
    /// Episode-level (or inherited channel-level) funding links (`podcast:funding`)
    pub funding: Vec<FundingLink>,
    /// Whether this is a live streaming episode
    pub is_live: bool,
}

impl DisplayEpisode {
    /// Create from Nostr podcast episode
    pub fn from_nostr_episode(
        episode: &PodcastEpisode,
        podcast_title: &str,
        podcast_image: Option<&str>,
    ) -> Self {
        Self {
            id: episode.event_id.clone(),
            title: episode.title.clone(),
            description: episode.description.clone(),
            image: episode.image.clone(),
            audio_url: episode.audio_url.clone(),
            duration: episode.duration,
            pub_date: episode.pubdate.clone(),
            created_at: episode.created_at,
            season: episode.season,
            episode_number: episode.episode_number,
            chapters_url: episode.chapters_url.clone(),
            has_transcript: !episode.transcripts.is_empty(),
            podcast_title: podcast_title.to_string(),
            podcast_image: podcast_image.map(|s| s.to_string()),
            source: TrackSource::NostrPodcast {
                pubkey: episode.pubkey.clone(),
                podcast_title: podcast_title.to_string(),
                addr: if episode.source_kind == crate::utils::podcast::KIND_F4_EPISODE {
                    PodcastAddr::F4 {
                        event_id: episode.event_id.clone(),
                    }
                } else {
                    PodcastAddr::Legacy {
                        coordinate: episode.coordinate.clone(),
                        d_tag: episode.d_tag.clone(),
                    }
                },
            },
            value: episode.value.clone(),
            transcripts: episode.transcripts.clone(),
            soundbites: episode.soundbites.clone(),
            persons: Vec::new(),
            location: None,
            alternate_enclosures: Vec::new(),
            funding: Vec::new(),
            is_live: false,
        }
    }

    /// Create from RSS episode
    pub fn from_rss_episode(episode: &RssEpisode, podcast: &RssPodcast) -> Self {
        let created_at = episode
            .pub_date
            .as_ref()
            .and_then(|d| parse_rfc2822_to_timestamp(d))
            .unwrap_or(0);
        Self {
            id: crate::stores::downloads::identity::canonical_rss_podcast_id(
                &podcast.feed_url,
                None,
                &episode.guid,
            ),
            title: episode.title.clone(),
            description: episode.description.clone(),
            image: episode.image.clone(),
            audio_url: episode.enclosure_url.clone(),
            duration: episode.duration,
            pub_date: episode.pub_date.clone(),
            created_at,
            season: episode.season,
            episode_number: episode.episode_number,
            chapters_url: episode.chapters_url.clone(),
            has_transcript: !episode.transcripts.is_empty(),
            podcast_title: podcast.title.clone(),
            podcast_image: podcast.image.clone(),
            source: TrackSource::RssPodcast {
                feed_url: podcast.feed_url.clone(),
                podcast_id: None,
                episode_guid: episode.guid.clone(),
                podcast_title: podcast.title.clone(),
            },
            value: episode.value.clone().or(podcast.value.clone()),
            transcripts: episode.transcripts.clone(),
            soundbites: episode.soundbites.clone(),
            persons: if episode.persons.is_empty() {
                podcast.persons.clone()
            } else {
                episode.persons.clone()
            },
            location: episode.location.clone(),
            alternate_enclosures: episode.alternate_enclosures.clone(),
            funding: if episode.funding.is_empty() {
                podcast.funding.clone()
            } else {
                episode.funding.clone()
            },
            is_live: false,
        }
    }

    /// Create from Podcast Index API episode
    pub fn from_podcast_index_episode(episode: &PodcastIndexEpisode, feed: &PodcastFeed) -> Self {
        let created_at = episode
            .date_published
            .and_then(|ts| u64::try_from(ts).ok())
            .unwrap_or(0);
        let pub_date = episode.date_published.map(|ts| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|dt| dt.format("%b %d, %Y").to_string())
                .unwrap_or_else(|| "Unknown date".to_string())
        });
        let mut transcripts: Vec<TranscriptRef> = episode
            .transcripts
            .iter()
            .filter_map(|t| {
                let url = t.url.clone()?;
                Some(TranscriptRef {
                    url,
                    transcript_type: t
                        .transcript_type
                        .clone()
                        .unwrap_or_else(|| "text/plain".to_string()),
                    language: t.language.clone(),
                    rel: t.rel.clone(),
                })
            })
            .collect();
        if transcripts.is_empty()
            && let Some(ref url) = episode.transcript_url
            && !url.is_empty()
        {
            transcripts.push(TranscriptRef {
                url: url.clone(),
                transcript_type: "text/plain".to_string(),
                language: None,
                rel: None,
            });
        }
        let mut soundbites: Vec<Soundbite> = episode
            .soundbites
            .iter()
            .filter_map(|s| {
                Some(Soundbite {
                    start_time: s.start_time?,
                    duration: s.duration?,
                    title: s.title.clone(),
                })
            })
            .collect();
        if soundbites.is_empty()
            && let Some(ref sb) = episode.soundbite
            && let (Some(start_time), Some(duration)) = (sb.start_time, sb.duration)
        {
            soundbites.push(Soundbite {
                start_time,
                duration,
                title: sb.title.clone(),
            });
        }
        let persons: Vec<Person> = episode
            .persons
            .iter()
            .filter_map(|p| {
                let name = p.name.as_deref()?.trim();
                if name.is_empty() {
                    return None;
                }
                Some(Person {
                    name: name.to_string(),
                    role: p
                        .role
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .or_else(|| Some("host".to_string())),
                    group: p
                        .group
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .or_else(|| Some("cast".to_string())),
                    img: p.img.clone(),
                    href: p.href.clone(),
                })
            })
            .collect();
        let has_transcript = !transcripts.is_empty();
        let ep_guid = episode
            .guid
            .as_deref()
            .filter(|g| !g.is_empty())
            .map(String::from)
            .unwrap_or_else(|| episode.id.to_string());
        Self {
            id: crate::stores::downloads::identity::canonical_rss_podcast_id(
                &feed.url,
                Some(feed.id),
                &ep_guid,
            ),
            title: episode.title.clone(),
            description: episode.description.clone(),
            image: episode.get_image().map(|s| s.to_string()),
            audio_url: episode.enclosure_url.clone().unwrap_or_default(),
            duration: episode.duration,
            pub_date,
            created_at,
            season: episode.season,
            episode_number: episode.episode,
            chapters_url: episode.chapters_url.clone(),
            has_transcript,
            podcast_title: feed.title.clone(),
            podcast_image: feed.get_image().map(|s| s.to_string()),
            source: TrackSource::RssPodcast {
                feed_url: feed.url.clone(),
                podcast_id: Some(feed.id),
                episode_guid: ep_guid,
                podcast_title: feed.title.clone(),
            },
            value: episode.value.as_ref().or(feed.value.as_ref()).map(|v| {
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
                        .and_then(|s| crate::utils::podcast::parse_suggested_btc(s)),
                    recipients: v
                        .destinations
                        .iter()
                        .map(|d| crate::utils::podcast::ValueRecipient {
                            name: d.name.clone(),
                            recipient_type: d
                                .dest_type
                                .clone()
                                .unwrap_or_else(|| "node".to_string()),
                            address: d.address.clone().unwrap_or_default(),
                            custom_key: d.custom_key.clone(),
                            custom_value: d.custom_value.clone(),
                            split: d.split.unwrap_or(100),
                            fee: d.fee,
                        })
                        .collect(),
                    time_splits: Vec::new(),
                }
            }),
            transcripts,
            soundbites,
            persons,
            location: None,
            alternate_enclosures: Vec::new(),
            funding: feed
                .funding
                .as_ref()
                .and_then(|f| {
                    let url = f.url.as_deref()?.trim();
                    if url.is_empty() {
                        return None;
                    }
                    Some(FundingLink {
                        url: url.to_string(),
                        name: f
                            .message
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from),
                    })
                })
                .into_iter()
                .collect(),
            is_live: episode
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("live")),
        }
    }

    /// Create from Podcast Index API live episode
    pub fn from_podcast_index_live_episode(
        episode: &PodcastIndexEpisode,
        feed: &PodcastFeed,
    ) -> Self {
        let mut ep = Self::from_podcast_index_episode(episode, feed);
        ep.is_live = true;
        ep.created_at = crate::platform::timestamp::now_secs();
        ep
    }

    /// Convert to MusicTrack for player
    pub fn to_music_track(&self) -> MusicTrack {
        MusicTrack {
            id: self.id.clone(),
            title: self.title.clone(),
            artist: self.podcast_title.clone(),
            artist_npub: None,
            artist_id: None,
            artist_art_url: None,
            album: None,
            album_id: None,
            duration: self.duration.map(|d| d.min(u32::MAX as u64) as u32),
            media_url: self.audio_url.clone(),
            album_art_url: self.image.clone().or(self.podcast_image.clone()),
            msat_total: None,
            created_at: (self.created_at > 0).then_some(self.created_at),
            source: self.source.clone(),
            is_podcast: true,
            is_live_stream: self.is_live,
            value_block: self.value.clone(),
            chapters_url: self.chapters_url.clone(),
            transcripts: self.transcripts.clone(),
            description: self.description.clone(),
            alternate_enclosures: self.alternate_enclosures.clone(),
        }
    }
}

/// Parse date string to Unix timestamp for sorting
fn parse_rfc2822_to_timestamp(date_str: &str) -> Option<u64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(date_str) {
        let ts = dt.timestamp();
        if ts >= 0 {
            return Some(ts as u64);
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
        let ts = dt.timestamp();
        return if ts >= 0 { Some(ts as u64) } else { None };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::podcast_index::{
        Episode as PiEpisode, FundingInfo, PersonInfo, PodcastFeed, ValueBlock as PiValueBlock,
        ValueDestination, ValueModel,
    };

    fn sample_rss_podcast() -> RssPodcast {
        RssPodcast {
            guid: "show-guid".into(),
            title: "Test Show".into(),
            description: None,
            author: None,
            image: None,
            link: None,
            language: None,
            categories: Vec::new(),
            episodes: Vec::new(),
            live_items: Vec::new(),
            feed_url: "https://example.com/feed.xml".into(),
            funding: vec![FundingLink {
                url: "https://example.com/show-donate".into(),
                name: Some("Support Show".into()),
            }],
            value: None,
            locked: false,
            medium: None,
            persons: vec![Person {
                name: "Show Host".into(),
                role: Some("host".into()),
                group: Some("cast".into()),
                img: None,
                href: None,
            }],
            trailer: None,
            license: None,
            podroll: Vec::new(),
            explicit: false,
        }
    }

    fn sample_rss_episode() -> RssEpisode {
        RssEpisode {
            guid: "ep-1".into(),
            title: "Episode 1".into(),
            description: None,
            enclosure_url: "https://example.com/ep1.mp3".into(),
            enclosure_type: "audio/mpeg".into(),
            enclosure_length: None,
            pub_date: None,
            duration: Some(600),
            image: None,
            season: None,
            episode_number: None,
            episode_type: None,
            chapters_url: None,
            transcripts: Vec::new(),
            soundbites: Vec::new(),
            persons: Vec::new(),
            value: None,
            location: None,
            alternate_enclosures: Vec::new(),
            funding: Vec::new(),
        }
    }

    #[test]
    fn from_rss_episode_inherits_channel_persons_and_funding_when_item_omits_them() {
        let podcast = sample_rss_podcast();
        let episode = sample_rss_episode();
        let display = DisplayEpisode::from_rss_episode(&episode, &podcast);
        assert_eq!(display.persons.len(), 1);
        assert_eq!(display.persons[0].name, "Show Host");
        assert_eq!(display.funding.len(), 1);
        assert_eq!(display.funding[0].url, "https://example.com/show-donate");
    }

    #[test]
    fn from_rss_episode_prefers_item_persons_and_funding_when_present() {
        let podcast = sample_rss_podcast();
        let mut episode = sample_rss_episode();
        episode.persons = vec![Person {
            name: "Special Guest".into(),
            role: Some("guest".into()),
            group: Some("cast".into()),
            img: None,
            href: None,
        }];
        episode.funding = vec![FundingLink {
            url: "https://example.com/ep-sponsor".into(),
            name: Some("Sponsor Ep 1".into()),
        }];
        let display = DisplayEpisode::from_rss_episode(&episode, &podcast);
        assert_eq!(display.persons.len(), 1);
        assert_eq!(display.persons[0].name, "Special Guest");
        assert_eq!(display.funding.len(), 1);
        assert_eq!(display.funding[0].url, "https://example.com/ep-sponsor");
    }

    #[test]
    fn from_podcast_index_episode_defaults_person_role_group_and_converts_suggested_btc() {
        let feed = PodcastFeed {
            id: 42,
            title: "PI Show".into(),
            url: "https://example.com/pi.xml".into(),
            funding: Some(FundingInfo {
                url: Some("https://example.com/fund".into()),
                message: Some("Back the show".into()),
            }),
            value: Some(PiValueBlock {
                model: Some(ValueModel {
                    model_type: Some("lightning".into()),
                    method: Some("keysend".into()),
                    suggested: Some("0.00000005000".into()),
                }),
                destinations: vec![ValueDestination {
                    name: Some("Host".into()),
                    address: Some("03abcdef".into()),
                    dest_type: Some("node".into()),
                    split: Some(100),
                    custom_key: None,
                    custom_value: None,
                    fee: None,
                }],
            }),
            ..Default::default()
        };
        let ep = PiEpisode {
            id: 100,
            title: "PI Ep".into(),
            guid: Some("pi-ep-100".into()),
            description: None,
            link: None,
            enclosure_url: Some("https://example.com/pi.mp3".into()),
            enclosure_type: None,
            enclosure_length: None,
            duration: Some(300),
            image: None,
            feed_image: None,
            feed_id: Some(42),
            feed_title: Some("PI Show".into()),
            feed_url: Some("https://example.com/pi.xml".into()),
            podcast_guid: None,
            date_published: Some(1_700_000_000),
            season: None,
            episode: None,
            episode_type: None,
            feed_dead: None,
            feed_duplicate_of: None,
            status: None,
            transcript_url: None,
            transcripts: Vec::new(),
            chapters_url: None,
            soundbite: None,
            soundbites: Vec::new(),
            persons: vec![PersonInfo {
                id: None,
                name: Some("Alice".into()),
                role: None,
                group: Some("  ".into()),
                href: None,
                img: None,
            }],
            social_interact: Vec::new(),
            value: None,
        };
        let display = DisplayEpisode::from_podcast_index_episode(&ep, &feed);
        assert_eq!(display.persons.len(), 1);
        assert_eq!(display.persons[0].role.as_deref(), Some("host"));
        assert_eq!(display.persons[0].group.as_deref(), Some("cast"));
        assert_eq!(display.funding.len(), 1);
        assert_eq!(display.funding[0].url, "https://example.com/fund");
        assert_eq!(
            display.value.as_ref().and_then(|v| v.suggested_sats()),
            Some(5)
        );
    }
}
