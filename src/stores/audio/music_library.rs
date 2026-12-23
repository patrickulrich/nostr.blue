//! Music Library — a NIP-51 kind-30003 bookmark set (d-tag "music-library")
//! holding tracks the user has saved.
//!
//! Every change is applied as a verified delta on the newest relay version via
//! `replaceable_publish::publish_verified_replaceable`, never a blind overwrite
//! from local memory — preserving saves made on other devices and foreign tags.
//!
//! Supports all track sources: Nostr tracks/episodes/radio are stored as `a`
//! tags (coordinates); NIP-F4 episodes as `e` tags; Wavlake/RSS tracks as
//! NIP-73 `i` tags.

use crate::stores::music_player::MusicTrack;
use crate::stores::nostr_music::TrackSource;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation, Published};
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, Tag};
use std::time::Duration;

const LIST_KIND: u16 = 30003;
const D_TAG: &str = "music-library";
const LIST_TITLE: &str = "My Music Library";
const LIST_ALT: &str = "User's saved music tracks";

/// A saved track in the user's Music Library. Carries the source identifier
/// (for tag round-tripping + re-hydration) plus optional cached display fields
/// (populated in-session from the live `MusicTrack`, `None` on cold relay load).
#[derive(Clone, Debug, PartialEq)]
pub struct MusicLibraryItem {
    /// The original `MusicTrack.id` (Wavlake track id / Nostr event id / RSS
    /// episode id). Used for source-specific re-hydration.
    pub track_id: String,
    pub source: TrackSource,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_art_url: Option<String>,
}

impl MusicLibraryItem {
    /// Build a library item from a playable track (at "+" time).
    pub fn from_track(track: &MusicTrack) -> Self {
        Self {
            track_id: track.id.clone(),
            source: track.source.clone(),
            title: Some(track.title.clone()),
            artist: (!track.artist.is_empty()).then(|| track.artist.clone()),
            album_art_url: track.album_art_url.clone(),
        }
    }

    /// Stable unique key for dedup / `is_saved`. Equal to the persisted tag
    /// value so it round-trips through the relay.
    pub fn key(&self) -> String {
        match &self.source {
            TrackSource::Nostr { coordinate, .. }
            | TrackSource::Radio { coordinate, .. } => coordinate.clone(),
            TrackSource::NostrPodcast { addr, .. } => match addr {
                crate::stores::nostr_music::PodcastAddr::Legacy { coordinate, .. } => {
                    coordinate.clone()
                }
                crate::stores::nostr_music::PodcastAddr::F4 { event_id } => event_id.clone(),
            },
            TrackSource::Wavlake { .. } => format!("wavlake:{}", self.track_id),
            TrackSource::RssMusic { episode_id, .. } => format!("podcast:item:{}", episode_id),
            TrackSource::RssPodcast { episode_guid, .. } => {
                format!("podcast:item:guid:{}", episode_guid)
            }
            TrackSource::Bible {
                translation,
                book,
                chapter,
                ..
            } => {
                format!("bible:{}:{}:{}", translation, book, chapter)
            }
            TrackSource::Quran { reciter, surah, .. } => format!("quran:{}:{}", reciter, surah),
        }
    }

