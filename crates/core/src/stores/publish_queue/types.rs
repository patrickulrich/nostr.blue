use dioxus_stores::Store;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Per-relay delivery outcome for a queued publish attempt (`A6`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RelayPublishOutcome {
    Accepted,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum QueueEventStatus {
    Pending,
    Publishing,
    Success,
    PartialFailure,
    Failed { error: String },
    MaxRetriesExceeded { error: String },
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum QueueEventType {
    Note,
    Reaction,
    Repost,
    Article,
    Profile,
    Contacts,
    Media,
    Edit,
    DirectMessage,
    /// Mostro daemon protocol traffic (restore session, LastTradeIndex,
    /// take/settle, disputes). Not a user-authored DM — labeled distinctly
    /// in the publish-queue UI to avoid "I sent no DMs" confusion.
    Mostro,
    Calendar,
    Shop,
    Cashu,
    Bch,
    Community,
    Channel,
    Group,
    PinBoard,
    Topic,
    Pack,
    Mute,
    Poll,
    Bookmark,
    GitHosting,
    Nsite,
    RelayList,
    /// NIP-101e workout record (kind 1301).
    Workout,
    Other(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueuedEvent {
    pub id: String,
    pub event_json: String,
    pub event_type: QueueEventType,
    pub event_id: String,
    pub pubkey: String,
    pub status: QueueEventStatus,
    pub target_relays: Option<Vec<String>>,
    pub created_at: u64,
    pub retry_count: u32,
    pub max_retries: u32,
    pub last_retry_at: Option<u64>,
    pub metadata: HashMap<String, String>,
    #[serde(default)]
    pub kind: Option<nostr::event::Kind>,
    #[serde(default)]
    pub d_tag: Option<String>,
    /// Hex pubkey of the logged-in account that enqueued this event.
    ///
    /// Distinct from [`Self::pubkey`] (the event's NIP-01 signing pubkey) for
    /// ephemeral-signed gift wraps (`kind 1059`), Marmot MLS messages
    /// (`kind 445`), and Mostro trade-key events, so account isolation in
    /// `load_from_storage()` retains them without breaking NIP-01 coalescing.
    #[serde(default)]
    pub owner_pubkey: Option<String>,
    /// Per-relay publish outcomes accumulated across attempts (`A6`).
    /// Retry paths target only relays currently marked `Failed(_)` without
    /// mutating `target_relays`.
    #[serde(default)]
    pub relay_outcomes: HashMap<String, RelayPublishOutcome>,
}

#[derive(Clone, Debug, Default, Store)]
pub struct PublishQueueStore {
    pub events: Vec<QueuedEvent>,
}
