//! NIP-53 Live Activities Parsing Utilities
//!
//! Handles parsing of live activity events:
//! - Kind 30312: Meeting Space Event (addressable venue/room)
//! - Kind 30313: Meeting Room Event (addressable scheduled meeting)
//! - Kind 10312: Room Presence (replaceable presence indicator)
//!
//! Note: Kind 30311 (Live Streaming) is handled separately via nostr-sdk's LiveEvent parser
//! in the live stream components at /videos/live.
//!
//! NIP-53 defines a standard for live activities on Nostr.
use crate::sort::CompactSortExt;
use crate::event::{build_naddr, tag_list, tag_value, tag_values};
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
/// A room is considered live if a presence event was seen within this window.
/// 10 minutes — matches nostrnests `STALE_PRESENCE_SECONDS`
/// and the conventional presence-freshness window.
/// Speakers heartbeat every ~60-120s, so a 10-min
/// window tolerates several missed heartbeats before a room is considered dead.
const PRESENCE_LIVE_THRESHOLD_SECS: u64 = 600;

/// An "open" room whose `created_at` is older than this and has no recent
/// presence flips to Ended. 10 minutes — the standard "new room" grace so a
/// freshly-created room surfaces as Live before its first speaker heartbeat
/// arrives (ecosystem convention).
const ROOM_STALE_THRESHOLD_SECS: u64 = 600;
/// Live streaming event (NIP-53 addressable broadcast)
pub(crate) const KIND_LIVE_STREAM: u16 = 30311;
/// Live stream raid event redirecting viewers from one stream to another
pub const KIND_LIVE_RAID: u16 = 1312;
/// Live stream clip event referencing a clip recording from a stream
pub const KIND_LIVE_CLIP: u16 = 1313;
/// Meeting space event (container/venue for meetings)
pub const KIND_MEETING_SPACE: u16 = 30312;
/// Meeting room event (individual scheduled meeting)
pub const KIND_MEETING_ROOM: u16 = 30313;
/// Room presence indicator (for tracking who's in a meeting)
pub const KIND_ROOM_PRESENCE: u16 = 10312;
/// Per NIP-53: clients may treat `status=live` events with no update for >1 hour as `ended`.
pub const LIVE_STREAM_STALE_SECS: u64 = 3600;
/// Scheduled streams more than 8 hours past their `starts` time without going live are treated as ended.
pub const PLANNED_STREAM_STALE_PAST_SECS: u64 = 8 * 3600;
/// Live activity status
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LiveStatus {
    /// Scheduled but not started
    #[default]
    Planned,
    /// Currently live
    Live,
    /// Activity has ended
    Ended,
}
impl LiveStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            LiveStatus::Planned => "planned",
            LiveStatus::Live => "live",
            LiveStatus::Ended => "ended",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "planned" => Some(LiveStatus::Planned),
            "live" => Some(LiveStatus::Live),
            "ended" => Some(LiveStatus::Ended),
            _ => None,
        }
    }
}
impl std::fmt::Display for LiveStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Room accessibility status
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RoomStatus {
    #[default]
    Open,
    /// Live but restricted to an out-of-band allowlist (wire `private`).
    /// Per EGG-01 rule 6, clients without a path to acquire access must
    /// render these as un-joinable rather than attempt to connect blind.
    Private,
    /// Scheduled, not yet started (wire `planned`). Distinct from
    /// [`RoomStatus::Private`]: planned rooms carry a `starts` tag
    /// (EGG-08) and become joinable when the host flips the status to
    /// `live`; private rooms are already live but restricted.
    Planned,
    Closed,
}
impl RoomStatus {
    /// Wire value emitted on kind 30312 `status` tags.
    ///
    /// NIP-53's spec text lists `open`/`private`/`closed`, but the deployed
    /// The live-audio ecosystem canonically publishes
    /// `planned`/`live`/`ended` (the values NIP-53 defines for kinds
    /// 30311/30313). We emit the deployed values for cross-client
    /// interoperability; `from_str` accepts both sets.
    pub fn as_str(&self) -> &'static str {
        match self {
            RoomStatus::Open => "live",
            RoomStatus::Private => "private",
            RoomStatus::Planned => "planned",
            RoomStatus::Closed => "ended",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            // "live" is not a NIP-53 `status` value (only open/private/closed),
            // but several nest hosts (e.g. nostrnests.com) publish `status=live`
            // on kind 30312 to signal an active room. Coerce it to Open so the
            // room surfaces as joinable instead of falling through to the
            // default and risking a wrong bucket.
            "live" | "open" => Some(RoomStatus::Open),
            // Live-but-restricted (allowlisted) room. NOT the same as
            // `planned`: a private room is in progress; a planned room is
            // scheduled to start at `starts`.
            "private" => Some(RoomStatus::Private),
            // Scheduled room (EGG-08): not started until the host re-publishes
            // with `status=live`.
            "planned" => Some(RoomStatus::Planned),
            "closed" | "ended" => Some(RoomStatus::Closed),
            _ => None,
        }
    }
}
impl std::fmt::Display for RoomStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Participant in a live activity
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveParticipant {
    /// Participant pubkey (hex)
    pub pubkey: String,
    /// Relay hint for the participant
    pub relay_hint: Option<String>,
    /// Role: Host, Speaker, Participant, Moderator, Owner
    pub role: Option<String>,
    /// Proof of agreement (signed SHA256 of a-tag)
    pub proof: Option<String>,
}
/// Meeting Space parsed from Kind 30312 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeetingSpace {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    /// Room name
    pub room_name: String,
    /// Room description
    pub summary: Option<String>,
    /// Room image
    pub image: Option<String>,
    /// Room status (open/private/closed)
    pub status: RoomStatus,
    /// URL to access the room
    pub service_url: String,
    /// API endpoint for status/info
    pub endpoint_url: Option<String>,
    /// Recording URL (post-room recording)
    pub recording: Option<String>,
    /// Scheduled start time (unix seconds). Optional — NIP-53 lists `starts`
    /// only for kinds 30311/30313, but live-audio room events and the
    /// production nostrnests relays accept it on 30312 as a community
    /// extension for scheduled rooms. The builder
    /// (`add_meeting_space_optional_tags`) already emits it; the parser
    /// stores it back so round-trip works. Candidate for NKBIP-09.
    pub starts: Option<u64>,
    pub hashtags: Vec<String>,
    pub relays: Vec<String>,
    pub providers: Vec<LiveParticipant>,
}

impl MeetingSpace {
    /// Whether `pubkey` is the authoritative host (event author) of this room.
    pub fn is_host(&self, pubkey: &str) -> bool {
        !pubkey.is_empty() && self.pubkey.eq_ignore_ascii_case(pubkey)
    }

    /// Resolve `pubkey`'s effective role in this room.
    ///
    /// The event author is always `"host"`; anyone else listed in a `p` tag
    /// receives their explicit role marker or defaults to `"participant"`.
    pub fn role_of(&self, pubkey: &str) -> Option<&str> {
        if self.is_host(pubkey) {
            return Some("host");
        }
        self.providers
            .iter()
            .find(|p| p.pubkey.eq_ignore_ascii_case(pubkey))
            .map(|p| {
                p.role
                    .as_deref()
                    .filter(|r| !r.is_empty())
                    .unwrap_or("participant")
            })
    }

    /// Whether `pubkey` can moderate this room (host or explicit `admin` role).
    pub fn can_moderate(&self, pubkey: &str) -> bool {
        self.is_host(pubkey)
            || matches!(
                self.role_of(pubkey).map(|r| r.to_ascii_lowercase()).as_deref(),
                Some("host") | Some("admin")
            )
    }