    /// The NIP-51/NIP-73 tag to persist for this item.
    fn to_tag(&self) -> Option<Tag> {
        match &self.source {
            TrackSource::Nostr { coordinate, .. } | TrackSource::Radio { coordinate, .. } => {
                Some(Tag::custom("a", vec![coordinate.clone()]))
            }
            TrackSource::NostrPodcast { addr, .. } => match addr {
                crate::stores::nostr_music::PodcastAddr::Legacy { coordinate, .. } => {
                    Some(Tag::custom("a", vec![coordinate.clone()]))
                }
                crate::stores::nostr_music::PodcastAddr::F4 { event_id } => {
                    Some(Tag::custom("e", vec![event_id.clone()]))
                }
            },
            TrackSource::Wavlake { .. } => Some(Tag::custom(
                "i",
                vec![format!("wavlake:{}", self.track_id)],
            )),
            TrackSource::RssMusic { episode_id, .. } => Some(Tag::custom(
                "i",
                vec![format!("podcast:item:{}", episode_id)],
            )),
            TrackSource::RssPodcast { episode_guid, .. } => Some(Tag::custom(
                "i",
                vec![format!("podcast:item:guid:{}", episode_guid)],
            )),
            // Bible/Quran are not persisted to the relay library.
            TrackSource::Bible { .. } | TrackSource::Quran { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Store, Default)]
pub struct MusicLibraryState {
    pub items: Vec<MusicLibraryItem>,
    pub loading: bool,
    pub error: Option<String>,
    pub loaded: bool,
}

pub static MUSIC_LIBRARY: GlobalStore<MusicLibraryState> =
    Global::new(MusicLibraryState::default);

/// Fetch the user's Music Library from Nostr (NIP-51 kind 30003, d "music-library").
pub async fn fetch_music_library() -> Result<Vec<MusicLibraryItem>, String> {
    log::info!("Fetching music library from Nostr (NIP-51 Kind 30003)...");
    {
        let mut state = MUSIC_LIBRARY.write();
        state.loading = true;
        state.error = None;
    }
    if !auth_store::is_authenticated() {
        let mut state = MUSIC_LIBRARY.write();
        state.loading = false;
        state.loaded = true;
        return Ok(Vec::new());
    }
    let client = match nostr_client::NOSTR_CLIENT.read().as_ref() {
        Some(c) => c.clone(),
        None => {
            let err = "Client not initialized".to_string();
            let mut state = MUSIC_LIBRARY.write();
            state.loading = false;
            state.error = Some(err.clone());
            return Err(err);
        }
    };
    let pubkey_str = auth_store::AUTH_STATE.read().pubkey.clone().ok_or_else(|| {
        let err = "No pubkey".to_string();
        {
            let mut state = MUSIC_LIBRARY.write();
            state.loading = false;
            state.error = Some(err.clone());
        }
        err
    })?;
    let pubkey = match nostr::key::PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| nostr::key::PublicKey::from_hex(&pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            let err = format!("Invalid pubkey: {}", e);
            let mut state = MUSIC_LIBRARY.write();
            state.loading = false;
            state.error = Some(err.clone());
            return Err(err);
        }
    };
    relay::wait_for_user_relays(Duration::from_secs(10), "music library").await;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(LIST_KIND))
        .identifier(D_TAG)
        .limit(5);
    nostr_client::ensure_relays_ready(&client).await;
    let items = match nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            if let Some(event) = events.into_iter().max_by_key(|ev| ev.created_at) {
                log::info!("Found music library event: {}", event.id);
                parse_library_tags(event.tags.iter())
            } else {
                log::info!("No music library found on Nostr");
                Vec::new()
            }
        }
        Err(e) => {
            let error_msg = format!("Fetch error: {}", e);
            {
                let mut state = MUSIC_LIBRARY.write();
                state.error = Some(error_msg.clone());
                state.loading = false;
            }
            return Err(error_msg);
        }
    };
    {
        let mut state = MUSIC_LIBRARY.write();
        state.items = items.clone();
        state.loading = false;
        state.loaded = true;
    }
    Ok(items)
}

/// Parse kind-30003 music-library tags into items (id-only; display fields are
/// merged from in-session cache or hydrated on demand).
fn parse_library_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Vec<MusicLibraryItem> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for tag in tags {
        let tag_vec: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
        let parsed = match tag_vec.as_slice() {
            ["a", coordinate] | ["a", coordinate, ..] => item_from_coordinate(coordinate),
            ["e", event_id] | ["e", event_id, ..] => item_from_f4_event_id(event_id),
            ["i", identifier] | ["i", identifier, ..] => item_from_external_id(identifier),
            _ => None,
        };
        if let Some(item) = parsed
            && seen.insert(item.key())
        {
            items.push(item);
        }
    }
    items
}

