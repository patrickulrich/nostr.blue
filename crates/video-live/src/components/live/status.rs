use nostr::nips::nip53::LiveEventStatus;
use nostr::types::time::Timestamp;
use nostrblue_protocol::nips::nip53::{effective_stream_status, LiveStatus};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Planned,
    Live,
    Ended,
}

impl StreamStatus {
    /// Get effective status accounting for stale "live" streams (NIP-53 1hr rule).
    pub fn effective_status(status: Self, last_updated: Timestamp) -> Self {
        Self::effective_status_full(status, last_updated.as_secs(), None, None)
    }

    /// Get effective status accounting for `starts`, `ends`, and NIP-53 staleness rules
    /// on the sanctioned platform clock.
    pub fn effective_status_full(
        status: Self,
        last_updated_secs: u64,
        starts: Option<u64>,
        ends: Option<u64>,
    ) -> Self {
        let now = crate::platform::timestamp::now_secs();
        effective_stream_status(status.into(), last_updated_secs, starts, ends, now).into()
    }
}

impl From<LiveStatus> for StreamStatus {
    fn from(status: LiveStatus) -> Self {
        match status {
            LiveStatus::Planned => Self::Planned,
            LiveStatus::Live => Self::Live,
            LiveStatus::Ended => Self::Ended,
        }
    }
}

impl From<StreamStatus> for LiveStatus {
    fn from(status: StreamStatus) -> Self {
        match status {
            StreamStatus::Planned => Self::Planned,
            StreamStatus::Live => Self::Live,
            StreamStatus::Ended => Self::Ended,
        }
    }
}

impl From<&LiveEventStatus> for StreamStatus {
    fn from(status: &LiveEventStatus) -> Self {
        match status {
            LiveEventStatus::Live => StreamStatus::Live,
            LiveEventStatus::Ended => StreamStatus::Ended,
            LiveEventStatus::Planned => StreamStatus::Planned,
            LiveEventStatus::Custom(_) => StreamStatus::Planned,
        }
    }
}
