//! Unified 3-stage viewer event resolution hook (`use_viewer_event`):
//!
//! 1. **0ms synchronous seed** from an optional `prefetched` event or
//!    `event_cache::{peek_note, peek_addressable}` (so navigating from any feed
//!    card paints instantaneously without a spinner flash).
//! 2. **Local SDK database lookup** (instant offline & warm cache parity across
//!    Web `nostr-sqlite`, Desktop `nostr-ndb`, and Android `nostr-ndb`).
//! 3. **Hinted/outbox network SWR** via `nostr_client::fetch_event_by_id` or
//!    `nostr_client::fetch_event_by_coordinate_with_relays`, ingesting fresh
//!    events into `event_cache` and updating in place when a newer replaceable
//!    revision arrives.

use crate::hooks::use_stale_guard;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::nostr_client::{self, FetchProfile};
use crate::utils::nips::nip19::parse_event_id;
use dioxus::prelude::*;
use nostr::event::{Event, EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip19::{FromBech32, Nip19Coordinate};

/// Address of a single Nostr event viewed by a detail screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEventRef {
    /// Hex event ID, `note1…`, or `nevent1…` (preserving relay & author TLV hints).
    EventId(String),
    /// `naddr1…` bech32 coordinate or raw `kind:pubkey:d-tag`.
    Naddr(String),
}

impl ViewerEventRef {
    /// Parse an `EventId` if this reference targets a regular event.
    pub fn event_id(&self) -> Option<EventId> {
        match self {
            ViewerEventRef::EventId(raw) => parse_event_id(raw).map(|p| p.event_id),
            ViewerEventRef::Naddr(_) => None,
        }
    }

    /// Parse `(CoordinateKey, relay_hints)` if this reference targets a
    /// replaceable/addressable event.
    pub fn coordinate(&self) -> Option<(CoordinateKey, Vec<String>)> {
        match self {
            ViewerEventRef::Naddr(raw) => parse_coordinate_ref(raw),
            ViewerEventRef::EventId(_) => None,
        }
    }
}

/// Parse an `naddr1…` or `kind:pubkey:d` string into `(CoordinateKey, relay_hints)`.
pub fn parse_coordinate_ref(raw: &str) -> Option<(CoordinateKey, Vec<String>)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed);
    if let Ok(nip19) = Nip19Coordinate::from_bech32(stripped) {
        let hints = nip19.relays.iter().map(|r| r.to_string()).collect();
        return Some((
            CoordinateKey::new(
                nip19.coordinate.kind.as_u16(),
                nip19.coordinate.public_key,
                nip19.coordinate.identifier,
            ),
            hints,
        ));
    }
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(stripped)
        && let Ok(pubkey) = PublicKey::from_hex(&parsed.pubkey)
    {
        return Some((
            CoordinateKey::new(parsed.kind, pubkey, parsed.identifier),
            Vec::new(),
        ));
    }
    None
}

fn event_matches_target(ev: &Event, target: &ViewerEventRef) -> bool {
    match target {
        ViewerEventRef::EventId(_) => target.event_id().is_some_and(|eid| ev.id == eid),
        ViewerEventRef::Naddr(_) => target.coordinate().is_some_and(|(ck, _)| {
            ev.kind.as_u16() == ck.kind
                && ev.pubkey == ck.pubkey
                && (Kind::from(ck.kind).is_replaceable()
                    || ev.tags.identifier().as_deref().unwrap_or("") == ck.identifier.as_str())
        }),
    }
}

fn should_accept_fetched_event(
    current: Option<&Event>,
    incoming: &Event,
    target: &ViewerEventRef,
) -> bool {
    match current {
        None => true,
        Some(cur) => {
            if !event_matches_target(cur, target) {
                true
            } else {
                cur.id != incoming.id && incoming.created_at >= cur.created_at
            }
        }
    }
}

fn seed_from_cache(target: Option<&ViewerEventRef>, prefetched: Option<Event>) -> Option<Event> {
    if let Some(ev) = prefetched {
        event_cache::ingest_event(&ev);
        if target.is_none_or(|t| event_matches_target(&ev, t)) {
            return Some(ev);
        }
    }
    let target = target?;
    if let Some(id) = target.event_id() {
        return event_cache::peek_note(&id).map(|e| (*e.event).clone());
    }
    if let Some((coord_key, _)) = target.coordinate() {
        return event_cache::peek_addressable(&coord_key).map(|e| (*e.event).clone());
    }
    None
}

/// Reactive state returned by [`use_viewer_event`].
#[derive(Clone, Copy, PartialEq)]
pub struct ViewerEventResource {
    pub event: ReadSignal<Option<Event>>,
    pub loading: ReadSignal<bool>,
    pub error: ReadSignal<Option<String>>,
    pub refresh: Callback<()>,
}

