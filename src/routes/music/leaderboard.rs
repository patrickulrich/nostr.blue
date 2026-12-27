use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{self, ArrowLeftIcon, StarFilledIcon};
use crate::components::PublishQueueIndicator;
use crate::hooks::{use_nostr_resource_public, NostrResourceState};
use crate::routes::Route;
use crate::services::podcast_index;
use crate::services::wavlake::WavlakeAPI;
use crate::stores::music_player::{MusicTrack, KIND_MUSIC_VOTE};
use crate::stores::nostr_music::TrackSource;
use crate::stores::{music_player, nostr_client};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind, SingleLetterTag, Timestamp};

use std::collections::{HashMap, HashSet};
/// Track reference extracted from vote event
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TrackRef {
    /// Nostr track coordinate (kind:pubkey:d-tag)
    Nostr(String),
    /// Wavlake track ID
    Wavlake(String),
    /// RSS Music episode ID (Podcasting 2.0 medium="music")
    RssMusic {
        feed_id: Option<u64>,
        episode_id: u64,
    },
}
/// Vote data for a single track
#[derive(Clone, Debug, PartialEq)]
struct VoteData {
    track_ref: TrackRef,
    title: String,
    artist: String,
    image: Option<String>,
    votes: usize,
    voters: HashSet<String>,
}
/// Leaderboard entry with resolved track for playback
#[derive(Clone, Debug, PartialEq)]
struct LeaderboardEntry {
    rank: usize,
    vote_data: VoteData,
    /// Resolved MusicTrack for playback (None if we couldn't resolve it)
    music_track: Option<MusicTrack>,
}
#[component]
pub fn MusicLeaderboard() -> Element {
    let leaderboard = use_nostr_resource_public(move || async move { fetch_leaderboard_data().await });
    let leaderboard_state = leaderboard.state();
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 nb-audio-header border-b border-border",
                div { class: "max-w-4xl mx-auto px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::MusicHome {},
                            aria_label: "Back to Music",
                            class: "p-2 -ml-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold nb-font-editorial text-foreground truncate", "Music Leaderboard" }
                    }
                    PublishQueueIndicator {}
                }
            }
            div { class: "max-w-4xl mx-auto p-4 space-y-6",
                div { class: "bg-card p-5 rounded-2xl border border-border",
                    p { class: "text-muted-foreground text-sm",
                        "Top 10 most voted songs of the week from the community."
                    }
                    p { class: "text-xs text-muted-foreground mt-1.5",
                        "One vote per person. Voting for a new song replaces your previous vote."
                    }
                }
                match &*leaderboard_state.read() {
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "bg-destructive/10 border border-destructive/25 text-destructive p-4 rounded-xl text-sm",
                            "Failed to load leaderboard: {e}"
                        }
                    },
                    NostrResourceState::Loading | NostrResourceState::Initializing => rsx! {
                        div { class: "space-y-4",
                            for i in 0..10 {
                                div {
                                    key: "{i}",
                                    class: "bg-card p-4 rounded-2xl border border-border animate-pulse",
                                    div { class: "flex items-center gap-4",
                                        div { class: "w-8 h-8 bg-muted rounded-full" }
                                        div { class: "w-14 h-14 bg-muted rounded-lg" }
                                        div { class: "flex-1 space-y-2",
                                            div { class: "h-4 bg-muted rounded w-48" }
                                            div { class: "h-3 bg-muted rounded w-32" }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    NostrResourceState::Loaded(data) if !data.is_empty() => rsx! {
                        div { class: "space-y-3",
                            for entry in data.iter() {
                                LeaderboardCard { key: "{entry.rank}", entry: entry.clone() }
                            }
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! {
                        div { class: "flex flex-col items-center justify-center py-14 text-center gap-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                                StarFilledIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-lg font-semibold", "No Votes Yet" }
                            p { class: "text-sm text-muted-foreground",
                                "Be the first to vote for your favorite songs!"
                            }
                        }
                    },
                    NostrResourceState::AuthRequired => rsx! {},
                }
            }
        }
    }
}
/// Individual leaderboard card component
#[component]
fn LeaderboardCard(entry: LeaderboardEntry) -> Element {
    let rank_class = match entry.rank {
        1 => {
            "w-10 h-10 rounded-full flex items-center justify-center text-sm font-bold bg-amber-500/20 text-amber-600 dark:text-amber-300 border border-amber-500/30 shrink-0"
        }
        2 => {
            "w-10 h-10 rounded-full flex items-center justify-center text-sm font-bold bg-muted text-foreground border border-border shrink-0"
        }
        3 => {
            "w-10 h-10 rounded-full flex items-center justify-center text-sm font-bold bg-orange-500/15 text-orange-700 dark:text-orange-300 border border-orange-500/25 shrink-0"
        }
        _ => {
            "w-10 h-10 rounded-full flex items-center justify-center text-sm font-bold bg-primary/10 text-primary shrink-0"
        }
    };
    let source_badge = match &entry.vote_data.track_ref {
        TrackRef::Nostr(_) => Some("Nostr"),
        TrackRef::Wavlake(_) => Some("Wavlake"),
        TrackRef::RssMusic { .. } => Some("RSS Music"),
    };
    rsx! {
        div { class: "bg-card p-4 rounded-lg border border-border hover:shadow-md transition-all duration-200",
            div { class: "flex items-center gap-4",
                div { class: "{rank_class}", "{entry.rank}" }
                div { class: "w-14 h-14 bg-muted rounded-lg flex items-center justify-center overflow-hidden relative shrink-0",
                    if let Some(ref image) = entry.vote_data.image {
                        img {
                            src: "{image}",
                            alt: "{entry.vote_data.title}",
                            class: "w-full h-full object-cover",
                        }
                    } else {
                        icons::MusicIcon { class: "w-6 h-6 text-muted-foreground" }
                    }
                }
                div { class: "flex-1 min-w-0",
                    h3 { class: "font-medium truncate", "{entry.vote_data.title}" }
                    p { class: "text-sm text-muted-foreground truncate", "{entry.vote_data.artist}" }
                    div { class: "flex items-center gap-2 mt-1",
                        span { class: "text-xs px-2 py-1 bg-red-500/10 text-red-500 rounded-full inline-flex items-center gap-1",
                            icons::HeartIcon { class: "w-3 h-3" }
                            "{entry.vote_data.votes}"
                        }
                        if let Some(badge) = source_badge {
                            span { class: "text-xs px-2 py-1 bg-muted text-muted-foreground rounded-full",
                                "{badge}"
                            }
                        }
                    }
                }
                if let Some(ref track) = entry.music_track {
                    button {
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition inline-flex items-center gap-1.5",
                        onclick: {
                            let t = track.clone();
                            move |_| {
                                music_player::play_track(t.clone(), None, None);
                            }
                        },
                        icons::PlayIcon { class: "w-3.5 h-3.5" }
                        "Play"
                    }
                }
            }
        }
    }
}
/// Fetch and aggregate leaderboard data from Kind 33169 vote events
async fn fetch_leaderboard_data() -> Result<Vec<LeaderboardEntry>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    let one_week_ago = Timestamp::from(
        crate::platform::timestamp::now_secs().saturating_sub(7 * 24 * 60 * 60),
    );
    log::info!(
        "Fetching vote events (kind {}) since {}",
        KIND_MUSIC_VOTE,
        one_week_ago.as_secs()
    );
    let filter = Filter::new()
        .kind(Kind::from(KIND_MUSIC_VOTE))
        .identifier("music-vote")
        .since(one_week_ago)
        .limit(1000);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch vote events: {}", e))?;
    log::info!("Fetched {} vote events", events.len());
    #[derive(Clone)]
    struct ParsedVote {
        track_ref: TrackRef,
        title: String,
        artist: String,
        image: Option<String>,
        created_at: Timestamp,
    }
    let mut latest_per_voter: HashMap<String, ParsedVote> = HashMap::new();
    for event in events {
        let title = event
            .tags
            .iter().find(|t| t.kind() == "title")
            .and_then(|t| t.content())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "Unknown".to_string());
        let artist = event
            .tags
            .iter().find(|t| t.kind() == "artist")
            .and_then(|t| t.content())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "Unknown".to_string());
        let image = event
            .tags
            .iter().find(|t| t.kind() == "image")
            .and_then(|t| t.content())
            .map(|s| s.to_string());
        let source_kind = event
            .tags
            .iter().find(|t| t.kind() == "k")
            .and_then(|t| t.content())
            .map(|s| s.to_string());
        let track_ref = if source_kind.as_deref() == Some("wavlake") {
            let track_id = event
                .tags
                .iter().find(|t| t.kind() == "track_id")
                .and_then(|t| t.content())
                .map(|s| s.to_string())
                .or_else(|| {
                    event
                        .tags
                        .iter().find(|t| t.single_letter_tag() == Some(SingleLetterTag::LOWERCASE_R))
                        .and_then(|t| t.content())
                        .and_then(|url| url.split('/').next_back())
                        .map(|s| s.to_string())
                });
            match track_id {
                Some(id) => TrackRef::Wavlake(id),
                None => continue,
            }
        } else if matches!(source_kind.as_deref(), Some("rss_music") | Some("rss-music") | Some("rss")) {
            let episode_id = event
                .tags
                .iter()
                .find(|t| t.kind() == "episode_id" || t.kind() == "track_id")
                .and_then(|t| t.content())
                .and_then(|s| s.strip_prefix("rss:").unwrap_or(s).rsplit(':').next())
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| {
                    event
                        .tags
                        .iter()
                        .find(|t| t.single_letter_tag() == Some(SingleLetterTag::LOWERCASE_I))
                        .and_then(|t| t.content())
                        .and_then(|s| s.strip_prefix("podcast:item:"))
                        .and_then(|s| s.parse::<u64>().ok())
                });
            let feed_id = event
                .tags
                .iter()
                .find(|t| t.kind() == "feed_id")
                .and_then(|t| t.content())
                .and_then(|s| s.parse::<u64>().ok());
            match episode_id {
                Some(ep_id) => TrackRef::RssMusic {
                    feed_id,
                    episode_id: ep_id,
                },
                None => continue,
            }
        } else {
            let coordinate = event
                .tags
                .iter().find(|t| t.kind() == "a")
                .and_then(|t| t.content())
                .map(|s| s.to_string());
            match coordinate {
                Some(coord) => TrackRef::Nostr(coord),
                None => continue,
            }
        };
        let voter_pubkey = event.pubkey.to_hex();
        let parsed = ParsedVote {
            track_ref,
            title,
            artist,
            image,
            created_at: event.created_at,
        };
        latest_per_voter
            .entry(voter_pubkey)
            .and_modify(|existing| {
                if parsed.created_at > existing.created_at {
                    *existing = parsed.clone();
                }
            })
            .or_insert(parsed);
    }
    let mut vote_map: HashMap<String, VoteData> = HashMap::new();
    for (voter_pubkey, vote) in latest_per_voter {
        let track_key = match &vote.track_ref {
            TrackRef::Nostr(coord) => coord.clone(),
            TrackRef::Wavlake(id) => format!("wavlake:{}", id),
            TrackRef::RssMusic { episode_id, .. } => format!("rss_music:{}", episode_id),
        };
        vote_map
            .entry(track_key)
            .and_modify(|data| {
                data.votes += 1;
                data.voters.insert(voter_pubkey.clone());
            })
            .or_insert(VoteData {
                track_ref: vote.track_ref,
                title: vote.title,
                artist: vote.artist,
                image: vote.image,
                votes: 1,
                voters: HashSet::from([voter_pubkey]),
            });
    }
    let mut sorted_votes: Vec<VoteData> = vote_map.into_values().collect();
    sorted_votes.sort_compact_by_key(|b| std::cmp::Reverse(b.votes));
    let top_10 = sorted_votes.into_iter().take(10).collect::<Vec<_>>();
    log::info!(
        "Top {} tracks identified, resolving for playback...",
        top_10.len()
    );
    let has_signer = nostr_client::has_signer();
    let resolve_futures = top_10
        .into_iter()
        .enumerate()
        .map(|(index, vote_data)| async move {
            let music_track = match &vote_data.track_ref {
                TrackRef::Wavlake(track_id) => {
                    let api = WavlakeAPI::new();
                    match api.get_track(track_id).await {
                        Ok(wt) => Some(MusicTrack::from(wt)),
                        Err(e) => {
                            log::warn!("Failed to fetch Wavlake track {}: {}", track_id, e);
                            create_fallback_track(
                                &vote_data,
                                TrackSource::Wavlake {
                                    artist_id: String::new(),
                                    album_id: String::new(),
                                },
                            )
                        }
                    }
                }
                TrackRef::RssMusic {
                    feed_id,
                    episode_id,
                } => {
                    if !has_signer {
                        None
                    } else {
                        match podcast_index::get_episode_by_id(*episode_id).await {
                            Ok(ep) => {
                                let resolved_feed_id = feed_id.or(ep.feed_id).unwrap_or(0);
                                let feed = if resolved_feed_id > 0 {
                                    podcast_index::get_podcast_by_id(resolved_feed_id)
                                        .await
                                        .ok()
                                } else {
                                    None
                                }
                                .unwrap_or_else(|| podcast_index::PodcastFeed {
                                    id: resolved_feed_id,
                                    title: ep
                                        .feed_title
                                        .clone()
                                        .unwrap_or_else(|| vote_data.artist.clone()),
                                    url: ep.feed_url.clone().unwrap_or_default(),
                                    author: Some(vote_data.artist.clone()),
                                    image: ep.feed_image.clone().or_else(|| vote_data.image.clone()),
                                    podcast_guid: ep.podcast_guid.clone(),
                                    ..Default::default()
                                });
                                Some(MusicTrack::from_rss_music_track(&ep, &feed, None))
                            }
                            Err(e) => {
                                log::warn!(
                                    "Failed to fetch RSS music track {}: {}",
                                    episode_id,
                                    e
                                );
                                None
                            }
                        }
                    }
                }
                TrackRef::Nostr(coordinate) => {
                    let parts: Vec<&str> = coordinate.split(':').collect();
                    if parts.len() >= 3 {
                        let pubkey = parts[1].to_string();
                        let d_tag = parts[2..].join(":");
                        match crate::stores::nostr_music::fetch_nostr_track_by_coordinate(
                            &pubkey, &d_tag, vec![],
                        )
                        .await
                        {
                            Ok(Some(nostr_track)) => Some(MusicTrack::from(nostr_track)),
                            Ok(None) => create_fallback_track(
                                &vote_data,
                                TrackSource::Nostr {
                                    coordinate: coordinate.clone(),
                                    pubkey,
                                    d_tag,
                                },
                            ),
                            Err(e) => {
                                log::warn!("Failed to fetch Nostr track {}: {}", coordinate, e);
                                create_fallback_track(
                                    &vote_data,
                                    TrackSource::Nostr {
                                        coordinate: coordinate.clone(),
                                        pubkey,
                                        d_tag,
                                    },
                                )
                            }
                        }
                    } else {
                        log::warn!("Invalid Nostr coordinate: {}", coordinate);
                        None
                    }
                }
            };
            LeaderboardEntry {
                rank: index + 1,
                vote_data,
                music_track,
            }
        });
    let entries = futures::future::join_all(resolve_futures).await;
    Ok(entries)
}
/// Create a fallback MusicTrack from cached vote data
///
/// Returns None because fallback tracks don't have a playable media_url.
/// This prevents the Play button from rendering for tracks that can't be played.
fn create_fallback_track(_vote_data: &VoteData, _source: TrackSource) -> Option<MusicTrack> {
    None
}