    /// Whether `pubkey` holds a speak-capable role (`host`, `admin`, or `speaker`).
    pub fn is_speak_capable(&self, pubkey: &str) -> bool {
        self.is_host(pubkey)
            || matches!(
                self.role_of(pubkey).map(|r| r.to_ascii_lowercase()).as_deref(),
                Some("host") | Some("admin") | Some("speaker")
            )
    }
}
/// Meeting Room Event parsed from Kind 30313 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeetingRoomEvent {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    /// Meeting title
    pub title: String,
    /// Meeting description
    pub summary: Option<String>,
    /// Meeting image
    pub image: Option<String>,
    /// Full content
    pub content: String,
    /// Start timestamp (required)
    pub starts: u64,
    /// End timestamp (optional)
    pub ends: Option<u64>,
    /// Meeting status
    pub status: LiveStatus,
    /// Reference to parent space (30312 coordinate)
    pub space_coordinate: Option<String>,
    pub current_participants: Option<u32>,
    pub total_participants: Option<u32>,
    pub participants: Vec<LiveParticipant>,
    pub hashtags: Vec<String>,
}
impl MeetingRoomEvent {
    /// Check if currently live
    pub fn is_live(&self) -> bool {
        self.status == LiveStatus::Live
    }
    /// Get start timestamp for sorting
    pub fn start_timestamp(&self) -> u64 {
        self.starts
    }
    /// Get end timestamp
    pub fn end_timestamp(&self) -> Option<u64> {
        self.ends
    }
}
/// Room Presence parsed from Kind 10312 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomPresence {
    pub event_id: String,
    pub pubkey: String,
    pub created_at: u64,
    /// Room coordinate (a-tag)
    pub room_coordinate: String,
    /// Hand raised flag
    pub hand_raised: bool,
    /// Microphone muted
    pub muted: bool,
    /// Actively publishing audio
    pub publishing: bool,
    /// On stage (speaker slot)
    pub onstage: bool,
}
/// Nests server entry from Kind 10112 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NestsServer {
    pub relay_url: String,
    pub auth_url: String,
}
/// Parse a Kind 30312 event into a MeetingSpace
pub fn parse_meeting_space(event: &Event) -> Result<MeetingSpace, String> {
    if event.kind.as_u16() != KIND_MEETING_SPACE {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_MEETING_SPACE,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_MEETING_SPACE, pubkey, d_tag);
    let naddr = build_naddr(KIND_MEETING_SPACE, &pubkey, &d_tag).unwrap_or_default();
    let room_name = tag_value(event, "title")
        .or_else(|| tag_value(event, "room"))
        .ok_or("Missing required 'title'/'room' tag")?;
    let summary = tag_value(event, "summary");
    let image = tag_value(event, "image");
    let status = tag_value(event, "status")
        .and_then(|s| RoomStatus::from_str(&s))
        .unwrap_or_default();
    let endpoint_url = tag_value(event, "streaming")
        .or_else(|| tag_value(event, "endpoint"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let service_url = tag_value(event, "auth")
        .or_else(|| tag_value(event, "service"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| endpoint_url.as_deref().and_then(derive_auth_url))
        .ok_or("Missing required 'auth'/'service' (or valid 'streaming') tag")?;
    let recording = tag_value(event, "recording");
    let starts = tag_value(event, "starts").and_then(|s| s.parse::<u64>().ok());
    let hashtags = tag_values(event, "t");
    let relays = tag_list(event, "relays");
    let providers = parse_participants(event);
    Ok(MeetingSpace {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        room_name,
        summary,
        image,
        status,
        service_url,
        endpoint_url,
        recording,
        starts,
        hashtags,
        relays,
        providers,
    })
}
/// Parse a Kind 30313 event into a MeetingRoomEvent
pub fn parse_meeting_room_event(event: &Event) -> Result<MeetingRoomEvent, String> {
    if event.kind.as_u16() != KIND_MEETING_ROOM {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_MEETING_ROOM,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_MEETING_ROOM, pubkey, d_tag);
    let naddr = build_naddr(KIND_MEETING_ROOM, &pubkey, &d_tag).unwrap_or_default();
    let title = tag_value(event, "title").ok_or("Missing required 'title' tag")?;
    let summary = tag_value(event, "summary");
    let image = tag_value(event, "image");
    let starts = tag_value(event, "starts")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or("Missing required 'starts' tag")?;
    let ends = tag_value(event, "ends").and_then(|s| s.parse::<u64>().ok());
    let status = tag_value(event, "status")
        .and_then(|s| LiveStatus::from_str(&s))
        .ok_or("Missing required 'status' tag")?;
    let space_coordinate = tag_values(event, "a")
        .into_iter()
        .find(|c| c.starts_with("30312:"));
    let current_participants =
        tag_value(event, "current_participants").and_then(|s| s.parse::<u32>().ok());
    let total_participants =
        tag_value(event, "total_participants").and_then(|s| s.parse::<u32>().ok());
    let participants = parse_participants(event);
    let hashtags = tag_values(event, "t");
    Ok(MeetingRoomEvent {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        summary,
        image,
        content: event.content.clone(),
        starts,
        ends,
        status,
        space_coordinate,
        current_participants,
        total_participants,
        participants,
        hashtags,
    })
}
/// Parse a Kind 10312 event into a RoomPresence
pub fn parse_room_presence(event: &Event) -> Result<RoomPresence, String> {
    if event.kind.as_u16() != KIND_ROOM_PRESENCE {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_ROOM_PRESENCE,
            event.kind.as_u16()
        ));
    }
    let room_coordinate = tag_values(event, "a")
        .into_iter()
        .next()
        .ok_or("Missing required 'a' tag (room coordinate)")?;
    let hand_raised = tag_value(event, "hand")
        .map(|s| s == "1" || s.to_lowercase() == "true")
        .unwrap_or(false);
    let muted = tag_value(event, "muted")
        .map(|s| s == "1" || s.to_lowercase() == "true")
        .unwrap_or(false);
    let publishing = tag_value(event, "publishing")
        .map(|s| s == "1" || s.to_lowercase() == "true")
        .unwrap_or(false);
    let onstage = tag_value(event, "onstage")
        .map(|s| s == "1" || s.to_lowercase() == "true")
        .unwrap_or(false);
    Ok(RoomPresence {
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        room_coordinate,
        hand_raised,
        muted,
        publishing,
        onstage,
    })
}
/// Parse participants from p-tags: ["p", pubkey, relay_hint?, role?, proof?]
fn parse_participants(event: &Event) -> Vec<LiveParticipant> {
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let pubkey = slice.get(1)?.to_string();
            let relay_hint = slice
                .get(2)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            let role = slice
                .get(3)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            let proof = slice
                .get(4)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            Some(LiveParticipant {
                pubkey,
                relay_hint,
                role,
                proof,
            })
        })
        .collect()
}
/// Unified type for display in events page (combines meeting types)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LiveActivityEvent {
    Meeting(MeetingRoomEvent),
    Space(MeetingSpace),
}
impl LiveActivityEvent {
    pub fn title(&self) -> &str {
        match self {
            LiveActivityEvent::Meeting(e) => &e.title,
            LiveActivityEvent::Space(e) => &e.room_name,
        }
    }
    pub fn pubkey(&self) -> &str {
        match self {
            LiveActivityEvent::Meeting(e) => &e.pubkey,
            LiveActivityEvent::Space(e) => &e.pubkey,
        }
    }
    pub fn coordinate(&self) -> &str {
        match self {
            LiveActivityEvent::Meeting(e) => &e.coordinate,
            LiveActivityEvent::Space(e) => &e.coordinate,
        }
    }
    pub fn naddr(&self) -> &str {
        match self {
            LiveActivityEvent::Meeting(e) => &e.naddr,
            LiveActivityEvent::Space(e) => &e.naddr,
        }
    }
    pub fn start_timestamp(&self) -> u64 {
        match self {
            LiveActivityEvent::Meeting(e) => e.start_timestamp(),
            LiveActivityEvent::Space(e) => e.created_at,
        }
    }
    pub fn end_timestamp(&self) -> Option<u64> {
        match self {
            LiveActivityEvent::Meeting(e) => e.end_timestamp(),
            LiveActivityEvent::Space(_) => None,
        }
    }
    pub fn image(&self) -> Option<&str> {
        match self {
            LiveActivityEvent::Meeting(e) => e.image.as_deref(),
            LiveActivityEvent::Space(e) => e.image.as_deref(),
        }
    }
    pub fn is_live(&self) -> bool {
        match self {
            LiveActivityEvent::Meeting(e) => e.is_live(),
            LiveActivityEvent::Space(e) => e.status == RoomStatus::Open,
        }
    }
    pub fn status(&self) -> LiveStatus {
        match self {
            LiveActivityEvent::Meeting(e) => e.status,
            LiveActivityEvent::Space(e) => match e.status {
                RoomStatus::Open | RoomStatus::Private => LiveStatus::Live,
                RoomStatus::Planned => LiveStatus::Planned,
                RoomStatus::Closed => LiveStatus::Ended,
            },
        }
    }
    pub fn hashtags(&self) -> &[String] {
        match self {
            LiveActivityEvent::Meeting(e) => &e.hashtags,
            LiveActivityEvent::Space(e) => &e.hashtags,
        }
    }
    /// Get location string (if any)
    /// Meetings are typically online, so they don't have physical locations
    pub fn location(&self) -> Option<&str> {
        None
    }
    /// Get geohash (if any)
    /// Meetings are typically online, so they don't have geohashes
    pub fn geohash(&self) -> Option<&str> {
        None
    }
    /// Get the URL to join this activity
    pub fn join_url(&self) -> Option<&str> {
        match self {
            LiveActivityEvent::Meeting(_) => None,
            LiveActivityEvent::Space(e) => Some(&e.service_url),
        }
    }
    /// Get description/summary
    pub fn summary(&self) -> Option<&str> {
        match self {
            LiveActivityEvent::Meeting(e) => e.summary.as_deref(),
            LiveActivityEvent::Space(e) => e.summary.as_deref(),
        }
    }
}
#[cfg(test)]
use nostr::nips::nip53::LiveEvent;
use secp256k1::schnorr::Signature;
use std::str::FromStr;
/// Role of a participant tagged on a NIP-53 live streaming event (`p` tag 4th element).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LiveParticipantRole {
    Host,
    Owner,
    Moderator,
    Speaker,
    Participant,
    Custom(String),
}

impl LiveParticipantRole {
    pub fn from_marker(marker: &str) -> Self {
        match marker.trim().to_ascii_lowercase().as_str() {
            "host" => Self::Host,
            "owner" => Self::Owner,
            "moderator" | "mod" => Self::Moderator,
            "speaker" => Self::Speaker,
            "" | "participant" => Self::Participant,
            other => Self::Custom(other.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Host => "Host",
            Self::Owner => "Owner",
            Self::Moderator => "Mod",
            Self::Speaker => "Speaker",
            Self::Participant => "Participant",
            Self::Custom(other) => other.as_str(),
        }
    }

    pub fn is_privileged(&self) -> bool {
        matches!(self, Self::Host | Self::Owner | Self::Moderator)
    }
}

/// Participant tagged on a NIP-53 Kind 30311 live streaming event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveStreamParticipant {
    pub pubkey: String,
    pub relay_hint: Option<String>,
    pub role: LiveParticipantRole,
    pub proof: Option<String>,
    pub is_verified: bool,
}

/// Reachability verdict for a live streaming URL from background manifest probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StreamLivenessVerdict {
    Online,
    Offline,
    #[default]
    Unknown,
}

/// Canonical parsed representation of a NIP-53 Kind 30311 live streaming event.
///
/// Built by a lenient per-tag parser so real-world events carrying uppercase `#t`
/// hashtags, bare `p` tags without role markers, or a malformed optional tag
/// still parse cleanly instead of being dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedLiveStream {
    pub event_id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub coordinate: String,
    pub created_at: u64,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub image: Option<String>,
    /// All playable streaming URLs ordered by preference (HTTPS HLS `.m3u8` first, then other HTTPS, HTTP HLS, `moq://`, and other HTTP).
    pub streaming_urls: Vec<String>,
    /// Primary playable streaming URL (`streaming_urls.first()`).
    pub streaming_url: Option<String>,
    /// VOD replay URLs (`recording` tags), typically populated when the stream ends.
    pub recording_urls: Vec<String>,
    /// Primary VOD replay URL (`recording_urls.first()`).
    pub recording_url: Option<String>,
    /// Raw status tag before staleness evaluation.
    pub raw_status: LiveStatus,
    pub current_participants: Option<u64>,
    pub total_participants: Option<u64>,
    pub starts: Option<u64>,
    pub ends: Option<u64>,
    /// Deduplicated, lowercase hashtags (`t` tags).
    pub tags: Vec<String>,
    /// Stream-scoped relay URLs (`relays` tags, valid `ws://` or `wss://`).
    pub relays: Vec<String>,
    /// Pinned chat event IDs (hex, `pinned` tags).
    pub pinned: Vec<String>,
    /// Optional NIP-75 Zap Goal event ID (hex, `goal` tag).
    pub goal_event_id: Option<String>,
    /// Optional NIP-36 content warning (`content-warning` tag).
    pub content_warning: Option<String>,
    /// Linked NIP-99 marketplace product coordinates (`a` tags starting with `30402:`).
    pub product_coords: Vec<String>,
    /// Host pubkey extracted from a `p` tag with `Host` role (case-insensitive).
    pub host_pubkey: Option<String>,
    /// Whether the host has a valid NIP-53 Schnorr proof signature.
    pub host_verified: bool,
    /// All parsed `p` participants with their roles.
    pub participants: Vec<LiveStreamParticipant>,
    /// Optional `service` URL tag.
    pub service_url: Option<String>,
}

impl ParsedLiveStream {
    /// Compute effective stream status at `now_secs`, applying NIP-53's 1-hour
    /// stale-live rule and 8-hour stale-planned rule.
    pub fn effective_status(&self, now_secs: u64) -> LiveStatus {
        effective_stream_status(
            self.raw_status,
            self.created_at,
            self.starts,
            self.ends,
            now_secs,
        )
    }

    /// Primary display pubkey: verified/declared Host `p` tag if present, else event signer.
    pub fn primary_author_pubkey(&self) -> &str {
        self.host_pubkey.as_deref().unwrap_or(&self.pubkey)
    }

    /// Whether a VOD recording URL is available for replay.
    pub fn has_replay(&self) -> bool {
        self.recording_url.is_some()
    }

    /// Encode this stream's NIP-19 `naddr1...` address embedding up to 3 relay hints.
    pub fn naddr(&self) -> String {
        build_stream_naddr(&self.pubkey, &self.d_tag, &self.relays)
    }

    /// Resolve a user's highest-priority role on this stream.
    pub fn role_for_pubkey(&self, pubkey_hex: &str) -> Option<LiveParticipantRole> {
        if self
            .host_pubkey
            .as_deref()
            .is_some_and(|pk| pk.eq_ignore_ascii_case(pubkey_hex))
        {
            return Some(LiveParticipantRole::Host);
        }
        let mut best: Option<LiveParticipantRole> = None;
        for p in &self.participants {
            if !p.pubkey.eq_ignore_ascii_case(pubkey_hex) {
                continue;
            }
            let rank = |r: &LiveParticipantRole| match r {
                LiveParticipantRole::Host => 5,
                LiveParticipantRole::Owner => 4,
                LiveParticipantRole::Moderator => 3,
                LiveParticipantRole::Speaker => 2,
                LiveParticipantRole::Participant => 1,
                LiveParticipantRole::Custom(_) => 1,
            };
            if best.as_ref().is_none_or(|cur| rank(&p.role) > rank(cur)) {
                best = Some(p.role.clone());
            }
        }
        if best.is_none() && self.pubkey.eq_ignore_ascii_case(pubkey_hex) {
            return Some(LiveParticipantRole::Host);
        }
        best
    }
}

