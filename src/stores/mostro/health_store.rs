//! Live Mostro daemon health telemetry store (kind 38389, `mostro v0.20.5`).
//!
//! Caches verified [`DaemonHealth`] snapshots keyed by lowercase daemon hex
//! pubkey, updated monotonically by `(seq, created_at)`.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_mostro::health::{parse_health_event, DaemonHealth, NOSTR_HEALTH_EVENT_KIND};

const DAEMON_HEALTH_CAP: usize = 256;

/// O(1) per-daemon reactive map: lowercase daemon hex pubkey → latest verified [`DaemonHealth`].
pub static DAEMON_HEALTH: GlobalEntityStore<String, DaemonHealth> =
    Global::new(|| EntityMap::new(DAEMON_HEALTH_CAP));

/// Parse and monotonically upsert a kind-38389 event into [`DAEMON_HEALTH`].
/// Returns `true` if the stored snapshot changed.
pub fn ingest_health_event(event: &nostr::event::Event) -> bool {
    let now = crate::platform::timestamp::now_secs() as i64;
    let Some(health) = parse_health_event(event, now) else {
        return false;
    };
    upsert_health(health)
}

/// Monotonically insert a verified [`DaemonHealth`] snapshot.
pub fn upsert_health(health: DaemonHealth) -> bool {
    if dioxus_core::Runtime::try_current().is_none() {
        return false;
    }
    let key = health.daemon_pubkey.to_ascii_lowercase();
    let store = DAEMON_HEALTH.resolve();
    if let Some(existing) = store.peek_entry(&key)
        && !health.is_newer_than(&existing)
    {
        return false;
    }
    store.insert_entry(key, health);
    true
}

/// O(1) reactively read the latest health telemetry for `daemon_pubkey_hex`.
pub fn get_health(daemon_pubkey_hex: &str) -> Option<DaemonHealth> {
    dioxus_core::Runtime::try_current()?;
    let key = daemon_pubkey_hex.trim().to_ascii_lowercase();
    DAEMON_HEALTH.resolve().get_tracked(&key)
}

/// Build a kind-38389 subscription filter for a single Mostro daemon.
pub fn health_filter_for_daemon(daemon_pk: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(NOSTR_HEALTH_EVENT_KIND))
        .author(daemon_pk)
        .identifier(daemon_pk.to_hex())
        .limit(1)
}

/// One-shot batch fetch of kind-38389 health events for one or more daemons.
pub async fn fetch_health_for_daemons(pubkeys: &[PublicKey], relays: &[String]) {
    if pubkeys.is_empty() {
        return;
    }
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let filter = Filter::new()
        .kind(Kind::Custom(NOSTR_HEALTH_EVENT_KIND))
        .authors(pubkeys.iter().copied())
        .limit(pubkeys.len().saturating_mul(2).max(10));
    let targets: Vec<_> = relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|url| (url, vec![filter.clone()]))
        .collect();
    let target = if targets.is_empty() {
        nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        nostr_client::FetchTarget::Targeted(targets)
    };
    if let Ok(events) =
        nostr_client::fetch_with_client(&client, target, nostr_client::FetchProfile::Fast).await
    {
        for ev in events.into_iter() {
            ingest_health_event(&ev);
        }
    }
}

/// Clear all cached health telemetry (called on logout / reset).
pub fn clear_all() {
    if dioxus_core::Runtime::try_current().is_some() {
        DAEMON_HEALTH.resolve().clear_entries();
    }
}