/// Fetch a single viewer event via 0ms `event_cache` seed → local SDK DB →
/// hinted/outbox network SWR (`fetch_event_by_id` or
/// `fetch_event_by_coordinate_with_relays`).
pub fn use_viewer_event(
    target: Option<ViewerEventRef>,
    prefetched: Option<Event>,
) -> ViewerEventResource {
    let initial_seed = seed_from_cache(target.as_ref(), prefetched.clone());
    let has_initial = initial_seed.is_some();
    let initial_loading = target.is_some() && !has_initial;
    let mut event_sig = use_signal(move || initial_seed);
    let mut loading_sig = use_signal(move || initial_loading);
    let mut error_sig = use_signal(|| None::<String>);
    let stale = use_stale_guard();
    let refresh_nonce = use_stale_guard();

    let retry_tick = refresh_nonce.track();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let network_ready = client_ready && (!has_signer || relays_applied);

    use_effect(use_reactive(
        (&target, &network_ready, &retry_tick),
        move |(target_opt, ready, _tick)| {
            let Some(ref target_ref) = target_opt else {
                stale.bump();
                event_sig.set(None);
                loading_sig.set(false);
                error_sig.set(None);
                return;
            };

            // Re-seed synchronously from cache when the target address changes.
            // If the current signal holds a *different* target from prior in-place
            // navigation, clear it immediately so stale content never persists and
            // Stage 2 network fetch is never skipped.
            let cached_now = seed_from_cache(Some(target_ref), None);
            if let Some(ref ev) = cached_now {
                let same_id = event_sig.peek().as_ref().is_some_and(|e| e.id == ev.id);
                if !same_id {
                    event_sig.set(Some(ev.clone()));
                }
                error_sig.set(None);
                loading_sig.set(false);
            } else {
                let current_matches = event_sig
                    .peek()
                    .as_ref()
                    .is_some_and(|cur| event_matches_target(cur, target_ref));
                if !current_matches {
                    event_sig.set(None);
                    error_sig.set(None);
                    loading_sig.set(true);
                } else if event_sig.peek().is_none() {
                    loading_sig.set(true);
                }
            }

            if !ready {
                return;
            }

            let target_owned = target_ref.clone();
            let token = stale.bump();
            error_sig.set(None);

            spawn(async move {
                // Stage 1: local SDK DB lookup (instant parity on Web/Desktop/Android).
                if let Some(client) = nostr_client::get_client() {
                    let db_hit = match &target_owned {
                        ViewerEventRef::EventId(_) => {
                            if let Some(eid) = target_owned.event_id() {
                                client.database().event_by_id(&eid).await.ok().flatten()
                            } else {
                                None
                            }
                        }
                        ViewerEventRef::Naddr(_) => {
                            if let Some((ck, _)) = target_owned.coordinate() {
                                let k = Kind::from(ck.kind);
                                let filter = if k.is_replaceable() {
                                    Filter::new().kind(k).author(ck.pubkey).limit(1)
                                } else {
                                    Filter::new()
                                        .kind(k)
                                        .author(ck.pubkey)
                                        .identifier(ck.identifier.clone())
                                        .limit(1)
                                };
                                client
                                    .database()
                                    .query(filter)
                                    .await
                                    .ok()
                                    .and_then(|evs| {
                                        evs.into_iter().max_by_key(|e| e.created_at)
                                    })
                            } else {
                                None
                            }
                        }
                    };

                    if stale.is_stale(token) {
                        return;
                    }
                    if let Some(ev) = db_hit {
                        event_cache::ingest_event(&ev);
                        let should_update = should_accept_fetched_event(
                            event_sig.peek().as_ref(),
                            &ev,
                            &target_owned,
                        );
                        if should_update {
                            event_sig.set(Some(ev));
                        }
                        loading_sig.set(false);
                    }
                }

                // Stage 2: network resolution / SWR.
                // Immutable regular events that already painted the matching target
                // from cache/DB need no redundant network fetch unless the user clicked Retry.
                let is_coordinate = target_owned.coordinate().is_some();
                let current_matches = event_sig
                    .peek()
                    .as_ref()
                    .is_some_and(|cur| event_matches_target(cur, &target_owned));
                if !is_coordinate && current_matches && _tick == 0 {
                    loading_sig.set(false);
                    return;
                }

                let fetched: Result<Option<Event>, String> = match &target_owned {
                    ViewerEventRef::EventId(raw) => {
                        let primary = nostr_client::fetch_event_by_id(raw, FetchProfile::Ui)
                            .await
                            .map(|opt| opt.map(|loc| loc.event))
                            .map_err(|e| e.to_string());
                        // Cold deep-link fallback: if a regular NIP-71 video or kindless
                        // event ID missed general READ relays, query the GOSSIP-only video
                        // specialty relay before reporting not-found.
                        match primary {
                            Ok(None) => {
                                let trimmed = raw.trim();
                                let stripped = trimmed
                                    .strip_prefix("nostr:")
                                    .or_else(|| trimmed.strip_prefix("NOSTR:"))
                                    .unwrap_or(trimmed);
                                let should_try_video_relay = match nostr::nips::nip19::Nip19::from_bech32(stripped) {
                                    Ok(nostr::nips::nip19::Nip19::Event(nevent)) => nevent
                                        .kind
                                        .is_none_or(|k| crate::utils::video_kinds::is_video_kind(k.as_u16())),
                                    Ok(nostr::nips::nip19::Nip19::EventId(_)) => true,
                                    Err(_) => EventId::from_hex(stripped).is_ok(),
                                    _ => false,
                                };
                                if should_try_video_relay
                                    && let Some(eid) = target_owned.event_id()
                                    && let Some(client) = nostr_client::get_client()
                                    && let Some(video_url) =
                                        crate::stores::relay::ensure_video_relay_url(
                                            &client,
                                            std::time::Duration::from_secs(3),
                                        )
                                        .await
                                {
                                    let filter = Filter::new().id(eid).limit(1);
                                    match crate::stores::relay::fetch_events_from_relays(
                                        &client,
                                        filter,
                                        vec![video_url],
                                        std::time::Duration::from_secs(4),
                                    )
                                    .await
                                    {
                                        Ok(events) => Ok(events.into_iter().next()),
                                        Err(_) => Ok(None),
                                    }
                                } else {
                                    Ok(None)
                                }
                            }
                            other => other,
                        }
                    }
                    ViewerEventRef::Naddr(_) => {
                        match target_owned.coordinate() {
                            Some((ck, hints)) => {
                                nostr_client::fetch_event_by_coordinate_with_relays(
                                    ck.kind,
                                    ck.pubkey.to_hex(),
                                    ck.identifier,
                                    hints,
                                )
                                .await
                                .map_err(|e| e.to_string())
                            }
                            None => Err("Invalid event coordinate".to_string()),
                        }
                    }
                };

                if stale.is_stale(token) {
                    return;
                }
                match fetched {
                    Ok(Some(ev)) => {
                        event_cache::ingest_event(&ev);
                        let should_update = should_accept_fetched_event(
                            event_sig.peek().as_ref(),
                            &ev,
                            &target_owned,
                        );
                        if should_update {
                            event_sig.set(Some(ev));
                        }
                        error_sig.set(None);
                    }
                    Ok(None) => {
                        if event_sig.peek().is_none() {
                            error_sig.set(None);
                        }
                    }
                    Err(e) => {
                        if event_sig.peek().is_none() {
                            error_sig.set(Some(e));
                        }
                    }
                }
                loading_sig.set(false);
            });
        },
    ));

    let refresh = use_callback(move |(): ()| {
        refresh_nonce.bump();
    });

    ViewerEventResource {
        event: event_sig.into(),
        loading: loading_sig.into(),
        error: error_sig.into(),
        refresh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip19::ToBech32;

    #[test]
    fn parse_coordinate_ref_accepts_bech32_naddr_and_raw_kpi() {
        let pk = nostr::key::Keys::generate().public_key();
        let coord = Coordinate::new(Kind::LongFormTextNote, pk).identifier("hello-world");
        let naddr = coord.to_bech32().unwrap();

        let (k1, hints1) = parse_coordinate_ref(&naddr).expect("bech32 naddr");
        assert_eq!(k1, CoordinateKey::new(30023, pk, "hello-world"));
        assert!(hints1.is_empty());

        let raw = format!("30023:{}:hello-world", pk.to_hex());
        let (k2, _) = parse_coordinate_ref(&raw).expect("raw kpi");
        assert_eq!(k2, k1);
    }

    #[test]
    fn switching_targets_accepts_older_incoming_event_but_rejects_older_same_coordinate() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::types::Timestamp;

        let keys = nostr::key::Keys::generate();
        let newer_note = EventBuilder::new(Kind::TextNote, "newer")
            .custom_created_at(Timestamp::from(2_000))
            .finalize(&keys)
            .unwrap();
        let older_note = EventBuilder::new(Kind::TextNote, "older")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&keys)
            .unwrap();

        let target_older = ViewerEventRef::EventId(older_note.id.to_hex());
        assert!(!event_matches_target(&newer_note, &target_older));
        assert!(event_matches_target(&older_note, &target_older));
        // Navigating from newer_note to older_note MUST accept older_note even though created_at is lower.
        assert!(should_accept_fetched_event(
            Some(&newer_note),
            &older_note,
            &target_older,
        ));

        let coord = Coordinate::new(Kind::LongFormTextNote, keys.public_key()).identifier("slug-a");
        let target_coord = ViewerEventRef::Naddr(coord.to_bech32().unwrap());
        let rev2 = EventBuilder::new(Kind::LongFormTextNote, "v2")
            .tag(nostr::event::Tag::identifier("slug-a"))
            .custom_created_at(Timestamp::from(2_000))
            .finalize(&keys)
            .unwrap();
        let rev1 = EventBuilder::new(Kind::LongFormTextNote, "v1")
            .tag(nostr::event::Tag::identifier("slug-a"))
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&keys)
            .unwrap();
        // Same coordinate: reject stale older revision.
        assert!(!should_accept_fetched_event(Some(&rev2), &rev1, &target_coord));
        // Same coordinate: accept newer revision.
        assert!(should_accept_fetched_event(Some(&rev1), &rev2, &target_coord));
    }
}