/// Compute effective NIP-53 live-stream status given current Unix seconds.
///
/// - `Live` becomes `Ended` if `ends` has passed or the event has not been updated
///   for more than [`LIVE_STREAM_STALE_SECS`] (1 hour per NIP-53).
/// - `Planned` becomes `Ended` if `ends` has passed or `starts` was more than
///   [`PLANNED_STREAM_STALE_PAST_SECS`] (8 hours) ago.
pub fn effective_stream_status(
    raw: LiveStatus,
    created_at: u64,
    starts: Option<u64>,
    ends: Option<u64>,
    now_secs: u64,
) -> LiveStatus {
    match raw {
        LiveStatus::Live => {
            if let Some(end_ts) = ends
                && end_ts > 0
                && now_secs > end_ts
            {
                return LiveStatus::Ended;
            }
            if now_secs.saturating_sub(created_at) > LIVE_STREAM_STALE_SECS {
                return LiveStatus::Ended;
            }
            LiveStatus::Live
        }
        LiveStatus::Planned => {
            if let Some(end_ts) = ends
                && end_ts > 0
                && now_secs > end_ts
            {
                return LiveStatus::Ended;
            }
            if let Some(start_ts) = starts
                && start_ts > 0
                && now_secs > start_ts.saturating_add(PLANNED_STREAM_STALE_PAST_SECS)
            {
                return LiveStatus::Ended;
            }
            LiveStatus::Planned
        }
        LiveStatus::Ended => LiveStatus::Ended,
    }
}

/// Build a NIP-19 `naddr1...` for a kind-30311 stream including up to 3 valid relay hints.
pub fn build_stream_naddr(pubkey_hex: &str, d_tag: &str, relays: &[String]) -> String {
    let fallback = format!("{KIND_LIVE_STREAM}:{pubkey_hex}:{d_tag}");
    let Ok(pk) = PublicKey::parse(pubkey_hex) else {
        return fallback;
    };
    let coord = Coordinate::new(Kind::LiveEvent, pk).identifier(d_tag);
    let relay_hints: Vec<RelayUrl> = relays
        .iter()
        .filter_map(|u| RelayUrl::parse(u.trim()).ok())
        .take(3)
        .collect();
    if !relay_hints.is_empty() {
        let nip19 = Nip19Coordinate::new(coord.clone(), relay_hints);
        if let Ok(encoded) = nip19.to_bech32() {
            return encoded;
        }
    }
    coord.to_bech32().unwrap_or(fallback)
}

fn is_safe_http_media_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    crate::validation::validate_public_media_download_url(trimmed, false).is_ok()
}

fn is_safe_moq_streaming_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("moq://"))
        .and_then(|_| trimmed.get(6..))
    else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let as_https = format!("https://{rest}");
    crate::validation::validate_public_outbound_url(&as_https, false).is_ok()
}

fn is_safe_streaming_url(raw: &str) -> bool {
    is_safe_http_media_url(raw) || is_safe_moq_streaming_url(raw)
}

fn streaming_url_priority(url: &str) -> u8 {
    let lower = url.to_ascii_lowercase();
    let is_https = lower.starts_with("https://");
    let is_hls = lower.contains(".m3u8");
    let is_moq = lower.starts_with("moq://");
    match (is_https, is_hls, is_moq) {
        (true, true, _) => 0,
        (true, false, _) => 1,
        (false, true, _) => 2,
        (_, _, true) => 3,
        _ => 4,
    }
}

/// Lenient canonical parser for NIP-53 Kind 30311 live streaming events.
///
/// Unlike `nostr::nips::nip53::LiveEvent::try_from`, this parses each tag
/// independently so events with uppercase `#t` hashtags, bare `p` tags without
/// role markers, or one malformed optional tag are never silently dropped.
pub fn parse_live_stream(event: &Event) -> Option<ParsedLiveStream> {
    if event.kind != Kind::LiveEvent {
        return None;
    }
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("d"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.to_string())?;

    let mut title: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut image: Option<String> = None;
    let mut thumb: Option<String> = None;
    let mut streaming_urls: Vec<String> = Vec::new();
    let mut recording_urls: Vec<String> = Vec::new();
    let mut raw_status = LiveStatus::Planned;
    let mut current_participants: Option<u64> = None;
    let mut total_participants: Option<u64> = None;
    let mut starts: Option<u64> = None;
    let mut ends: Option<u64> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut relays: Vec<String> = Vec::new();
    let mut pinned: Vec<String> = Vec::new();
    let mut goal_event_id: Option<String> = None;
    let mut content_warning: Option<String> = None;
    let mut product_coords: Vec<String> = Vec::new();
    let mut participants: Vec<LiveStreamParticipant> = Vec::new();
    let mut host_pubkey: Option<String> = None;
    let mut host_verified = false;
    let mut service_url: Option<String> = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(|s| s.as_str()) else {
            continue;
        };
        let val1 = slice.get(1).map(|s| s.trim()).unwrap_or("");
        match name {
            "title" if !val1.is_empty() => title = Some(val1.to_string()),
            "summary" if !val1.is_empty() => summary = Some(val1.to_string()),
            "image" if is_safe_http_media_url(val1) => image = Some(val1.to_string()),
            "thumb" if is_safe_http_media_url(val1) => thumb = Some(val1.to_string()),
            "streaming" if is_safe_streaming_url(val1) => {
                if !streaming_urls.iter().any(|u| u == val1) {
                    streaming_urls.push(val1.to_string());
                }
            }
            "recording" if is_safe_http_media_url(val1) => {
                if !recording_urls.iter().any(|u| u == val1) {
                    recording_urls.push(val1.to_string());
                }
            }
            "status" => {
                if let Some(parsed) = LiveStatus::from_str(val1) {
                    raw_status = parsed;
                }
            }
            "current_participants" => {
                if let Ok(n) = val1.parse::<u64>() {
                    current_participants = Some(n);
                }
            }
            "total_participants" => {
                if let Ok(n) = val1.parse::<u64>() {
                    total_participants = Some(n);
                }
            }
            "starts" => {
                if let Ok(ts) = val1.parse::<u64>() {
                    starts = Some(ts);
                }
            }
            "ends" => {
                if let Ok(ts) = val1.parse::<u64>() {
                    ends = Some(ts);
                }
            }
            "t" if !val1.is_empty() => {
                let normalized = val1.trim_start_matches('#').to_ascii_lowercase();
                if !normalized.is_empty() && !tags.contains(&normalized) {
                    tags.push(normalized);
                }
            }
            "relays" => {
                for raw_relay in slice.iter().skip(1) {
                    let trimmed = raw_relay.trim();
                    if let Ok(parsed) = RelayUrl::parse(trimmed) {
                        let s = parsed.to_string();
                        if !relays.contains(&s) {
                            relays.push(s);
                        }
                    }
                }
            }
            "pinned" => {
                if let Ok(eid) = EventId::from_hex(val1) {
                    let hex = eid.to_hex();
                    if !pinned.contains(&hex) {
                        pinned.push(hex);
                    }
                }
            }
            "goal" => {
                if let Ok(eid) = EventId::from_hex(val1) {
                    goal_event_id = Some(eid.to_hex());
                }
            }
            "content-warning" | "content_warning" => {
                if content_warning.as_deref().is_none_or(str::is_empty) || !val1.is_empty() {
                    content_warning = Some(val1.to_string());
                }
            }
            "a" if val1.starts_with("30402:") => {
                if !product_coords.iter().any(|c| c == val1) {
                    product_coords.push(val1.to_string());
                }
            }
            "service" if is_safe_http_media_url(val1) => {
                service_url = Some(val1.to_string());
            }
            "p" => {
                let Ok(pk) = PublicKey::parse(val1) else {
                    continue;
                };
                let relay_hint = slice
                    .get(2)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && RelayUrl::parse(s).is_ok())
                    .map(|s| s.to_string());
                let marker = slice.get(3).map(|s| s.as_str()).unwrap_or("");
                let role = LiveParticipantRole::from_marker(marker);
                let proof_str = slice
                    .get(4)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let proof_sig = proof_str.as_ref().and_then(|p| Signature::from_str(p).ok());
                let is_verified = verify_host_proof(event, &pk, proof_sig.as_ref());
                let pk_hex = pk.to_hex();
                if role == LiveParticipantRole::Host && host_pubkey.is_none() {
                    host_pubkey = Some(pk_hex.clone());
                    host_verified = is_verified;
                }
                participants.push(LiveStreamParticipant {
                    pubkey: pk_hex,
                    relay_hint,
                    role,
                    proof: proof_str,
                    is_verified,
                });
            }
            _ => {}
        }
    }

    let image = image.or(thumb);
    streaming_urls.sort_compact_by_key(|u| streaming_url_priority(u));
    let streaming_url = streaming_urls.first().cloned();
    let recording_url = recording_urls.first().cloned();
    let pubkey_hex = event.pubkey.to_hex();
    let coordinate = format!("{KIND_LIVE_STREAM}:{pubkey_hex}:{d_tag}");

    Some(ParsedLiveStream {
        event_id: event.id.to_hex(),
        pubkey: pubkey_hex,
        d_tag,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        summary,
        image,
        streaming_urls,
        streaming_url,
        recording_urls,
        recording_url,
        raw_status,
        current_participants,
        total_participants,
        starts,
        ends,
        tags,
        relays,
        pinned,
        goal_event_id,
        content_warning,
        product_coords,
        host_pubkey,
        host_verified,
        participants,
        service_url,
    })
}

/// Parsed Kind 1312 live stream raid event redirecting viewers to another stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRaid {
    pub event_id: String,
    pub author_pubkey: String,
    pub created_at: u64,
    /// Source stream coordinate (`["a", "30311:...", relay?, "root"]`).
    pub from_coordinate: Option<String>,
    /// Target stream coordinate (`["a", "30311:...", relay?, "mention"]`).
    pub to_coordinate: Option<String>,
    /// Optional relay hint for target stream.
    pub to_relay_hint: Option<String>,
    pub message: String,
}

/// Parse a Kind 1312 live stream raid event.
pub fn parse_live_raid(event: &Event) -> Option<LiveRaid> {
    if event.kind.as_u16() != KIND_LIVE_RAID {
        return None;
    }
    let mut from_coordinate: Option<String> = None;
    let mut to_coordinate: Option<String> = None;
    let mut to_relay_hint: Option<String> = None;
    let mut unmarked: Vec<(String, Option<String>)> = Vec::new();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("a") {
            continue;
        }
        let Some(coord) = slice.get(1).map(|s| s.trim()).filter(|s| s.starts_with("30311:")) else {
            continue;
        };
        let relay = slice
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let marker = slice.get(3).map(|s| s.trim().to_ascii_lowercase());
        match marker.as_deref() {
            Some("root") => from_coordinate = Some(coord.to_string()),
            Some("mention") => {
                to_coordinate = Some(coord.to_string());
                to_relay_hint = relay;
            }
            _ => unmarked.push((coord.to_string(), relay)),
        }
    }
    if from_coordinate.is_none() && unmarked.len() >= 2 {
        from_coordinate = Some(unmarked[0].0.clone());
        if to_coordinate.is_none() {
            to_coordinate = Some(unmarked[1].0.clone());
            to_relay_hint = unmarked[1].1.clone();
        }
    } else if to_coordinate.is_none() && unmarked.len() == 1 {
        to_coordinate = Some(unmarked[0].0.clone());
        to_relay_hint = unmarked[0].1.clone();
    }
    if from_coordinate.is_none() && to_coordinate.is_none() {
        return None;
    }
    Some(LiveRaid {
        event_id: event.id.to_hex(),
        author_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        from_coordinate,
        to_coordinate,
        to_relay_hint,
        message: event.content.clone(),
    })
}

