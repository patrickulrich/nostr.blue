//! Relay management module
//!
//! This module provides centralized relay state management for the Nostr client.
//! It is organized into submodules for different concerns:
//!
//! - `signals` - Reactive state signals for relay pool and connection status
//! - `pool` - Functions for adding/removing relays and applying relay lists
//! - `connection` - Connection management and fetching from specific relays
//! - `nip65` - NIP-65 relay list metadata and NIP-17 DM relay lists
//! - `nip51_lists` - Shared NIP-51 private relay-list codec (encrypt/decrypt/merge/publish)
//! - `display` - Display-friendly relay info for UI components
//! - `scoring` - Relay performance scoring (internal, not re-exported)
//!
//! # Design Principles
//!
//! **IMPORTANT**: All functions in this module take `client: &Client` as a parameter
//! rather than calling `nostr_client::get_client()` internally. This avoids circular
//! dependencies and makes the code more testable.
//!
//! ```rust,ignore
//! // WRONG - creates circular dependency
//! pub async fn add_relay(url: &str) {
//!     let client = nostr_client::get_client().unwrap();  // DON'T DO THIS
//! }
//!
//! // CORRECT - parameterized, no circular dependency
//! pub async fn add_relay(client: &Client, url: &str) {
//!     // Works correctly
//! }
//! ```
pub mod auth_coordinator;
pub mod connection;
pub mod coverage;
pub mod display;
pub mod e2e_override;
pub mod health;
pub mod hint_index;
pub mod hints;
pub mod nip11_info;
pub mod nip51_lists;
pub mod nip65;
pub mod persistence;
pub mod pool;
pub mod refusal;
pub mod room_relays;
pub mod signals;
pub mod specialty;
pub mod suggestions;
pub use connection::{
    any_user_read_relay_connected, ensure_relays_ready,
    fetch_event_by_coordinate_with_relays, fetch_events_from_relays,
    try_connect_relays, wait_for_user_read_relay_connected,
    wait_for_user_read_relays_quorum, wait_for_user_relays, USER_READ_RELAY_QUORUM_FRACTION,
};
pub use display::{get_relay_display_info, RelayDisplayInfo};
pub use health::start_health_poll;
pub use hints::make_naddr_with_hints;
pub use nip65::{
    apply_local_relays_to_client, default_dm_relays,
    default_favorite_relays, default_indexer_relays, default_relays, default_search_relays,
    is_favorite_relays_user_configured, is_search_relays_user_configured,
    set_favorite_relays_user_configured, set_search_relays_user_configured,
    get_read_relays, get_write_relays, init_local_relays_from_cache,
    init_own_relay_lists, init_user_relay_lists, load_broadcast_relays,
    publish_blocked_relays, publish_broadcast_relays, publish_dm_relay_list, publish_favorite_relays,
    publish_indexer_relays, publish_outbox_relays, publish_proxy_relays, publish_relay_list,
    publish_search_relays, publish_trusted_relays,
    reset_dm_relays_to_default,
    reset_general_relays_to_default, save_broadcast_relays, save_local_relays,
    start_relay_list_subscription, stop_relay_list_subscription,
    RelayConfig,
    RelayListMetadata, BLOCKED_RELAYS, BROADCAST_RELAYS, FAVORITE_RELAYS, INDEXER_RELAYS, LOCAL_RELAYS, OUTBOX_RELAYS,
    PROXY_RELAYS, SEARCH_RELAYS, TRUSTED_RELAYS, USER_RELAY_METADATA,
};
#[cfg(feature = "web")]
pub use nip65::load_local_relays;
pub use pool::{
    is_relay_blocked, DEFAULT_RELAYS,
};
pub use room_relays::ensure_room_relays;
#[cfg(feature = "nests")]
pub use room_relays::{effective_room_relays, user_nip65_relays};
pub use signals::{
    RelayInfo, RelayPoolStoreStoreExt, RELAY_CONNECTED,
    RELAY_POOL, USER_RELAYS_APPLIED,
};
pub use specialty::{
    count_radio_stations, ensure_attestation_relay_connected, ensure_connected, ensure_gif_relay, ensure_radio_relay_connected,
    ensure_search_relays_connected, ensure_video_relay_connected_bounded,
    ensure_video_relay_url, radio_publish_target_relays,
    urls as specialty_urls,
};
#[cfg(feature = "mostro")]
pub use specialty::p2p_urls;
