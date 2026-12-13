//! nostr-sdk 0.45 compatibility helpers — the single module where removed-SDK
//! APIs are re-implemented (folded here from `utils/sdk_compat.rs` so the next
//! SDK migration touches exactly one module inside the client wrapper).
//!
//! The 0.45 SDK removed the high-level `Client::fetch_metadata` /
//! `NostrDatabaseExt::{metadata, contacts, contacts_public_keys}` helpers.
//! These functions reimplement them on top of the 0.45 builder APIs with
//! identical semantics (see nostr-database 0.44 `ext.rs`).

use std::time::Duration;

use nostr::key::PublicKey;
use nostr::nips::nip01::Metadata;
use nostr_sdk::client::Client;
use nostr_sdk::prelude::{Filter, Kind};




/// Contact-list pubkeys for `pubkey` from the local database (kind 3 p-tags).
///
/// Replacement for the removed `NostrDatabaseExt::contacts_public_keys`.
pub async fn db_contacts_public_keys(
    client: &Client,
    pubkey: PublicKey,
) -> Result<std::collections::HashSet<PublicKey>, nostr_database::error::Error> {
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::ContactList)
        .limit(1);
    let events = client.database().query(filter).await?;
    Ok(events
        .iter()
        .max_by_key(|e| e.created_at)
        .map(|e| e.tags.public_keys().collect())
        .unwrap_or_default())
}

/// Contact pubkeys joined with their kind 0 metadata from the local database,
/// plus the `created_at` of the newest kind-0 event per contact (`None` for
/// contacts with no stored kind 0).
///
/// Contacts without a stored kind 0 get `Metadata::default()`, matching the
/// removed `NostrDatabaseExt::contacts`. The timestamp lets the
/// PROFILE_CACHE warmup stamp `event_created_at` so revalidation anchors on
/// the snapshot's DATA age instead of the insertion moment — without it, a
/// kind 0 replaced on the network while this client was away (e.g. a Ditto
/// account deletion later restored) renders stale for a full TTL.
pub async fn db_contact_profiles(
    client: &Client,
    pubkey: PublicKey,
) -> Result<Vec<(PublicKey, Metadata, Option<u64>)>, nostr_database::error::Error> {
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::ContactList)
        .limit(1);
    let events = client.database().query(filter).await?;
    let Some(latest) = events.iter().max_by_key(|e| e.created_at) else {
        return Ok(Vec::new());
    };
    let pubkeys: Vec<PublicKey> = latest.tags.public_keys().collect();
    if pubkeys.is_empty() {
        return Ok(Vec::new());
    }

    let metadata_filter = Filter::new().kind(Kind::Metadata).authors(pubkeys.clone());
    let metadata_events = client.database().query(metadata_filter).await?;

    // Newest-wins per pubkey: the DB may hold multiple kind-0 versions for
    // one author (the desktop ndb backend returns them all). Explicit
    // selection emits exactly one entry per contact, keeps stale versions
    // from double-counting in logs, and makes the missing-pubkey extension
    // an O(n) map lookup instead of an O(n²) scan.
    let mut newest: std::collections::HashMap<PublicKey, &nostr::event::Event> =
        std::collections::HashMap::with_capacity(pubkeys.len());
    for event in metadata_events.iter() {
        match newest.entry(event.pubkey) {
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if event.created_at > slot.get().created_at {
                    slot.insert(event);
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(event);
            }
        }
    }
    let mut out: Vec<(PublicKey, Metadata, Option<u64>)> = Vec::with_capacity(pubkeys.len());
    for pk in pubkeys {
        match newest.get(&pk) {
            Some(event) => {
                let metadata = Metadata::from_json(&event.content).unwrap_or_default();
                out.push((pk, metadata, Some(event.created_at.as_secs())));
            }
            None => out.push((pk, Metadata::default(), None)),
        }
    }
    Ok(out)
}