/// Parsed Kind 1313 live stream clip event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveClip {
    pub event_id: String,
    pub author_pubkey: String,
    pub created_at: u64,
    /// Parent stream coordinate (`30311:<pk>:<d>`).
    pub stream_coordinate: Option<String>,
    pub stream_relay_hint: Option<String>,
    pub title: Option<String>,
    /// Playable clip media URL (`r` tag).
    pub clip_url: Option<String>,
    pub host_pubkey: Option<String>,
    pub content: String,
}

/// Parse a Kind 1313 live stream clip event.
pub fn parse_live_clip(event: &Event) -> Option<LiveClip> {
    if event.kind.as_u16() != KIND_LIVE_CLIP {
        return None;
    }
    let mut stream_coordinate: Option<String> = None;
    let mut stream_relay_hint: Option<String> = None;
    let mut title: Option<String> = None;
    let mut clip_url: Option<String> = None;
    let mut host_pubkey: Option<String> = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(|s| s.as_str()) else {
            continue;
        };
        let val1 = slice.get(1).map(|s| s.trim()).unwrap_or("");
        match name {
            "a" if val1.starts_with("30311:") && stream_coordinate.is_none() => {
                stream_coordinate = Some(val1.to_string());
                stream_relay_hint = slice
                    .get(2)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
            }
            "title" if !val1.is_empty() => title = Some(val1.to_string()),
            "r" if is_safe_http_media_url(val1) && clip_url.is_none() => {
                clip_url = Some(val1.to_string());
            }
            "p" if host_pubkey.is_none() => {
                if let Ok(pk) = PublicKey::parse(val1) {
                    host_pubkey = Some(pk.to_hex());
                }
            }
            _ => {}
        }
    }
    if stream_coordinate.is_none() && clip_url.is_none() {
        return None;
    }
    Some(LiveClip {
        event_id: event.id.to_hex(),
        author_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        stream_coordinate,
        stream_relay_hint,
        title,
        clip_url,
        host_pubkey,
        content: event.content.clone(),
    })
}

/// Compute a snapshot-stable status tier for sorting streams:
/// 3 = Live & not confirmed offline (with playable URL),
/// 2 = Planned (upcoming),
/// 1 = Ended with VOD recording,
/// 0 = Ended without recording or confirmed offline.
pub fn live_stream_rank_tier(
    stream: &ParsedLiveStream,
    liveness: StreamLivenessVerdict,
    now_secs: u64,
) -> u8 {
    match stream.effective_status(now_secs) {
        LiveStatus::Live => {
            if stream.streaming_url.is_none() || liveness == StreamLivenessVerdict::Offline {
                0
            } else {
                3
            }
        }
        LiveStatus::Planned => 2,
        LiveStatus::Ended => {
            if stream.has_replay() {
                1
            } else {
                0
            }
        }
    }
}

/// Parse a NIP-53 Kind 30311 live streaming event into a LiveEvent struct.
/// Legacy compatibility wrapper — prefer [`parse_live_stream`] which is lenient
/// against uppercase hashtags and bare `p` tags.
#[cfg(test)]
pub fn parse_nip53_live_event(event: &Event) -> Option<LiveEvent> {
    match LiveEvent::try_from(event.tags.clone().to_vec()) {
        Ok(le) => Some(le),
        Err(e) => {
            log::warn!("Failed to parse LiveEvent from tags: {}", e);
            None
        }
    }
}
/// Verify host proof per NIP-53.
///
/// Per NIP-53: "The proof is a signed SHA256 of the complete `a` Tag of the event
/// (`kind:pubkey:dTag`) by each `p`'s private key, encoded in hex."
///
/// Returns true if proof is valid, false if missing or invalid.
fn verify_host_proof(event: &Event, host_pubkey: &PublicKey, proof: Option<&Signature>) -> bool {
    use secp256k1::{Secp256k1, XOnlyPublicKey};
    use sha2::{Digest, Sha256};
    let Some(proof_sig) = proof else {
        return false;
    };
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('d').unwrap()))
        .and_then(|t| t.content())
        .unwrap_or("");
    let message = format!("30311:{}:{}", event.pubkey, d_tag);
    let message_hash = Sha256::digest(message.as_bytes());
    let secp = Secp256k1::verification_only();
    let pubkey_bytes = host_pubkey.to_bytes();
    let xonly_bytes = if pubkey_bytes.len() == 33 {
        &pubkey_bytes[1..]
    } else {
        &pubkey_bytes
    };
    match XOnlyPublicKey::from_slice(xonly_bytes) {
        Ok(xonly) => secp.verify_schnorr(proof_sig, &message_hash, &xonly).is_ok(),
        Err(_) => false,
    }
}
/// Build tags for a Kind 30312 Meeting Space event
pub fn build_meeting_space_tags(
    d_tag: &str,
    room_name: &str,
    status: RoomStatus,
    auth_url: &str,
    host_pubkey: &str,
) -> Vec<Tag> {
    vec![
        Tag::identifier(d_tag),
        Tag::custom("title", [room_name]),
        Tag::custom("status", [status.as_str()]),
        Tag::custom("auth", [auth_url]),
        Tag::custom("p", [host_pubkey, "", "host"]),
        Tag::custom("alt",
            ["Interactive room event"],
        ),
    ]
}
/// Rebuild all tags from an existing MeetingSpace with a new status.
/// Preserves participants, hashtags, and all optional fields.
/// Used for closing rooms and preserving participant data on edit.
pub fn rebuild_meeting_space_tags(
    ms: &MeetingSpace,
    new_status: RoomStatus,
) -> Vec<Tag> {
    rebuild_meeting_space_tags_inner(ms, new_status, None, None)
}

/// Rebuild 30312 tags with one participant's role changed (e.g. host promotes
/// a hand-raised listener to speaker). Preserves all other tags verbatim,
/// including optional fields, hashtags, relays, and other participants.
///
/// Refuses to reassign the host role (the event author is the implicit host —
/// matches the ecosystem role-transition convention).
///
/// If `target_pubkey` isn't currently in `ms.providers`, they are appended as
/// a new participant with the requested role. This supports the "promote a
/// listener who isn't yet a p-tag participant" flow.
///
/// When demoting (new_role != "host"/"admin"/"speaker"), pass `onstage: false`
/// to also clear their stage flag in presence — though this only updates the
/// 30312's p-tags, not the target's 10312 presence (they publish their own).
pub fn rebuild_meeting_space_tags_with_role(
    ms: &MeetingSpace,
    target_pubkey: &str,
    new_role: &str,
) -> Result<Vec<Tag>, String> {
    if new_role == "host" {
        return Err("Cannot reassign host role (host is implicit via event pubkey)".into());
    }
    if !matches!(new_role, "admin" | "speaker" | "participant") {
        return Err(format!("Unknown role: {} (expected admin/speaker/participant)", new_role));
    }
    Ok(rebuild_meeting_space_tags_inner(
        ms,
        ms.status,
        Some((target_pubkey, new_role)),
        None,
    ))
}

/// Internal helper that does the actual tag rebuilding. `role_override` is
/// `(target_pubkey, new_role)`; `status_override` lets future callers override
/// status independently of role changes.
fn rebuild_meeting_space_tags_inner(
    ms: &MeetingSpace,
    new_status: RoomStatus,
    role_override: Option<(&str, &str)>,
    _status_override: Option<RoomStatus>,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::identifier(&ms.d_tag),
        Tag::custom("title", [&ms.room_name]),
        Tag::custom("status", [new_status.as_str()]),
        Tag::custom("auth", [&ms.service_url]),
        Tag::custom("alt",
            ["Interactive room event"],
        ),
    ];
    // Participants, optionally with one role overridden.
    let mut override_applied = false;
    for provider in &ms.providers {
        let role = if let Some((target, new_role)) = role_override {
            if provider.pubkey == target {
                override_applied = true;
                new_role.to_string()
            } else {
                provider.role.clone().unwrap_or_else(|| "participant".into())
            }
        } else {
            provider.role.clone().unwrap_or_default()
        };
        let mut vals: Vec<String> = vec![provider.pubkey.clone()];
        vals.push(provider.relay_hint.clone().unwrap_or_default());
        vals.push(role);
        if let Some(ref proof) = provider.proof {
            vals.push(proof.clone());
        }
        tags.push(Tag::custom("p", vals));
    }
    // If the target wasn't already a participant, append them.
    if let Some((target, new_role)) = role_override
        && !override_applied {
            tags.push(Tag::custom("p",
                vec![target.to_string(), String::new(), new_role.to_string()],
            ));
        }
    // Optional fields (shared between rebuild and role-flip).
    append_optional_meeting_space_tags(&mut tags, ms);
    tags
}

/// The optional tags of a kind-30312 room event.
struct OptionalMeetingTags<'a> {
    streaming: Option<&'a str>,
    summary: Option<&'a str>,
    image: Option<&'a str>,
    recording: Option<&'a str>,
    starts: Option<u64>,
    hashtags: &'a [String],
    relays: &'a [String],
}

/// Append them to `tags`, in a fixed order: `streaming`, `summary`,
/// `image`, `recording`, `starts`, the `t` hashtags, `relays`.
fn push_optional_meeting_tags(tags: &mut Vec<Tag>, optional: &OptionalMeetingTags) {
    if let Some(url) = optional.streaming {
        tags.push(Tag::custom("streaming", [url]));
    }
    if let Some(s) = optional.summary {
        tags.push(Tag::custom("summary", [s]));
    }
    if let Some(url) = optional.image {
        tags.push(Tag::custom("image", [url]));
    }
    if let Some(url) = optional.recording {
        tags.push(Tag::custom("recording", [url]));
    }
    if let Some(ts) = optional.starts {
        tags.push(Tag::custom("starts", [ts.to_string()]));
    }
    for hashtag in optional.hashtags {
        tags.push(Tag::custom("t", [hashtag.as_str()]));
    }
    if !optional.relays.is_empty() {
        tags.push(Tag::custom("relays", optional.relays.iter().map(String::as_str)));
    }
}

/// The optional tags of an existing room.
fn append_optional_meeting_space_tags(tags: &mut Vec<Tag>, ms: &MeetingSpace) {
    push_optional_meeting_tags(
        tags,
        &OptionalMeetingTags {
            streaming: ms.endpoint_url.as_deref(),
            summary: ms.summary.as_deref(),
            image: ms.image.as_deref(),
            recording: ms.recording.as_deref(),
            starts: ms.starts,
            hashtags: &ms.hashtags,
            relays: &ms.relays,
        },
    );
}
/// Add optional tags to a meeting space event
pub fn add_meeting_space_optional_tags(
    tags: &mut Vec<Tag>,
    streaming_url: Option<&str>,
    summary: Option<&str>,
    image: Option<&str>,
    starts: Option<u64>,
    recording: Option<&str>,
    relays: &[String],
) {
    push_optional_meeting_tags(
        tags,
        &OptionalMeetingTags {
            streaming: streaming_url,
            summary,
            image,
            recording,
            starts,
            hashtags: &[],
            relays,
        },
    );
}
/// Build tags for a Kind 10312 Room Presence event
pub fn build_room_presence_tags(
    room_coordinate: &str,
    hand: bool,
    muted: bool,
    publishing: bool,
    onstage: bool,
) -> Vec<Tag> {
    vec![
        Tag::custom("a", [room_coordinate, "", "root"]),
        Tag::custom("hand", [if hand { "1" } else { "0" }]),
        Tag::custom("muted", [if muted { "1" } else { "0" }]),
        Tag::custom("publishing", [if publishing { "1" } else { "0" }]),
        Tag::custom("onstage", [if onstage { "1" } else { "0" }]),
        Tag::custom("alt", ["Room presence"]),
    ]
}
/// Build tags for a Kind 10112 Nests server list event.
///
/// Kind 10112 is replaceable (not addressable), so no `d` tag is emitted.
/// Preserves priority ordering, deduplicates by normalized relay URL, and caps
/// at 64 entries.
pub fn build_nests_servers_tags(servers: &[NestsServer]) -> Vec<Tag> {
    const MAX_SERVERS: usize = 64;
    let mut tags: Vec<Tag> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for server in servers {
        let relay_url = server.relay_url.trim().trim_end_matches('/');
        let auth_url = server.auth_url.trim().trim_end_matches('/');
        if relay_url.is_empty() || auth_url.is_empty() {
            continue;
        }
        let key = relay_url.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        tags.push(Tag::custom("server", [relay_url, auth_url]));
        if tags.len() >= MAX_SERVERS {
            break;
        }
    }
    tags
}
/// Validate a Nests server relay URL (`https://` or legacy `wss://`) against
/// SSRF and embedded credentials.
fn is_safe_nests_relay_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "https" | "wss") {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    crate::validation::is_public_host(&parsed)
}