/// Reconstruct a library item from an `a`-tag coordinate ("kind:pubkey:d-tag").
fn item_from_coordinate(coordinate: &str) -> Option<MusicLibraryItem> {
    let mut parts = coordinate.splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    let pubkey = parts.next()?.to_string();
    let d_tag = parts.next()?.to_string();
    let (source, track_id) = match kind {
        36787 => (
            TrackSource::Nostr {
                coordinate: coordinate.to_string(),
                pubkey: pubkey.clone(),
                d_tag: d_tag.clone(),
            },
            coordinate.to_string(),
        ),
        30054 => (
            TrackSource::NostrPodcast {
                pubkey: pubkey.clone(),
                podcast_title: String::new(),
                addr: crate::stores::nostr_music::PodcastAddr::Legacy {
                    coordinate: coordinate.to_string(),
                    d_tag: d_tag.clone(),
                },
            },
            coordinate.to_string(),
        ),
        31237 => (
            TrackSource::Radio {
                coordinate: coordinate.to_string(),
                pubkey: pubkey.clone(),
                d_tag: d_tag.clone(),
                station_name: String::new(),
            },
            coordinate.to_string(),
        ),
        _ => return None,
    };
    Some(MusicLibraryItem {
        track_id,
        source,
        title: None,
        artist: None,
        album_art_url: None,
    })
}

/// Reconstruct a library stub for an NIP-F4 podcast episode (kind 54) from its `e` tag.
fn item_from_f4_event_id(event_id: &str) -> Option<MusicLibraryItem> {
    if event_id.trim().is_empty() {
        return None;
    }
    let source = TrackSource::NostrPodcast {
        pubkey: String::new(),
        podcast_title: String::new(),
        addr: crate::stores::nostr_music::PodcastAddr::F4 {
            event_id: event_id.to_string(),
        },
    };
    Some(MusicLibraryItem {
        track_id: event_id.to_string(),
        source,
        title: None,
        artist: None,
        album_art_url: None,
    })
}

/// Reconstruct a library item from an NIP-73 `i`-tag external id.
fn item_from_external_id(identifier: &str) -> Option<MusicLibraryItem> {
    if let Some(track_id) = identifier.strip_prefix("wavlake:") {
        return Some(MusicLibraryItem {
            track_id: track_id.to_string(),
            source: TrackSource::Wavlake {
                artist_id: String::new(),
                album_id: String::new(),
            },
            title: None,
            artist: None,
            album_art_url: None,
        });
    }
    if let Some(guid) = identifier.strip_prefix("podcast:item:guid:") {
        return Some(MusicLibraryItem {
            track_id: guid.to_string(),
            source: TrackSource::RssPodcast {
                feed_url: String::new(),
                podcast_id: None,
                episode_guid: guid.to_string(),
                podcast_title: String::new(),
            },
            title: None,
            artist: None,
            album_art_url: None,
        });
    }
    if let Some(episode_id_str) = identifier.strip_prefix("podcast:item:")
        && let Ok(episode_id) = episode_id_str.parse::<u64>()
    {
        return Some(MusicLibraryItem {
            track_id: episode_id_str.to_string(),
            source: TrackSource::RssMusic {
                feed_id: 0,
                feed_url: String::new(),
                episode_id,
                album_title: String::new(),
                artist: None,
            },
            title: None,
            artist: None,
            album_art_url: None,
        });
    }
    None
}

fn add_item_mutation(item: &MusicLibraryItem) -> Option<ListMutation> {
    let tag = item.to_tag()?;
    let tag_kind = tag.kind().to_string();
    let tag_content = tag.content().map(str::to_string);
    Some(
        ListMutation::add_tag_unless(tag, move |existing| {
            existing.kind() == tag_kind && existing.content().map(str::to_string) == tag_content
        })
        .and_add_tag_unless(Tag::custom("title", [LIST_TITLE]), |t| t.kind() == "title")
        .and_add_tag_unless(Tag::custom("alt", [LIST_ALT]), |t| t.kind() == "alt"),
    )
}

fn remove_item_mutation(key: &str) -> ListMutation {
    let key = key.to_string();
    ListMutation::remove_where(move |tag| {
        matches!(tag.kind(), "a" | "e" | "i") && tag.content() == Some(key.as_str())
    })
}

async fn publish_change(mutation: ListMutation) -> Result<Published, String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    publish_verified_replaceable(
        Kind::from(LIST_KIND),
        Some(D_TAG.to_string()),
        mutation,
        QueueEventType::Other("music-library".to_string()),
    )
    .await
    .map_err(|e| e.to_string())
}

fn apply_published_tags(tags: &[Tag], remembered: Option<MusicLibraryItem>) {
    let known = MUSIC_LIBRARY.read().items.clone();
    let items: Vec<MusicLibraryItem> = parse_library_tags(tags.iter())
        .into_iter()
        .map(|parsed| {
            let key = parsed.key();
            if let Some(ref rem) = remembered
                && rem.key() == key
            {
                return rem.clone();
            }
            known
                .iter()
                .find(|k| k.key() == key)
                .cloned()
                .unwrap_or(parsed)
        })
        .collect();
    let mut state = MUSIC_LIBRARY.write();
    state.items = items;
    state.loaded = true;
}