/// Parse a Kind 10112 event into a list of Nests servers.
///
/// Accepts both 3-element `["server", relay_url, auth_url]` tags (the form
/// this client publishes) and legacy 2-element `["server", relay_url]` tags.
/// For the 2-element form, the auth URL is derived from the relay URL by
/// replacing the leading `moq.` prefix with `moq-auth.` and dropping the port
/// (ecosystem convention).
///
/// Filters out entries with non-public or non-HTTPS/WSS URLs to prevent SSRF.
pub fn parse_nests_servers(event: &Event) -> Vec<NestsServer> {
    event
        .tags
        .iter()
        .filter(|t| {
            let name = t.as_slice().first().map(|s| s.as_str());
            name == Some("server") || name == Some("relay")
        })
        .filter_map(|t| {
            let slice = t.as_slice();
            let relay_url = slice.get(1)?.trim().to_string();
            if !is_safe_nests_relay_url(&relay_url) {
                return None;
            }
            let auth_url = if let Some(a) = slice.get(2) {
                let trimmed = a.trim();
                if trimmed.is_empty() {
                    derive_auth_url(&relay_url)?
                } else {
                    trimmed.to_string()
                }
            } else {
                // 2-element form — derive auth URL.
                derive_auth_url(&relay_url)?
            };
            if !crate::validation::is_public_media_url(&auth_url) {
                return None;
            }
            Some(NestsServer {
                relay_url,
                auth_url,
            })
        })
        .collect()
}

/// Derive the moq-auth URL from a MoQ relay URL.
///
/// `https://moq.example.com:4443` → `https://moq-auth.example.com`
/// `https://relay.example.com`     → `https://moq-auth.relay.example.com`
///
/// Ecosystem convention for auth-URL derivation.
pub fn derive_auth_url(relay_url: &str) -> Option<String> {
    let parsed = url::Url::parse(relay_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "https" | "wss")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !crate::validation::is_public_host(&parsed)
    {
        return None;
    }
    let host = parsed.host_str()?;
    let auth_host = if let Some(rest) = host.strip_prefix("moq.") {
        format!("moq-auth.{}", rest)
    } else {
        format!("moq-auth.{}", host)
    };
    let derived = format!("https://{}", auth_host);
    crate::validation::is_public_media_url(&derived).then_some(derived)
}
/// Build tags for a Kind 4312 admin command event
pub fn build_admin_command_tags(
    room_coordinate: &str,
    target_pubkey: &str,
    action: &str,
) -> Vec<Tag> {
    vec![
        Tag::custom("a", [room_coordinate]),
        Tag::custom("p", [target_pubkey]),
        Tag::custom("action", [action]),
    ]
}
/// Determine the display status for a nest room using presence-based liveness
pub fn nest_effective_status(
    room_status: RoomStatus,
    last_presence: Option<u64>,
    created_at: u64,
    now: u64,
) -> LiveStatus {
    if room_status == RoomStatus::Closed {
        return LiveStatus::Ended;
    }
    if let Some(ts) = last_presence
        && now.saturating_sub(ts) < PRESENCE_LIVE_THRESHOLD_SECS {
            return LiveStatus::Live;
        }
    match room_status {
        RoomStatus::Open | RoomStatus::Private => {
            // Private rooms are live-but-restricted (allowlisted): they are
            // "in progress" for listing purposes, gated as un-joinable at the
            // join button instead.
            if now.saturating_sub(created_at) > ROOM_STALE_THRESHOLD_SECS {
                LiveStatus::Ended
            } else {
                LiveStatus::Live
            }
        }
        RoomStatus::Planned => LiveStatus::Planned,
        RoomStatus::Closed => LiveStatus::Ended,
    }
}

/// Verify that a kind 4312 admin command should be honored.
///
/// Implements the client-side authority check that relays do NOT enforce:
/// the signer must be the room's host (event author) OR hold a `host`/`admin`
/// role on the active 30312. Also enforces a 60s freshness gate (relative to
/// caller-supplied `now_secs`) and dedup by event id (EGG-07 admin-command
/// conventions).
///
/// Honors `kick` (disconnect target from room) and `mute` (force-mute target
/// speaker's microphone).
pub fn should_honor_admin_command(
    event: &Event,
    space: &MeetingSpace,
    seen: &mut std::collections::HashSet<nostr::event::EventId>,
    now_secs: u64,
) -> Option<AdminAction> {
    // Freshness: only honor commands within the 60s replay window (plus minor
    // clock-skew tolerance on the future side).
    let created = event.created_at.as_secs();
    if created < now_secs.saturating_sub(60) || created > now_secs.saturating_add(120) {
        return None;
    }
    // Authority: signer is the room host (event author) OR has host/admin role.
    let signer_hex = event.pubkey.to_hex();
    if !space.can_moderate(&signer_hex) {
        return None;
    }
    // Action: parse canonical `["action", verb]` tag (falling back to content
    // if empty for interop with minimal producers).
    let action_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("action"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.as_str());
    let verb = action_tag
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| event.content.trim());
    let parsed = match verb.to_ascii_lowercase().as_str() {
        "kick" => AdminAction::Kick,
        "mute" => AdminAction::Mute,
        _ => return None,
    };
    // Dedup by event id only after validation passes.
    if !seen.insert(event.id) {
        return None;
    }
    Some(parsed)
}

/// Admin actions a client honors from kind 4312 events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminAction {
    /// Disconnect the target user from the room.
    Kick,
    /// Force-mute the target speaker's microphone without removing them.
    Mute,
}

// ---------------------------------------------------------------------------
// Feed filter helpers (Phase 2 — lobby/feed filter parity). These are
// pure functions over `MeetingSpace` so they
// can be unit-tested without a relay connection.
// ---------------------------------------------------------------------------


/// A room is considered joinable only if it carries the minimum field set
/// the ecosystem requires (rule 2): `room_name`, `status`, `service_url`,
/// `endpoint_url`, with **both** URLs passing the public-media reader rule
/// ([`crate::validation::is_public_media_url`]): `https`, no
/// embedded credentials, and a public host.
///
/// This is the single enforcement predicate for connecting to a room's
/// audio service. The feed filter, the join button and speaker promotion
/// all consult it, so a room event — which any relaying user can author —
/// can never point the client at a plaintext endpoint or at a host on the
/// user's own network. Drops d-tag-only events relays sometimes leak and
/// legacy `wss+livekit://` URLs a moq-lite client can't reach.
pub fn is_joinable(ms: &MeetingSpace) -> bool {
    !ms.room_name.is_empty()
        && crate::validation::is_public_media_url(&ms.service_url)
        && ms
            .endpoint_url
            .as_deref()
            .is_some_and(crate::validation::is_public_media_url)
}


/// Planned rooms whose `starts` is more than 1h in the past (host never
/// opened) or more than 30d in the future (likely spam) are dropped from
/// the feed (planned-room staleness and
/// `PLANNED_MAX_FUTURE_SECONDS`. A planned room WITHOUT a `starts` value
/// is also dropped — EGG-08 rule 1: "a planned room without a `starts`
/// value MUST be treated as un-renderable (rooms with unknown start times
/// pollute the listing UI)". Our own create flow always emits `starts`
/// for scheduled rooms.
pub fn is_within_planned_window(ms: &MeetingSpace, now: u64) -> bool {
    if !matches!(ms.status, RoomStatus::Planned) {
        return true;
    }
    let Some(starts) = ms.starts else {
        return false;
    };
    const PLANNED_STALE_SECS: u64 = 60 * 60;
    const PLANNED_MAX_FUTURE_SECS: u64 = 30 * 24 * 60 * 60;
    starts > now.saturating_sub(PLANNED_STALE_SECS) && starts < now + PLANNED_MAX_FUTURE_SECS
}