/// Add a track to the library as a verified delta on the newest relay version.
pub async fn add_track(track: &MusicTrack) -> Result<(), String> {
    let item = MusicLibraryItem::from_track(track);
    let Some(mutation) = add_item_mutation(&item) else {
        return Err("This audio source cannot be saved to the Nostr music library".to_string());
    };
    let published = publish_change(mutation).await?;
    apply_published_tags(&published.tags, Some(item));
    Ok(())
}

/// Remove a track from the library by its key as a verified delta.
pub async fn remove_track(key: &str) -> Result<(), String> {
    let published = publish_change(remove_item_mutation(key)).await?;
    apply_published_tags(&published.tags, None);
    Ok(())
}

pub fn get_items() -> Vec<MusicLibraryItem> {
    MUSIC_LIBRARY.read().items.clone()
}

/// Compute the stable library key for a track (used by card buttons).
pub fn track_key(track: &MusicTrack) -> String {
    MusicLibraryItem::from_track(track).key()
}

pub fn is_saved(key: &str) -> bool {
    MUSIC_LIBRARY
        .read()
        .items
        .iter()
        .any(|i| i.key() == key)
}

pub fn is_loading() -> bool {
    MUSIC_LIBRARY.read().loading
}

#[allow(dead_code)]
pub fn is_loaded() -> bool {
    MUSIC_LIBRARY.read().loaded
}

/// Reset account-scoped music library state (logout / account switch).
pub fn reset() {
    *MUSIC_LIBRARY.write() = MusicLibraryState::default();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    fn make_event(tags: &[Tag]) -> nostr::event::Event {
        EventBuilder::new(Kind::from(LIST_KIND), "")
            .tags(tags.to_vec())
            .finalize(&nostr::key::Keys::generate())
            .unwrap()
    }

    #[test]
    fn delta_add_and_remove_preserves_remote_entries_and_unknown_tags() {
        let wavlake = MusicLibraryItem {
            track_id: "wl-1".into(),
            source: TrackSource::Wavlake {
                artist_id: "a1".into(),
                album_id: "al1".into(),
            },
            title: Some("Song 1".into()),
            artist: Some("Artist".into()),
            album_art_url: None,
        };
        let first_tags = preview_mutation(None, &add_item_mutation(&wavlake).unwrap(), Some(D_TAG));
        let parsed = parse_library_tags(first_tags.iter());
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].key(), "wavlake:wl-1");

        // Simulate another device adding a Nostr track + unknown custom tag.
        let mut remote_tags = first_tags;
        remote_tags.push(Tag::custom("a", ["36787:deadbeef:track-2"]));
        remote_tags.push(Tag::custom("x", ["foreign-metadata"]));

        let rss_music = MusicLibraryItem {
            track_id: "9988".into(),
            source: TrackSource::RssMusic {
                feed_id: 42,
                feed_url: "https://example.com/music.xml".into(),
                episode_id: 9988,
                album_title: "Album".into(),
                artist: None,
            },
            title: None,
            artist: None,
            album_art_url: None,
        };
        let updated = preview_mutation(
            Some(&make_event(&remote_tags)),
            &add_item_mutation(&rss_music).unwrap(),
            Some(D_TAG),
        );
        let parsed_after_add = parse_library_tags(updated.iter());
        assert_eq!(parsed_after_add.len(), 3);
        assert!(updated.iter().any(|t| t.kind() == "x" && t.content() == Some("foreign-metadata")));

        // Remove only Wavlake item; remote Nostr track + RSS Music + unknown tag survive.
        let after_remove = preview_mutation(
            Some(&make_event(&updated)),
            &remove_item_mutation("wavlake:wl-1"),
            Some(D_TAG),
        );
        let parsed_after_remove = parse_library_tags(after_remove.iter());
        assert_eq!(parsed_after_remove.len(), 2);
        assert!(after_remove
            .iter()
            .any(|t| t.kind() == "x" && t.content() == Some("foreign-metadata")));
    }
}