/// Ended rooms older than 7 days drop out of the historic feed bucket.
/// Ended-room history window. The audience can
/// still reach a recording via direct link; the feed just stops surfacing
/// it.
pub fn is_within_ended_window(ms: &MeetingSpace, now: u64) -> bool {
    if !matches!(ms.status, RoomStatus::Closed) {
        return true;
    }
    const ENDED_HISTORY_SECS: u64 = 7 * 24 * 60 * 60;
    now.saturating_sub(ms.created_at) < ENDED_HISTORY_SECS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_live_status_from_str() {
        assert_eq!(LiveStatus::from_str("planned"), Some(LiveStatus::Planned));
        assert_eq!(LiveStatus::from_str("LIVE"), Some(LiveStatus::Live));
        assert_eq!(LiveStatus::from_str("ended"), Some(LiveStatus::Ended));
        assert_eq!(LiveStatus::from_str("invalid"), None);
    }
    #[test]
    fn test_room_status_from_str() {
        assert_eq!(RoomStatus::from_str("open"), Some(RoomStatus::Open));
        assert_eq!(RoomStatus::from_str("PRIVATE"), Some(RoomStatus::Private));
        assert_eq!(RoomStatus::from_str("closed"), Some(RoomStatus::Closed));
        assert_eq!(RoomStatus::from_str("invalid"), None);
    }
    #[test]
    fn test_room_status_planned_is_distinct_from_private() {
        // `planned` (scheduled, not started, carries `starts` — EGG-08) and
        // `private` (live but allowlisted — EGG-01 rule 6) are different
        // wire states and must parse to different variants.
        assert_eq!(RoomStatus::from_str("planned"), Some(RoomStatus::Planned));
        assert_eq!(RoomStatus::from_str("Planned"), Some(RoomStatus::Planned));
        assert_eq!(RoomStatus::from_str("PLANNED"), Some(RoomStatus::Planned));
        assert_eq!(RoomStatus::from_str("private"), Some(RoomStatus::Private));
        assert_ne!(
            RoomStatus::from_str("planned"),
            RoomStatus::from_str("private")
        );
    }
    #[test]
    fn test_room_status_as_str_emits_deployed_wire_values() {
        assert_eq!(RoomStatus::Open.as_str(), "live");
        assert_eq!(RoomStatus::Private.as_str(), "private");
        assert_eq!(RoomStatus::Planned.as_str(), "planned");
        assert_eq!(RoomStatus::Closed.as_str(), "ended");
        // Round-trip: every emitted value parses back to the same variant.
        for status in [
            RoomStatus::Open,
            RoomStatus::Private,
            RoomStatus::Planned,
            RoomStatus::Closed,
        ] {
            assert_eq!(RoomStatus::from_str(status.as_str()), Some(status));
        }
    }
    #[test]
    fn test_live_status_display() {
        assert_eq!(LiveStatus::Live.to_string(), "live");
        assert_eq!(LiveStatus::Planned.to_string(), "planned");
        assert_eq!(LiveStatus::Ended.to_string(), "ended");
    }
    #[test]
    fn test_room_status_ended_alias() {
        assert_eq!(RoomStatus::from_str("ended"), Some(RoomStatus::Closed));
        assert_eq!(RoomStatus::from_str("ENDED"), Some(RoomStatus::Closed));
    }
    #[test]
    fn test_room_status_live_alias_to_open() {
        // nostrnests.com and other hosts publish status=live on kind 30312.
        // Coerce to Open so the room is treated as joinable.
        assert_eq!(RoomStatus::from_str("live"), Some(RoomStatus::Open));
        assert_eq!(RoomStatus::from_str("LIVE"), Some(RoomStatus::Open));
        assert_eq!(RoomStatus::from_str("Live"), Some(RoomStatus::Open));
    }
    #[test]
    fn test_build_meeting_space_tags() {
        let tags = build_meeting_space_tags(
            "my-room",
            "Test Room",
            RoomStatus::Open,
            "https://auth.example.com",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        );
        let d = tags.iter().find(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('d').unwrap())).and_then(|t| t.content()).unwrap();
        assert_eq!(d, "my-room");
        let title = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("title")).and_then(|t| t.as_slice().get(1).map(|s| s.as_str())).unwrap();
        assert_eq!(title, "Test Room");
        let status = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("status")).and_then(|t| t.as_slice().get(1).map(|s| s.as_str())).unwrap();
        assert_eq!(status, "live");
        assert!(tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(|x| x.as_str()) == Some("p") && s.get(3).map(|x| x.as_str()) == Some("host")
        }));
    }
    #[test]
    fn test_build_room_presence_tags() {
        let tags = build_room_presence_tags("30312:abc123:my-room", true, false, true, false);
        let a_tag = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("a")).and_then(|t| t.as_slice().get(1).map(|s| s.to_string())).unwrap();
        assert_eq!(a_tag, "30312:abc123:my-room");
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("hand") && t.as_slice().get(1).map(|s| s.as_str()) == Some("1")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("publishing") && t.as_slice().get(1).map(|s| s.as_str()) == Some("1")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("alt") && t.as_slice().get(1).map(|s| s.as_str()) == Some("Room presence")));
    }
    #[test]
    fn test_build_nests_servers_tags() {
        let servers = vec![
            NestsServer { relay_url: "https://moq.example.com:4443/".into(), auth_url: "https://moq-auth.example.com/".into() },
            NestsServer { relay_url: "https://MOQ.EXAMPLE.COM:4443".into(), auth_url: "https://dup.example.com".into() },
            NestsServer { relay_url: "https://moq2.example.com:4443".into(), auth_url: "https://moq-auth2.example.com".into() },
        ];
        let tags = build_nests_servers_tags(&servers);
        // Replaceable kind 10112 must NOT emit a `d` tag.
        assert!(!tags.iter().any(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('d').unwrap())));
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].as_slice(), &["server", "https://moq.example.com:4443", "https://moq-auth.example.com"]);
        assert_eq!(tags[1].as_slice(), &["server", "https://moq2.example.com:4443", "https://moq-auth2.example.com"]);
    }
    #[test]
    fn test_meeting_space_role_helpers() {
        let mut ms = sample_room_for_role_flip();
        let host_pk = ms.pubkey.clone();
        let admin_pk = "dd".repeat(32);
        let speaker_pk = "cc".repeat(32);
        let listener_pk = "ee".repeat(32);
        ms.providers.push(LiveParticipant {
            pubkey: admin_pk.clone(),
            relay_hint: None,
            role: Some("admin".into()),
            proof: None,
        });
        assert!(ms.is_host(&host_pk));
        assert!(ms.is_host(&host_pk.to_uppercase()));
        assert!(!ms.is_host(&admin_pk));
        assert!(ms.can_moderate(&host_pk));
        assert!(ms.can_moderate(&admin_pk));
        assert!(!ms.can_moderate(&speaker_pk));
        assert!(!ms.can_moderate(&listener_pk));
        assert!(ms.is_speak_capable(&host_pk));
        assert!(ms.is_speak_capable(&admin_pk));
        assert!(ms.is_speak_capable(&speaker_pk));
        assert!(!ms.is_speak_capable(&listener_pk));
    }
    #[test]
    fn test_should_honor_admin_command_kick_mute_and_gates() {
        let host_keys = Keys::generate();
        let admin_keys = Keys::generate();
        let rando_keys = Keys::generate();
        let target_pk = Keys::generate().public_key().to_hex();
        let mut space = sample_room_for_role_flip();
        space.pubkey = host_keys.public_key().to_hex();
        space.providers = vec![LiveParticipant {
            pubkey: admin_keys.public_key().to_hex(),
            relay_hint: None,
            role: Some("admin".into()),
            proof: None,
        }];
        let now = 1_700_000_100u64;
        let mut seen = std::collections::HashSet::new();

        // Host kick succeeds once, then dedups.
        let kick_ev = EventBuilder::new(Kind::Custom(4312), "")
            .tags(build_admin_command_tags(&space.coordinate, &target_pk, "kick"))
            .custom_created_at(Timestamp::from(now - 5))
            .finalize(&host_keys)
            .unwrap();
        assert_eq!(
            should_honor_admin_command(&kick_ev, &space, &mut seen, now),
            Some(AdminAction::Kick)
        );
        assert_eq!(
            should_honor_admin_command(&kick_ev, &space, &mut seen, now),
            None
        );

        // Admin mute succeeds.
        let mute_ev = EventBuilder::new(Kind::Custom(4312), "")
            .tags(build_admin_command_tags(&space.coordinate, &target_pk, "mute"))
            .custom_created_at(Timestamp::from(now - 10))
            .finalize(&admin_keys)
            .unwrap();
        assert_eq!(
            should_honor_admin_command(&mute_ev, &space, &mut seen, now),
            Some(AdminAction::Mute)
        );

        // Unauthorized sender rejected.
        let unauth_ev = EventBuilder::new(Kind::Custom(4312), "")
            .tags(build_admin_command_tags(&space.coordinate, &target_pk, "kick"))
            .custom_created_at(Timestamp::from(now))
            .finalize(&rando_keys)
            .unwrap();
        assert_eq!(
            should_honor_admin_command(&unauth_ev, &space, &mut seen, now),
            None
        );

        // Stale (>60s) command rejected.
        let stale_ev = EventBuilder::new(Kind::Custom(4312), "")
            .tags(build_admin_command_tags(&space.coordinate, &target_pk, "mute"))
            .custom_created_at(Timestamp::from(now - 61))
            .finalize(&host_keys)
            .unwrap();
        assert_eq!(
            should_honor_admin_command(&stale_ev, &space, &mut seen, now),
            None
        );
    }
    #[test]
    fn test_parse_nests_servers() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(10112), "")
            .tags(vec![
                Tag::identifier("nests-servers"),
                Tag::custom("server", ["wss://relay.example.com", "https://auth.example.com"]),
            ])
            .finalize(&keys)
            .unwrap();
        let servers = parse_nests_servers(&event);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].relay_url, "wss://relay.example.com");
        assert_eq!(servers[0].auth_url, "https://auth.example.com");
    }
    #[test]
    fn test_build_admin_command_tags() {
        let tags = build_admin_command_tags(
            "30312:abc:room1",
            "def456",
            "mute",
        );
        let a_tag = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("a")).and_then(|t| t.as_slice().get(1).map(|s| s.to_string())).unwrap();
        assert_eq!(a_tag, "30312:abc:room1");
        let p_tag = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p")).and_then(|t| t.as_slice().get(1).map(|s| s.to_string())).unwrap();
        assert_eq!(p_tag, "def456");
        let action = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("action")).and_then(|t| t.as_slice().get(1).map(|s| s.to_string())).unwrap();
        assert_eq!(action, "mute");
    }
    #[test]
    fn test_rebuild_meeting_space_tags_preserves_participants() {
        let ms = MeetingSpace {
            d_tag: "room-42".into(),
            event_id: "evt123".into(),
            pubkey: "aa".repeat(32),
            naddr: "naddr1test".into(),
            coordinate: "30312:aa".to_string() + &"aa".repeat(31) + ":room-42",
            created_at: 1000,
            room_name: "My Room".into(),
            summary: Some("A test room".into()),
            image: Some("https://img.example.com/pic.png".into()),
            status: RoomStatus::Open,
            service_url: "https://auth.example.com".into(),
            endpoint_url: Some("https://stream.example.com".into()),
            recording: Some("https://rec.example.com/rec.mp4".into()),
            starts: None,
            hashtags: vec!["test".into(), "nostr".into()],
            relays: vec!["wss://relay.example.com".into()],
            providers: vec![
                LiveParticipant {
                    pubkey: "bb".repeat(32),
                    relay_hint: Some("wss://r1.example.com".into()),
                    role: Some("host".into()),
                    proof: None,
                },
                LiveParticipant {
                    pubkey: "cc".repeat(32),
                    relay_hint: None,
                    role: Some("speaker".into()),
                    proof: Some("proof123".into()),
                },
            ],
        };
        let tags = rebuild_meeting_space_tags(&ms, RoomStatus::Closed);
        let p_tags: Vec<_> = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p")).collect();
        assert_eq!(p_tags.len(), 2);
        let status_tag = tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("status")).and_then(|t| t.as_slice().get(1).map(|s| s.to_string())).unwrap();
        assert_eq!(status_tag, "ended");
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("summary")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("image")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("recording")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("streaming")));
        let t_tags: Vec<_> = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("t")).collect();
        assert_eq!(t_tags.len(), 2);
    }
    #[test]
    fn test_add_meeting_space_optional_tags() {
        let mut tags = build_meeting_space_tags("room1", "Room", RoomStatus::Open, "https://auth.example.com", &"aa".repeat(32));
        add_meeting_space_optional_tags(
            &mut tags,
            Some("https://stream.example.com"),
            Some("A summary"),
            Some("https://img.example.com/pic.png"),
            Some(1700000000),
            Some("https://rec.example.com/rec.mp4"),
            &["wss://relay.example.com".to_string()],
        );
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("streaming")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("summary")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("image")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("starts")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("recording")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("relays")));
    }

    /// Helper for the role-flip tests below.
    fn sample_room_for_role_flip() -> MeetingSpace {
        MeetingSpace {
            d_tag: "room-42".into(),
            event_id: "evt123".into(),
            pubkey: "aa".repeat(32),
            naddr: "naddr1test".into(),
            coordinate: format!("30312:{}:room-42", "aa".repeat(32)),
            created_at: 1000,
            room_name: "My Room".into(),
            summary: Some("A test room".into()),
            image: None,
            status: RoomStatus::Open,
            service_url: "https://auth.example.com".into(),
            endpoint_url: Some("https://stream.example.com".into()),
            recording: None,
            starts: None,
            hashtags: vec![],
            relays: vec![],
            providers: vec![
                LiveParticipant {
                    pubkey: "bb".repeat(32),
                    relay_hint: None,
                    role: Some("host".into()),
                    proof: None,
                },
                LiveParticipant {
                    pubkey: "cc".repeat(32),
                    relay_hint: None,
                    role: Some("speaker".into()),
                    proof: None,
                },
            ],
        }
    }

    #[test]
    fn test_rebuild_with_role_promotes_existing_participant() {
        let ms = sample_room_for_role_flip();
        // Promote a brand-new participant.
        let target = "dd".repeat(32);
        let tags = rebuild_meeting_space_tags_with_role(&ms, &target, "speaker").unwrap();
        // The target should appear with role "speaker".
        let target_tag = tags
            .iter()
            .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
            .find(|t| t.as_slice().get(1).map(|s| s.as_str()) == Some(target.as_str()))
            .expect("target p-tag should exist");
        assert_eq!(target_tag.as_slice().get(3).map(|s| s.as_str()), Some("speaker"));
        // Existing participants' roles preserved.
        let host_tag = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
            .find(|t| t.as_slice().get(1).map(|s| s.as_str()) == Some("bb".repeat(32).as_str())).unwrap();
        assert_eq!(host_tag.as_slice().get(3).map(|s| s.as_str()), Some("host"));
        // 3 p-tags total (host, existing speaker, new speaker).
        let p_count = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p")).count();
        assert_eq!(p_count, 3);
    }

    #[test]
    fn test_rebuild_with_role_overrides_existing_role() {
        let ms = sample_room_for_role_flip();
        // Demote the existing speaker (cc) to participant.
        let target = "cc".repeat(32);
        let tags = rebuild_meeting_space_tags_with_role(&ms, &target, "participant").unwrap();
        // No new p-tag added.
        let p_count = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p")).count();
        assert_eq!(p_count, 2);
        // Target's role updated.
        let target_tag = tags.iter().filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
            .find(|t| t.as_slice().get(1).map(|s| s.as_str()) == Some(target.as_str())).unwrap();
        assert_eq!(target_tag.as_slice().get(3).map(|s| s.as_str()), Some("participant"));
    }

    #[test]
    fn test_rebuild_with_role_refuses_host_reassignment() {
        let ms = sample_room_for_role_flip();
        let result = rebuild_meeting_space_tags_with_role(&ms, "bb".repeat(32).as_str(), "host");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_lowercase().contains("host"));
    }

    #[test]
    fn test_rebuild_with_role_rejects_unknown_role() {
        let ms = sample_room_for_role_flip();
        let result = rebuild_meeting_space_tags_with_role(&ms, "cc".repeat(32).as_str(), "bogus");
        assert!(result.is_err());
    }

    #[test]
    fn test_rebuild_with_role_preserves_optional_fields() {
        let mut ms = sample_room_for_role_flip();
        ms.hashtags = vec!["nostr".into()];
        ms.recording = Some("https://rec.example.com/r.mp4".into());
        ms.image = Some("https://img.example.com/i.png".into());
        let tags = rebuild_meeting_space_tags_with_role(&ms, "cc".repeat(32).as_str(), "participant").unwrap();
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("streaming")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("summary")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("image")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("recording")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("t")));
    }

    #[test]
    fn test_parse_meeting_space_extracts_starts_tag() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("room-1"),
                Tag::custom("title", ["Test"]),
                Tag::custom("status", ["open"]),
                Tag::custom("auth", ["https://auth.example.com"]),
                Tag::custom("streaming", ["https://stream.example.com"]),
                Tag::custom("starts", ["1700000000"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms = parse_meeting_space(&event).unwrap();
        assert_eq!(ms.starts, Some(1700000000));
    }

    #[test]
    fn test_parse_meeting_space_starts_optional() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("room-1"),
                Tag::custom("title", ["Test"]),
                Tag::custom("status", ["open"]),
                Tag::custom("auth", ["https://auth.example.com"]),
                Tag::custom("streaming", ["https://stream.example.com"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms = parse_meeting_space(&event).unwrap();
        assert_eq!(ms.starts, None);
    }

    #[test]
    fn test_parse_meeting_space_planned_status() {
        // Hosts publish status=planned (+ starts) for scheduled rooms.
        // Without the alias the parser defaults to Open, which the feed ages
        // out to Ended after 10 minutes — misclassifying every scheduled
        // scheduled room.
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("room-1"),
                Tag::custom("title", ["Test"]),
                Tag::custom("status", ["planned"]),
                Tag::custom("auth", ["https://auth.example.com"]),
                Tag::custom("streaming", ["https://stream.example.com"]),
                Tag::custom("starts", ["1700000000"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms = parse_meeting_space(&event).unwrap();
        assert_eq!(ms.status, RoomStatus::Planned);
        // Planned (no presence) buckets as Planned via nest_effective_status;
        // the scheduled window applies via is_within_planned_window.
        assert!(is_within_planned_window(&ms, 1_700_000_000));
    }

    #[test]
    fn test_planned_without_starts_outside_window() {
        // EGG-08 rule 1: a planned room without a `starts` value is
        // un-renderable. Our create flow always emits `starts`, so this only
        // affects foreign non-conformant rooms.
        let mut ms = joinable_room();
        ms.status = RoomStatus::Planned;
        ms.starts = None;
        assert!(!is_within_planned_window(&ms, 1_700_000_000));
    }

    #[test]
    fn test_private_room_parses_and_buckets_live() {
        // EGG-01 rule 6: `private` = live-but-allowlisted. It is in progress
        // for listing purposes (buckets Live), distinct from `planned`.
        let keys = nostr::key::Keys::generate();
        let event = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("room-1"),
                Tag::custom("title", ["Test"]),
                Tag::custom("status", ["private"]),
                Tag::custom("auth", ["https://auth.example.com"]),
                Tag::custom("streaming", ["https://stream.example.com"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms = parse_meeting_space(&event).unwrap();
        assert_eq!(ms.status, RoomStatus::Private);
        // Freshly created private room (within the 10-min staleness window)
        // buckets as Live for listing purposes; the join button gates access.
        assert_eq!(
            nest_effective_status(ms.status, None, 1_700_000_000, 1_700_000_050),
            LiveStatus::Live
        );
        // Private rooms are not subject to the planned window.
        assert!(is_within_planned_window(&ms, 1_700_000_000));
    }

    #[test]
    fn test_rebuild_meeting_space_tags_round_trips_starts() {
        let mut ms = sample_room_for_role_flip();
        ms.starts = Some(1_700_000_000);
        let tags = rebuild_meeting_space_tags(&ms, ms.status);
        assert!(
            tags.iter().any(|t| {
                t.as_slice().first().map(|s| s.as_str()) == Some("starts")
                    && t.as_slice().get(1).map(|s| s.as_str()) == Some("1700000000")
            }),
            "starts tag should be emitted on rebuild, got: {:?}",
            tags.iter().map(|t| t.as_slice()).collect::<Vec<_>>()
        );
    }

    fn joinable_room() -> MeetingSpace {
        MeetingSpace {
            starts: None,
            ..sample_room_for_role_flip()
        }
    }

    #[test]
    fn test_is_joinable_accepts_valid_room() {
        let ms = joinable_room();
        assert!(is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_rejects_non_https_service() {
        let mut ms = joinable_room();
        ms.service_url = "wss://auth.example.com".into();
        assert!(!is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_rejects_missing_endpoint() {
        let mut ms = joinable_room();
        ms.endpoint_url = None;
        assert!(!is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_rejects_empty_name() {
        let mut ms = joinable_room();
        ms.room_name = "".into();
        assert!(!is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_rejects_non_public_service_host() {
        // A room event is remote-controlled: a private or loopback service
        // URL would turn the NIP-98 auth request into a probe of the user's
        // own network, whatever scheme it carries.
        for url in [
            "https://localhost:4443",
            "https://127.0.0.1:4443",
            "https://10.0.0.5",
            "https://192.168.1.20:8443",
            "https://172.16.0.1",
            "https://169.254.169.254", // cloud metadata endpoint
            "https://100.64.0.1",      // CGNAT
            "https://[::1]",
            "https://[::ffff:127.0.0.1]",
            "https://0.0.0.0",
        ] {
            let mut ms = joinable_room();
            ms.service_url = url.into();
            assert!(!is_joinable(&ms), "{url} must not be joinable");
        }
    }

    #[test]
    fn test_is_joinable_rejects_non_public_endpoint_host() {
        let mut ms = joinable_room();
        ms.endpoint_url = Some("https://192.168.1.20:4443".into());
        assert!(!is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_rejects_embedded_credentials() {
        let mut ms = joinable_room();
        ms.service_url = "https://user:secret@auth.example.com".into();
        assert!(!is_joinable(&ms));
        let mut ms = joinable_room();
        ms.endpoint_url = Some("https://user:secret@stream.example.com".into());
        assert!(!is_joinable(&ms));
    }

    #[test]
    fn test_is_joinable_accepts_public_hosts_with_ports() {
        let mut ms = joinable_room();
        ms.service_url = "https://moq-auth.example.com:8443".into();
        ms.endpoint_url = Some("https://moq.example.com:4443".into());
        assert!(is_joinable(&ms));
    }

    #[test]
    fn test_is_within_planned_window_allows_recent_past() {
        let mut ms = joinable_room();
        ms.status = RoomStatus::Planned;
        ms.starts = Some(1_000_000_000); // arbitrary past ts
        let now = 1_000_000_000 + 30 * 60; // 30 min after starts
        assert!(is_within_planned_window(&ms, now));
    }

    #[test]
    fn test_is_within_planned_window_rejects_stale_past() {
        let mut ms = joinable_room();
        ms.status = RoomStatus::Planned;
        ms.starts = Some(1_000_000_000);
        let now = 1_000_000_000 + 2 * 60 * 60; // 2h after starts
        assert!(!is_within_planned_window(&ms, now));
    }

    #[test]
    fn test_is_within_planned_window_rejects_far_future() {
        let mut ms = joinable_room();
        ms.status = RoomStatus::Planned;
        ms.starts = Some(1_000_000_000);
        let now = 1_000_000_000 - 60 * 24 * 60 * 60; // 60d before starts
        assert!(!is_within_planned_window(&ms, now));
    }

    #[test]
    fn test_is_within_planned_window_passes_through_open_rooms() {
        let ms = joinable_room(); // status Open
        assert!(is_within_planned_window(&ms, 1_000_000_000));
    }

    #[test]
    fn test_is_within_ended_window_allows_recent() {
        let mut ms = joinable_room();
        ms.status = RoomStatus::Closed;
        ms.created_at = 1_000_000_000;
        let now = 1_000_000_000 + 3 * 24 * 60 * 60; // 3d after creation
        assert!(is_within_ended_window(&ms, now));
    }

    #[test]
    fn test_is_within_ended_window_rejects_old() {
        let mut ms = joinable_room();
        ms.status = RoomStatus::Closed;
        ms.created_at = 1_000_000_000;
        let now = 1_000_000_000 + 10 * 24 * 60 * 60; // 10d after creation
        assert!(!is_within_ended_window(&ms, now));
    }

    #[test]
    fn test_parse_live_stream_lenient_uppercase_hashtags_and_bare_p_tags() {
        let keys = Keys::generate();
        let host_keys = Keys::generate();
        let guest_keys = Keys::generate();
        let goal_id = EventId::from_byte_array([0x11; 32]);
        let pinned_id = EventId::from_byte_array([0x22; 32]);
        let event = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("stream-upper"),
                Tag::custom("title", ["Bitcoin Live Show"]),
                Tag::custom("summary", ["Talking Nostr & sats"]),
                Tag::custom("image", ["https://cdn.example.com/thumb.jpg"]),
                Tag::custom("streaming", ["moq://relay.example.com/stream"]),
                Tag::custom("streaming", ["https://stream.example.com/live/index.m3u8"]),
                Tag::custom("recording", ["https://vod.example.com/replay.mp4"]),
                Tag::custom("status", ["LIVE"]),
                Tag::custom("current_participants", ["42"]),
                Tag::custom("total_participants", ["120"]),
                Tag::custom("starts", ["1700000000"]),
                Tag::custom("t", ["Bitcoin"]),
                Tag::custom("t", ["Nostr"]),
                Tag::custom("t", ["bitcoin"]),
                Tag::custom("relays", ["not-a-relay", "wss://relay.example.com", "wss://livechat.example.com"]),
                Tag::custom("p", [host_keys.public_key().to_hex(), String::new(), "host".to_string()]),
                Tag::custom("p", [guest_keys.public_key().to_hex()]),
                Tag::custom("goal", [goal_id.to_hex()]),
                Tag::custom("pinned", [pinned_id.to_hex()]),
                Tag::custom("content-warning", ["Loud audio"]),
                Tag::custom("a", [format!("30402:{}:merch-hat", host_keys.public_key().to_hex())]),
            ])
            .custom_created_at(Timestamp::from(1700000100))
            .finalize(&keys)
            .unwrap();

        // Upstream strict parser rejects uppercase #t and bare p tags, proving why lenient parsing is required.
        assert!(parse_nip53_live_event(&event).is_none());

        let parsed = parse_live_stream(&event).expect("lenient parser must succeed");
        assert_eq!(parsed.d_tag, "stream-upper");
        assert_eq!(parsed.title.as_deref(), Some("Bitcoin Live Show"));
        assert_eq!(
            parsed.streaming_url.as_deref(),
            Some("https://stream.example.com/live/index.m3u8")
        );
        assert_eq!(
            parsed.streaming_urls,
            vec![
                "https://stream.example.com/live/index.m3u8".to_string(),
                "moq://relay.example.com/stream".to_string(),
            ]
        );
        assert_eq!(
            parsed.recording_url.as_deref(),
            Some("https://vod.example.com/replay.mp4")
        );
        assert_eq!(parsed.raw_status, LiveStatus::Live);
        assert_eq!(parsed.current_participants, Some(42));
        assert_eq!(parsed.total_participants, Some(120));
        assert_eq!(parsed.tags, vec!["bitcoin", "nostr"]);
        assert_eq!(parsed.relays.len(), 2);
        assert_eq!(parsed.host_pubkey.as_deref(), Some(host_keys.public_key().to_hex().as_str()));
        assert_eq!(parsed.participants.len(), 2);
        assert_eq!(parsed.participants[1].role, LiveParticipantRole::Participant);
        assert_eq!(parsed.goal_event_id, Some(goal_id.to_hex()));
        assert_eq!(parsed.pinned, vec![pinned_id.to_hex()]);
        assert_eq!(parsed.content_warning.as_deref(), Some("Loud audio"));
        assert_eq!(parsed.product_coords.len(), 1);
        assert!(parsed.naddr().starts_with("naddr1"));
    }

    #[test]
    fn test_effective_stream_status_staleness() {
        // Fresh live stream stays Live
        assert_eq!(
            effective_stream_status(LiveStatus::Live, 10_000, Some(9_000), None, 10_500),
            LiveStatus::Live
        );
        // Live stream >1h without update flips to Ended
        assert_eq!(
            effective_stream_status(LiveStatus::Live, 10_000, Some(9_000), None, 13_601),
            LiveStatus::Ended
        );
        // Live stream past `ends` flips to Ended
        assert_eq!(
            effective_stream_status(LiveStatus::Live, 10_000, Some(9_000), Some(10_200), 10_201),
            LiveStatus::Ended
        );
        // Planned stream in future stays Planned
        assert_eq!(
            effective_stream_status(LiveStatus::Planned, 10_000, Some(20_000), None, 15_000),
            LiveStatus::Planned
        );
        // Planned stream >8h past starts flips to Ended
        assert_eq!(
            effective_stream_status(LiveStatus::Planned, 10_000, Some(10_000), None, 10_000 + PLANNED_STREAM_STALE_PAST_SECS + 1),
            LiveStatus::Ended
        );
    }

    #[test]
    fn test_parse_live_raid_and_clip() {
        let keys = Keys::generate();
        let target_pk = Keys::generate().public_key().to_hex();
        let raid_ev = EventBuilder::new(Kind::Custom(KIND_LIVE_RAID), "Raid incoming!")
            .tags(vec![
                Tag::custom("a", [format!("30311:{}:src", keys.public_key().to_hex()), String::new(), "root".to_string()]),
                Tag::custom("a", [format!("30311:{target_pk}:dst"), "wss://relay.example.com".to_string(), "mention".to_string()]),
            ])
            .finalize(&keys)
            .unwrap();
        let raid = parse_live_raid(&raid_ev).expect("raid parses");
        assert_eq!(raid.to_coordinate.as_deref(), Some(format!("30311:{target_pk}:dst").as_str()));
        assert_eq!(raid.to_relay_hint.as_deref(), Some("wss://relay.example.com"));

        let clip_ev = EventBuilder::new(Kind::Custom(KIND_LIVE_CLIP), "Best moment")
            .tags(vec![
                Tag::custom("a", [format!("30311:{target_pk}:dst")]),
                Tag::custom("r", ["https://cdn.example.com/clip.mp4"]),
                Tag::custom("title", ["Epic clip"]),
            ])
            .finalize(&keys)
            .unwrap();
        let clip = parse_live_clip(&clip_ev).expect("clip parses");
        assert_eq!(clip.title.as_deref(), Some("Epic clip"));
        assert_eq!(clip.clip_url.as_deref(), Some("https://cdn.example.com/clip.mp4"));
    }

    #[test]
    fn test_parse_live_stream_content_warning_underscore_and_empty() {
        let keys = Keys::generate();
        let ev_underscore = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("nsfw-underscore"),
                Tag::custom("title", ["Late Night Stream"]),
                Tag::custom("status", ["live"]),
                Tag::custom("content_warning", ["NSFW"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_live_stream(&ev_underscore).expect("parses");
        assert_eq!(parsed.content_warning.as_deref(), Some("NSFW"));

        let ev_empty = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("nsfw-empty"),
                Tag::custom("status", ["live"]),
                Tag::custom("content_warning", Vec::<String>::new()),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_empty = parse_live_stream(&ev_empty).expect("parses");
        assert_eq!(parsed_empty.content_warning.as_deref(), Some(""));
    }

    #[test]
    fn test_parse_nests_servers_rejects_ssrf_urls() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(10112), "")
            .tags(vec![
                Tag::custom("server", ["https://127.0.0.1:4443", "https://moq-auth.example.com"]),
                Tag::custom("server", ["https://moq.example.com:4443", "https://169.254.169.254"]),
                Tag::custom("server", ["http://moq.example.com:4443", "https://moq-auth.example.com"]),
                Tag::custom("server", ["https://moq.example.com:4443", "http://moq-auth.example.com"]),
                Tag::custom("server", ["https://localhost:4443"]),
                Tag::custom("server", ["https://moq.nostrnests.com:4443", "https://moq-auth.nostrnests.com"]),
            ])
            .finalize(&keys)
            .unwrap();
        let servers = parse_nests_servers(&event);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].relay_url, "https://moq.nostrnests.com:4443");
        assert_eq!(servers[0].auth_url, "https://moq-auth.nostrnests.com");
    }

    #[test]
    fn test_parse_meeting_space_derives_auth_url_from_streaming_when_missing() {
        let keys = Keys::generate();
        let ev_moq = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("stream-only-1"),
                Tag::custom("title", ["Streaming Only Room"]),
                Tag::custom("status", ["live"]),
                Tag::custom("streaming", ["https://moq.example.com:4443"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms_moq = parse_meeting_space(&ev_moq).expect("should parse without explicit auth/service");
        assert_eq!(ms_moq.service_url, "https://moq-auth.example.com");
        assert_eq!(
            ms_moq.endpoint_url.as_deref(),
            Some("https://moq.example.com:4443")
        );
        assert!(is_joinable(&ms_moq));

        let ev_relay = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("stream-only-2"),
                Tag::custom("title", ["Generic Relay Room"]),
                Tag::custom("status", ["open"]),
                Tag::custom("streaming", ["https://relay.example.com:4443"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ms_relay = parse_meeting_space(&ev_relay).expect("should derive moq-auth prefix");
        assert_eq!(ms_relay.service_url, "https://moq-auth.relay.example.com");
        assert!(is_joinable(&ms_relay));

        // Non-public streaming URL without auth/service must still be rejected.
        let ev_local = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("stream-only-local"),
                Tag::custom("title", ["Localhost Room"]),
                Tag::custom("status", ["live"]),
                Tag::custom("streaming", ["https://127.0.0.1:4443"]),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(parse_meeting_space(&ev_local).is_err());

        // Missing auth, service, and streaming must still be rejected.
        let ev_missing = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("no-endpoints"),
                Tag::custom("title", ["Empty Room"]),
                Tag::custom("status", ["live"]),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(parse_meeting_space(&ev_missing).is_err());
    }

    #[test]
    fn test_parse_live_stream_thumb_fallback_and_moq_streaming() {
        let keys = Keys::generate();

        // 1. Falls back to `thumb` when `image` is absent, and accepts `moq://` as sole streaming tag.
        let thumb_and_moq = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("moq-only"),
                Tag::custom("status", ["live"]),
                Tag::custom("thumb", ["https://cdn.example.com/fallback-thumb.jpg"]),
                Tag::custom("streaming", ["moq://moq.example.com:4443/live/room1"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_live_stream(&thumb_and_moq).expect("moq stream parses");
        assert_eq!(
            parsed.image.as_deref(),
            Some("https://cdn.example.com/fallback-thumb.jpg")
        );
        assert_eq!(
            parsed.streaming_url.as_deref(),
            Some("moq://moq.example.com:4443/live/room1")
        );
        assert_eq!(
            parsed.streaming_urls,
            vec!["moq://moq.example.com:4443/live/room1".to_string()]
        );

        // 2. Explicit `image` takes precedence over `thumb` regardless of tag ordering.
        let image_after_thumb = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("both-images"),
                Tag::custom("status", ["live"]),
                Tag::custom("thumb", ["https://cdn.example.com/thumb.jpg"]),
                Tag::custom("image", ["https://cdn.example.com/cover.jpg"]),
                Tag::custom("streaming", ["moq://relay.example.com/live"]),
                Tag::custom("streaming", ["https://cdn.example.com/live.m3u8"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_both = parse_live_stream(&image_after_thumb).expect("both parses");
        assert_eq!(
            parsed_both.image.as_deref(),
            Some("https://cdn.example.com/cover.jpg")
        );
        assert_eq!(
            parsed_both.streaming_url.as_deref(),
            Some("https://cdn.example.com/live.m3u8")
        );
        assert_eq!(
            parsed_both.streaming_urls,
            vec![
                "https://cdn.example.com/live.m3u8".to_string(),
                "moq://relay.example.com/live".to_string(),
            ]
        );

        // 3. Rejects SSRF / loopback / credentialed `moq://` and unsafe `thumb` URLs.
        let unsafe_ev = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("unsafe-urls"),
                Tag::custom("status", ["live"]),
                Tag::custom("thumb", ["http://127.0.0.1/internal.jpg"]),
                Tag::custom("streaming", ["moq://127.0.0.1:4443/live"]),
                Tag::custom("streaming", ["moq://172.16.0.1/live"]),
                Tag::custom("streaming", ["moq://[::1]/live"]),
                Tag::custom("streaming", ["moq://localhost/live"]),
                Tag::custom("streaming", ["moq://user:pass@relay.example.com/live"]),
                Tag::custom("streaming", ["moq://"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_unsafe = parse_live_stream(&unsafe_ev).expect("unsafe event parses");
        assert!(parsed_unsafe.image.is_none());
        assert!(parsed_unsafe.streaming_url.is_none());
        assert!(parsed_unsafe.streaming_urls.is_empty());
    }
}
