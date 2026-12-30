//! Attestations & Trusted Lists reactive store (kinds 31871–31874, 11871, 30392–30395, 10040, 1040).
//!
//! Design invariants:
//! - Reactive target index [`ATTESTATIONS_BY_TARGET`] uses O(1) per-key
//!   [`GlobalEntityStore`] subscriptions so feed/detail cards never trigger
//!   whole-feed re-render storms.
//! - Dedicated attestation relay (`wss://relay.attestr.xyz`) is kept strictly
//!   `RelayCapabilities::GOSSIP` and targeted only by attestation reads/writes.
//! - Trusted-attestor resolution is security-enforced: direct policy lists are
//!   filtered strictly by `authors: [subject]`, and delegated provider lists
//!   are filtered strictly by `authors: delegated_providers` from the subject's
//!   newest kind-`10040` event (with subject-specific `t=subject:<hex>` override
//!   over global provider lists). Unfiltered public recommendations are never
//!   treated as trust policy.

use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::relay;
use crate::stores::{auth_store, signer};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::{Event, EventBuilder, Kind, Tag};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostr::types::url::RelayUrl;
use nostrblue_protocol::attestations::{
    self, AssertionRef, AttestationStatus, ParsedAttestation, ParsedAttestationRequest,
    ParsedTrustedAttestors, KIND_ATTESTATION, KIND_ATTESTATION_REQUEST, KIND_ATTESTOR_PROFICIENCY,
    KIND_ATTESTOR_RECOMMENDATION, KIND_OTS_ATTESTATION, KIND_TRUSTED_ATTESTORS_LEGACY,
    KIND_TRUSTED_LIST_MAX, KIND_TRUSTED_LIST_MIN,
};
use nostrblue_protocol::nip85::{self, KIND_TRUSTED_PROVIDERS};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

const MAX_CACHED_TARGETS: usize = 1_024;
const MAX_CACHED_TRUST_ENTRIES: usize = 256;
const MAX_CACHED_PROFICIENCIES: usize = 512;
const TRUST_CACHE_TTL_SECS: u64 = 900;

/// A resolved attestation alongside its signed Nostr event and optional NIP-03 anchor flag.
#[derive(Clone, Debug, PartialEq)]
pub struct AttestationRecord {
    pub parsed: ParsedAttestation,
    pub event: Event,
    pub ots_anchored: bool,
}

/// An attestation request (kind 31872) paired with its raw event.
#[derive(Clone, Debug, PartialEq)]
pub struct AttestationRequestRecord {
    pub parsed: ParsedAttestationRequest,
    pub event: Event,
}

/// Why an attestor pubkey is trusted for a given subject and assertion kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedAttestorTrustReason {
    pub attestor_pubkey: String,
    /// Present in the subject's direct kind-30392/31874/31873 list.
    pub via_direct_list: bool,
    /// Kind-10040 delegated provider pubkeys that included this attestor.
    pub provider_pubkeys: Vec<String>,
}

/// O(1) per-target reactive store of resolved kind-31871 attestations, keyed by
/// [`AssertionRef::canonical_key`] (`e:<hex>` or `a:<kind:pubkey:d>`).
pub static ATTESTATIONS_BY_TARGET: GlobalEntityStore<String, Vec<AttestationRecord>> =
    Global::new(|| EntityMap::new(MAX_CACHED_TARGETS));

/// Non-reactive LRU mirror synchronized with [`ATTESTATIONS_BY_TARGET`] so host
/// tests and non-UI services (e.g. AI tools) can read cached entries safely.
static ATTESTATIONS_CACHE: LazyLock<Mutex<LruCache<String, Vec<AttestationRecord>>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_CACHED_TARGETS).expect("non-zero"),
        ))
    });

type TrustedAttestorsCache = LruCache<(String, u16), (u64, Vec<TrustedAttestorTrustReason>)>;
type ProficiencyCache = LruCache<String, (u64, Vec<u16>)>;

/// Cached resolved trusted attestors keyed by `(subject_pubkey_hex, assertion_kind)`.
static TRUSTED_ATTESTORS_CACHE: LazyLock<Mutex<TrustedAttestorsCache>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(MAX_CACHED_TRUST_ENTRIES).expect("non-zero"),
    ))
});

/// Cached attestor proficiency kinds keyed by `pubkey_hex`.
static PROFICIENCY_CACHE: LazyLock<Mutex<ProficiencyCache>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(MAX_CACHED_PROFICIENCIES).expect("non-zero"),
    ))
});

/// Clear all account-scoped and session-cached attestation state (called on logout).
pub fn clear_attestation_state() {
    ATTESTATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    TRUSTED_ATTESTORS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PROFICIENCY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        ATTESTATIONS_BY_TARGET.resolve().clear_entries();
    }
}

/// Invalidate cached trusted-attestor policy entries for `subject_pubkey_hex`
/// (or all entries if `None`).
pub fn invalidate_trusted_attestors_cache(subject_pubkey_hex: Option<&str>) {
    let mut cache = TRUSTED_ATTESTORS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match subject_pubkey_hex {
        Some(pk) => {
            let needle = pk.to_ascii_lowercase();
            let keys: Vec<(String, u16)> = cache
                .iter()
                .filter(|((subj, _), _)| subj == &needle)
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                cache.pop(&k);
            }
        }
        None => cache.clear(),
    }
}

/// O(1) reactive lookup of cached attestations for `target`.
/// Subscribes only to `target.canonical_key()` when called inside a Dioxus component.
pub fn get_cached_attestations_tracked(target: &AssertionRef) -> Option<Vec<AttestationRecord>> {
    let key = target.canonical_key();
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(records) = ATTESTATIONS_BY_TARGET.resolve().get_tracked(&key)
    {
        return Some(records);
    }
    ATTESTATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key)
        .cloned()
}

/// Write resolved records for `target_key` into both the LRU cache and the O(1) reactive store.
fn store_target_records(target_key: String, records: Vec<AttestationRecord>) {
    ATTESTATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(target_key.clone(), records.clone());
    if dioxus::core::Runtime::try_current().is_some() {
        ATTESTATIONS_BY_TARGET
            .resolve()
            .insert_entry(target_key, records);
    }
}

/// Build resolved `AttestationRecord`s from raw kind-31871 events using strict
/// NIP-01 addressable replacement and revocation inheritance.
fn resolve_records_from_events(events: &[Event]) -> Vec<AttestationRecord> {
    let by_id: HashMap<String, &Event> = events.iter().map(|e| (e.id.to_hex(), e)).collect();
    let mut resolved = attestations::resolve_attestations(events);
    resolved.sort_compact_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    resolved
        .into_iter()
        .filter_map(|parsed| {
            let ev = (*by_id.get(&parsed.event_id)?).clone();
            Some(AttestationRecord {
                parsed,
                event: ev,
                ots_anchored: false,
            })
        })
        .collect()
}

/// Merge newly observed kind-31871 events for a specific target with any already-cached
/// raw events so revocations and status transitions always supersede older versions.
fn merge_and_store_target(target_key: &str, incoming: &[Event]) -> Vec<AttestationRecord> {
    let existing_records = ATTESTATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(target_key)
        .cloned()
        .unwrap_or_default();
    let mut prior_refs_by_slot: HashMap<(String, String), AssertionRef> = HashMap::new();
    let mut combined: Vec<Event> = Vec::with_capacity(existing_records.len() + incoming.len());
    for rec in existing_records {
        if let Some(aref) = rec.parsed.assertion_ref {
            prior_refs_by_slot.insert(
                (rec.parsed.attestor_pubkey, rec.parsed.d_tag),
                aref,
            );
        }
        combined.push(rec.event);
    }
    let mut seen: HashSet<String> = combined.iter().map(|e| e.id.to_hex()).collect();
    for ev in incoming {
        if seen.insert(ev.id.to_hex()) {
            combined.push(ev.clone());
        }
    }
    let resolved: Vec<AttestationRecord> = resolve_records_from_events(&combined)
        .into_iter()
        .map(|mut rec| {
            // Preserve inherited target binding when a cached tagless `s=revoked`
            // replacement outlives the older tagged assertion event on relays.
            if rec.parsed.assertion_ref.is_none()
                && rec.parsed.status == Some(AttestationStatus::Revoked)
                && let Some(prev_ref) = prior_refs_by_slot
                    .get(&(rec.parsed.attestor_pubkey.clone(), rec.parsed.d_tag.clone()))
            {
                rec.parsed.assertion_ref = Some(prev_ref.clone());
            }
            rec
        })
        .filter(|rec| {
            rec.parsed
                .assertion_ref
                .as_ref()
                .is_some_and(|r| r.canonical_key() == target_key)
        })
        .collect();
    store_target_records(target_key.to_string(), resolved.clone());
    resolved
}

/// Priority-merged read across local DB + `wss://relay.attestr.xyz` (GOSSIP-only,
/// unless blocked/E2E) + user's connected READ relays + optional extra relay hints.
async fn fetch_from_attestation_and_read_relays(
    filters: Vec<Filter>,
    extra_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    fetch_from_attestation_and_read_relays_inner(filters, extra_relays, profile, false).await
}

async fn fetch_from_attestation_and_read_relays_strict(
    filters: Vec<Filter>,
    extra_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    fetch_from_attestation_and_read_relays_inner(filters, extra_relays, profile, true).await
}

async fn fetch_from_attestation_and_read_relays_inner(
    filters: Vec<Filter>,
    extra_relays: &[String],
    profile: FetchProfile,
    strict_network: bool,
) -> Result<Vec<Event>, String> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    relay::wait_for_user_relays(
        std::time::Duration::from_secs(6),
        "attestation_store::fetch",
    )
    .await;
    let client = nostr_client::get_client().ok_or_else(|| "Nostr client not initialized".to_string())?;

    // 1. Instant local DB check (merged with network results below; skipped on strict RMW).
    let mut dedup: HashMap<String, Event> = HashMap::new();
    if !strict_network {
        for f in &filters {
            if let Ok(local_events) = client.database().query(f.clone()).await {
                for ev in local_events {
                    dedup.insert(ev.id.to_hex(), ev);
                }
            }
        }
    }

    // 2. Connect dedicated attestation relay (GOSSIP-only) + any extra relay hints
    //    via an RAII ephemeral guard so hint relays are cleaned up on exit/cancel.
    let mut targeted_urls: Vec<RelayUrl> = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    if let Some(att_url) = relay::ensure_attestation_relay_connected(&client).await
        && let Ok(parsed) = RelayUrl::parse(&att_url)
    {
        let key = crate::services::admission_policy::relay_key(parsed.as_str());
        if seen_urls.insert(key) {
            targeted_urls.push(parsed);
        }
    }
    let e2e_active = relay::e2e_override::active_e2e_relay().is_some();
    let mut _hint_guard = None;
    if !e2e_active {
        let mut hint_strs = Vec::new();
        for raw in extra_relays {
            if relay::is_relay_blocked(raw) {
                continue;
            }
            if let Ok(parsed) = RelayUrl::parse(raw) {
                let key = crate::services::admission_policy::relay_key(parsed.as_str());
                if seen_urls.insert(key) {
                    hint_strs.push(parsed.as_str().to_string());
                    targeted_urls.push(parsed);
                }
            }
        }
        if !hint_strs.is_empty() {
            let guard = relay::coverage::connect_ephemeral_relays_guarded(&client, &hint_strs).await;
            _hint_guard = Some(guard);
        }
    }

    // 3. Query targeted attestation/hint relays + general READ pool in parallel.
    let has_targeted = !targeted_urls.is_empty();
    let targeted_fut = async {
        if !has_targeted {
            return Ok(Vec::new());
        }
        let target_map: Vec<(RelayUrl, Vec<Filter>)> = targeted_urls
            .into_iter()
            .map(|u| (u, filters.clone()))
            .collect();
        nostr_client::fetch_with_client(&client, FetchTarget::Targeted(target_map), profile)
            .await
            .map_err(|e| format!("{e}"))
    };
    let auto_fut = async {
        nostr_client::fetch_with_client(&client, FetchTarget::Auto(filters.clone()), profile)
            .await
            .map_err(|e| format!("{e}"))
    };
    let (targeted_res, auto_res) = futures::future::join(targeted_fut, auto_fut).await;
    if strict_network {
        // Fail closed on read-modify-write when all attempted relay fetches fail
        // so an offline/timeout error can never look like an empty list and wipe
        // existing kind-10040 providers or recommendations.
        let any_ok = auto_res.is_ok() || (has_targeted && targeted_res.is_ok());
        if !any_ok {
            let err = auto_res
                .err()
                .or_else(|| targeted_res.err())
                .unwrap_or_else(|| "Relay query failed".to_string());
            return Err(format!("Could not verify existing events from relays: {err}"));
        }
    }
    for ev in targeted_res
        .unwrap_or_default()
        .into_iter()
        .chain(auto_res.unwrap_or_default())
    {
        dedup.insert(ev.id.to_hex(), ev);
    }
    Ok(dedup.into_values().collect())
}

/// Build the dual-destination target relay list: user's write relays + `wss://relay.attestr.xyz`
/// (unless blocked by user or E2E override is active).
fn attestation_publish_target_relays() -> Vec<String> {
    if let Some(e2e_url) = relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    let mut relays = relay::get_write_relays();
    if relays.is_empty() {
        relays = relay::DEFAULT_RELAYS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
    }
    let mut seen: HashSet<String> = relays
        .iter()
        .map(|u| crate::services::admission_policy::relay_key(u))
        .collect();
    if !relay::is_relay_blocked(relay::specialty_urls::ATTESTATION) {
        let att_key =
            crate::services::admission_policy::relay_key(relay::specialty_urls::ATTESTATION);
        if seen.insert(att_key) {
            relays.push(relay::specialty_urls::ATTESTATION.to_string());
        }
    }
    relays
}

/// Sign `builder` and enqueue it for dual-destination delivery via `publish_queue`.
async fn publish_attestation_builder(
    builder: EventBuilder,
    label: &str,
) -> Result<Event, String> {
    let event = publish_queue::signing::sign_event_builder(builder).await?;
    let targets = attestation_publish_target_relays();
    if let Some(client) = nostr_client::get_client() {
        let _ = client.database().save_event(&event).await;
    }
    publish_queue::enqueue(
        event.clone(),
        QueueEventType::Other(label.to_string()),
        Some(targets),
        HashMap::new(),
    )
    .await;
    Ok(event)
}

/// Build follow-up addressable-slot filters `(kind:31871, authors, #d)` WITHOUT
/// target `#e`/`#a` filters so spec-compliant tagless `["s", "revoked"]`
/// replacement events are always discovered across local DB and relays.
fn build_replacement_filters_for_slots(slots: &HashSet<(PublicKey, String)>) -> Vec<Filter> {
    if slots.is_empty() {
        return Vec::new();
    }
    let mut by_author_named: HashMap<PublicKey, Vec<String>> = HashMap::new();
    let mut empty_d_authors: Vec<PublicKey> = Vec::new();
    for (pk, d_tag) in slots {
        if d_tag.is_empty() {
            if !empty_d_authors.contains(pk) {
                empty_d_authors.push(*pk);
            }
        } else {
            by_author_named.entry(*pk).or_default().push(d_tag.clone());
        }
    }

    let mut filters: Vec<Filter> = Vec::new();
    if by_author_named.len() <= 16 {
        for (pk, mut d_tags) in by_author_named {
            d_tags.sort_unstable();
            d_tags.dedup();
            for chunk in d_tags.chunks(50) {
                let limit = (chunk.len() * 4).clamp(10, 200);
                filters.push(
                    Filter::new()
                        .kind(Kind::Custom(KIND_ATTESTATION))
                        .author(pk)
                        .identifiers(chunk.iter().cloned())
                        .limit(limit),
                );
            }
        }
    } else {
        let entries: Vec<(PublicKey, Vec<String>)> = by_author_named.into_iter().collect();
        for group in entries.chunks(16) {
            let authors: Vec<PublicKey> = group.iter().map(|(pk, _)| *pk).collect();
            let mut d_tags: Vec<String> = group
                .iter()
                .flat_map(|(_, ds)| ds.iter().cloned())
                .collect();
            d_tags.sort_unstable();
            d_tags.dedup();
            for d_chunk in d_tags.chunks(100) {
                filters.push(
                    Filter::new()
                        .kind(Kind::Custom(KIND_ATTESTATION))
                        .authors(authors.clone())
                        .identifiers(d_chunk.iter().cloned())
                        .limit(200),
                );
            }
        }
    }
    for chunk in empty_d_authors.chunks(16) {
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_ATTESTATION))
                .authors(chunk.to_vec())
                .limit(100),
        );
    }
    filters
}

/// Fetch all kind-31871 attestations targeting a single `AssertionRef` and populate
/// the O(1) reactive store [`ATTESTATIONS_BY_TARGET`].
///
/// Performs a second-pass addressable slot lookup (`(author, d_tag)` without
/// `#e`/`#a` filter) across local DB and relays so spec-compliant tagless
/// `["s", "revoked"]` replacement events supersede prior `Valid` assertions.
pub async fn fetch_attestations_for_ref(
    target: &AssertionRef,
) -> Result<Vec<AttestationRecord>, String> {
    let filter = match target {
        AssertionRef::EventId(hex) => {
            let eid = nostr::event::EventId::from_hex(hex)
                .map_err(|e| format!("Invalid event id: {e}"))?;
            Filter::new()
                .kind(Kind::Custom(KIND_ATTESTATION))
                .event(eid)
                .limit(200)
        }
        AssertionRef::Address(coord) => Filter::new()
            .kind(Kind::Custom(KIND_ATTESTATION))
            .custom_tag(SingleLetterTag::from_char('a').expect("valid tag"), coord.clone())
            .limit(200),
    };
    let mut events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Ui).await?;

    let target_key = target.canonical_key();
    let mut slots: HashSet<(PublicKey, String)> = HashSet::new();
    for ev in &events {
        if ev.kind.as_u16() == KIND_ATTESTATION {
            let d_tag = ev.tags.identifier().unwrap_or_default().to_string();
            slots.insert((ev.pubkey, d_tag));
        }
    }
    if let Some(cached) = ATTESTATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&target_key)
    {
        for rec in cached {
            if rec.event.kind.as_u16() == KIND_ATTESTATION {
                let d_tag = rec.event.tags.identifier().unwrap_or_default().to_string();
                slots.insert((rec.event.pubkey, d_tag));
            }
        }
    }

    let replacement_filters = build_replacement_filters_for_slots(&slots);
    if !replacement_filters.is_empty()
        && let Ok(replacements) =
            fetch_from_attestation_and_read_relays(replacement_filters, &[], FetchProfile::Ui).await
    {
        for ev in replacements {
            if ev.kind.as_u16() != KIND_ATTESTATION {
                continue;
            }
            let d_tag = ev.tags.identifier().unwrap_or_default().to_string();
            if slots.contains(&(ev.pubkey, d_tag)) {
                events.push(ev);
            }
        }
    }

    Ok(merge_and_store_target(&target_key, &events))
}

/// Fetch recent kind-31871 attestations globally (for `/attestations` Feed tab).
pub async fn fetch_recent_attestations(limit: usize) -> Result<Vec<AttestationRecord>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_ATTESTATION))
        .limit(limit.clamp(1, 300));
    let events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Std).await?;
    let resolved = resolve_records_from_events(&events);
    // Warm per-target reactive cache as a free side effect.
    let mut grouped: HashMap<String, Vec<Event>> = HashMap::new();
    for rec in &resolved {
        if let Some(ref aref) = rec.parsed.assertion_ref {
            grouped
                .entry(aref.canonical_key())
                .or_default()
                .push(rec.event.clone());
        }
    }
    for (key, evs) in grouped {
        let _ = merge_and_store_target(&key, &evs);
    }
    Ok(resolved)
}

/// Fetch kind-31871 attestations issued by `pubkey_hex`.
pub async fn fetch_attestations_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> Result<Vec<AttestationRecord>, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_ATTESTATION))
        .limit(limit.clamp(1, 200));
    let events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Std).await?;
    Ok(resolve_records_from_events(&events))
}

/// Fetch open kind-31872 attestation requests (optionally filtered by requested attestor `#p`).
pub async fn fetch_attestation_requests(
    target_attestor_hex: Option<&str>,
    limit: usize,
) -> Result<Vec<AttestationRequestRecord>, String> {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_ATTESTATION_REQUEST))
        .limit(limit.clamp(1, 200));
    if let Some(hex) = target_attestor_hex {
        let pk = PublicKey::parse(hex).map_err(|e| format!("Invalid attestor pubkey: {e}"))?;
        filter = filter.pubkey(pk);
    }
    let events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Std).await?;
    // Deduplicate addressable requests by `(pubkey, d_tag)` keeping newest (NIP-01).
    let mut newest: HashMap<(String, String), Event> = HashMap::new();
    for ev in events {
        if ev.kind.as_u16() != KIND_ATTESTATION_REQUEST {
            continue;
        }
        let d_tag = ev.tags.identifier().unwrap_or_default().to_string();
        let key = (ev.pubkey.to_hex(), d_tag);
        let replace = newest.get(&key).is_none_or(|cur| {
            ev.created_at > cur.created_at
                || (ev.created_at == cur.created_at && ev.id < cur.id)
        });
        if replace {
            newest.insert(key, ev);
        }
    }
    let mut records: Vec<AttestationRequestRecord> = newest
        .into_values()
        .filter_map(|ev| {
            let parsed = attestations::parse_attestation_request(&ev)?;
            Some(AttestationRequestRecord { parsed, event: ev })
        })
        .collect();
    records.sort_compact_by(|a, b| {
        b.parsed
            .created_at
            .cmp(&a.parsed.created_at)
            .then_with(|| a.parsed.event_id.cmp(&b.parsed.event_id))
    });
    Ok(records)
}

/// Fetch an attestation-family event by `naddr1...` (or `nevent1...` / hex id),
/// consulting relay hints, `wss://relay.attestr.xyz`, and user READ relays.
pub async fn fetch_attestation_event_by_naddr(input: &str) -> Result<Option<Event>, String> {
    let trimmed = input
        .trim()
        .strip_prefix("nostr:")
        .or_else(|| input.trim().strip_prefix("NOSTR:"))
        .unwrap_or(input.trim());
    if let Ok(nip19) = Nip19::from_bech32(trimmed) {
        match nip19 {
            Nip19::Coordinate(coord) => {
                let mut filter = Filter::new()
                    .kind(coord.coordinate.kind)
                    .author(coord.coordinate.public_key)
                    .limit(10);
                if !coord.coordinate.identifier.is_empty() {
                    filter = filter.identifier(coord.coordinate.identifier.clone());
                }
                let hints: Vec<String> = coord.relays.iter().map(|r| r.to_string()).collect();
                let events =
                    fetch_from_attestation_and_read_relays(vec![filter], &hints, FetchProfile::Std)
                        .await?;
                return Ok(events
                    .into_iter()
                    .filter(|ev| {
                        ev.kind == coord.coordinate.kind
                            && ev.pubkey == coord.coordinate.public_key
                            && ev.tags.identifier().unwrap_or_default()
                                == coord.coordinate.identifier
                    })
                    .max_by(|a, b| {
                        a.created_at
                            .cmp(&b.created_at)
                            .then_with(|| b.id.cmp(&a.id))
                    }));
            }
            Nip19::Event(ne) => {
                let filter = Filter::new().id(ne.event_id).limit(1);
                let hints: Vec<String> = ne.relays.iter().map(|r| r.to_string()).collect();
                let events =
                    fetch_from_attestation_and_read_relays(vec![filter], &hints, FetchProfile::Std)
                        .await?;
                if let Some(ev) = events.into_iter().next() {
                    return Ok(Some(resolve_latest_addressable_attestation(ev, &hints).await));
                }
                return Ok(None);
            }
            Nip19::EventId(eid) => {
                let filter = Filter::new().id(eid).limit(1);
                let events =
                    fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Std)
                        .await?;
                if let Some(ev) = events.into_iter().next() {
                    return Ok(Some(resolve_latest_addressable_attestation(ev, &[]).await));
                }
                return Ok(None);
            }
            _ => {}
        }
    }
    if let Ok(eid) = nostr::event::EventId::from_hex(trimmed) {
        let filter = Filter::new().id(eid).limit(1);
        let events =
            fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Std).await?;
        if let Some(ev) = events.into_iter().next() {
            return Ok(Some(resolve_latest_addressable_attestation(ev, &[]).await));
        }
        return Ok(None);
    }
    Ok(None)
}

/// If `ev` is an addressable kind-`31871` attestation fetched by historical event ID
/// (`nevent`/`note`/hex), re-query `(31871, ev.pubkey, d_tag)` so a newer revocation
/// or status update supersedes the stale snapshot.
async fn resolve_latest_addressable_attestation(ev: Event, hints: &[String]) -> Event {
    if ev.kind.as_u16() != KIND_ATTESTATION {
        return ev;
    }
    let Some(d_tag) = ev.tags.identifier() else {
        return ev;
    };
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_ATTESTATION))
        .author(ev.pubkey)
        .limit(5);
    if !d_tag.is_empty() {
        filter = filter.identifier(d_tag.clone());
    }
    let Ok(events) =
        fetch_from_attestation_and_read_relays(vec![filter], hints, FetchProfile::Std).await
    else {
        return ev;
    };
    let mut best = ev;
    for candidate in events {
        if candidate.kind.as_u16() == KIND_ATTESTATION
            && candidate.pubkey == best.pubkey
            && candidate.tags.identifier().unwrap_or_default() == d_tag
            && (candidate.created_at, std::cmp::Reverse(candidate.id))
                > (best.created_at, std::cmp::Reverse(best.id))
        {
            best = candidate;
        }
    }
    best
}

/// Fetch NIP-03 kind-`1040` OpenTimestamps anchor events targeting `event_id_hex`.
pub async fn fetch_ots_anchors(event_id_hex: &str) -> Result<Vec<Event>, String> {
    let eid = nostr::event::EventId::from_hex(event_id_hex)
        .map_err(|e| format!("Invalid event id: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_OTS_ATTESTATION))
        .event(eid)
        .limit(20);
    let events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Fast).await?;
    Ok(events
        .into_iter()
        .filter(|e| attestations::is_ots_anchor_for(e, event_id_hex))
        .collect())
}

/// Fetch the target assertion event referenced by `AssertionRef` (best-effort across
/// local DB, `wss://relay.attestr.xyz`, and user READ relays).
pub async fn fetch_target_assertion_event(target: &AssertionRef) -> Result<Option<Event>, String> {
    match target {
        AssertionRef::EventId(hex) => {
            if let Ok(Some(ev)) = nostr_client::fetch_event_by_id(hex, FetchProfile::Ui).await {
                return Ok(Some(ev.event));
            }
            let Ok(eid) = nostr::event::EventId::from_hex(hex) else {
                return Ok(None);
            };
            let events = fetch_from_attestation_and_read_relays(
                vec![Filter::new().id(eid).limit(1)],
                &[],
                FetchProfile::Ui,
            )
            .await?;
            Ok(events.into_iter().next())
        }
        AssertionRef::Address(coord_str) => {
            let Some((kind, pk_hex, d_tag)) = target.parse_address() else {
                return Ok(None);
            };
            let Ok(pk) = PublicKey::parse(&pk_hex) else {
                return Ok(None);
            };
            let mut filter = Filter::new().kind(Kind::Custom(kind)).author(pk).limit(5);
            if !d_tag.is_empty() {
                filter = filter.identifier(d_tag.clone());
            }
            let events =
                fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Ui).await?;
            let exact = events
                .into_iter()
                .filter(|ev| {
                    let ev_d = ev.tags.identifier().unwrap_or_default();
                    let expected = format!("{}:{}:{}", ev.kind.as_u16(), ev.pubkey.to_hex(), ev_d);
                    expected == *coord_str
                })
                .max_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| b.id.cmp(&a.id))
                });
            Ok(exact)
        }
    }
}

/// Fetch `subject_pubkey_hex`'s newest NIP-85 kind-`10040` Trusted Providers event.
pub async fn fetch_user_kind_10040(subject_pubkey_hex: &str) -> Result<Option<Event>, String> {
    fetch_user_kind_10040_inner(subject_pubkey_hex, false).await
}

async fn fetch_user_kind_10040_strict(subject_pubkey_hex: &str) -> Result<Option<Event>, String> {
    fetch_user_kind_10040_inner(subject_pubkey_hex, true).await
}

async fn fetch_user_kind_10040_inner(
    subject_pubkey_hex: &str,
    strict_network: bool,
) -> Result<Option<Event>, String> {
    let pk = PublicKey::parse(subject_pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_TRUSTED_PROVIDERS))
        .limit(5);
    let events = if strict_network {
        fetch_from_attestation_and_read_relays_strict(vec![filter], &[], FetchProfile::Fast).await?
    } else {
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Fast).await?
    };
    Ok(events
        .into_iter()
        .filter(|e| e.pubkey == pk && e.kind.as_u16() == KIND_TRUSTED_PROVIDERS)
        .max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| b.id.cmp(&a.id))
        }))
}

/// Pure resolution of provider-published Trusted Lists (`30392..=30395`) for a
/// single delegated provider and subject: subject-specific (`t=subject:<subject>`)
/// overrides global (`subject_pubkey == None`) lists.
fn resolve_provider_lists_for_subject(
    provider_events: &[Event],
    provider_hex: &str,
    list_kind: u16,
    subject_hex: &str,
    assertion_kind: u16,
) -> Vec<String> {
    let subject_lower = subject_hex.to_ascii_lowercase();
    let mut subject_lists: Vec<ParsedTrustedAttestors> = Vec::new();
    let mut global_lists: Vec<ParsedTrustedAttestors> = Vec::new();

    for ev in provider_events {
        if ev.pubkey.to_hex() != provider_hex || ev.kind.as_u16() != list_kind {
            continue;
        }
        let Some(parsed) = attestations::parse_trusted_attestors(ev) else {
            continue;
        };
        if !parsed.kinds.contains(&assertion_kind) {
            continue;
        }
        if let Some(ref subj) = parsed.subject_pubkey {
            if subj == &subject_lower {
                subject_lists.push(parsed);
            }
        } else {
            global_lists.push(parsed);
        }
    }

    let pick_newest = |lists: Vec<ParsedTrustedAttestors>| -> Option<ParsedTrustedAttestors> {
        lists.into_iter().max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| b.event_id.cmp(&a.event_id))
        })
    };

    if let Some(best_subj) = pick_newest(subject_lists) {
        return best_subj.attestors;
    }
    if let Some(best_global) = pick_newest(global_lists) {
        return best_global.attestors;
    }
    Vec::new()
}

/// Security-enforced resolution of Trusted Attestors for `subject_pubkey_hex` and
/// `assertion_kind`.
///
/// Combines:
/// 1. Direct policy lists authored strictly by `subject_pubkey_hex` (`30392..=30395`
///    `t=trusted-attestors`, legacy `31874`, plus non-self direct recommendations
///    in `30392` `t=trusted-attestor` / legacy `31873`).
/// 2. Delegated Trusted Lists providers declared in `subject_pubkey_hex`'s newest
///    kind-`10040` event (public tags + optional NIP-44 private rows when signed in
///    as `subject_pubkey_hex` with an attached signer), strictly filtered by
///    `authors: delegated_providers`, applying subject-specific override over global lists.
pub async fn resolve_trusted_attestors(
    subject_pubkey_hex: &str,
    assertion_kind: u16,
) -> Result<Vec<TrustedAttestorTrustReason>, String> {
    let subject_pk =
        PublicKey::parse(subject_pubkey_hex).map_err(|e| format!("Invalid subject pubkey: {e}"))?;
    let subject_lower = subject_pk.to_hex();
    let now = crate::platform::timestamp::now_secs();

    if let Some((cached_at, entries)) = TRUSTED_ATTESTORS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(subject_lower.clone(), assertion_kind))
        .cloned()
        && now.saturating_sub(cached_at) < TRUST_CACHE_TTL_SECS
    {
        return Ok(entries);
    }

    // 1. Fetch subject's direct policy lists + kind-10040 delegations in one merged round-trip.
    let direct_kinds: Vec<Kind> = (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX)
        .chain([
            KIND_TRUSTED_ATTESTORS_LEGACY,
            KIND_ATTESTOR_RECOMMENDATION,
            KIND_TRUSTED_PROVIDERS,
        ])
        .map(Kind::Custom)
        .collect();
    let direct_filter = Filter::new()
        .author(subject_pk)
        .kinds(direct_kinds)
        .limit(200);
    let subject_events =
        fetch_from_attestation_and_read_relays(vec![direct_filter], &[], FetchProfile::Ui).await?;

    // Partition strictly by `ev.pubkey == subject_pk`.
    let mut direct_tl_events = Vec::new();
    let mut direct_legacy_events = Vec::new();
    let mut kind_10040_events = Vec::new();
    for ev in subject_events {
        if ev.pubkey != subject_pk {
            continue;
        }
        match ev.kind.as_u16() {
            k if (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&k) => {
                direct_tl_events.push(ev);
            }
            KIND_TRUSTED_ATTESTORS_LEGACY | KIND_ATTESTOR_RECOMMENDATION => {
                direct_legacy_events.push(ev);
            }
            KIND_TRUSTED_PROVIDERS => kind_10040_events.push(ev),
            _ => {}
        }
    }

    let mut trust_map: HashMap<String, TrustedAttestorTrustReason> = HashMap::new();

    // Direct list (`30392..=30395` `t=trusted-attestors` + legacy `31874`).
    // Exclude customer-specific lists (`t=subject:<other>`) so a provider's
    // per-customer lists never leak into the provider's own direct trust policy,
    // while preserving global (`None`) and self-targeted (`Some(subject_lower)`) lists.
    let parsed_tl_lists: Vec<ParsedTrustedAttestors> = direct_tl_events
        .iter()
        .filter_map(attestations::parse_trusted_attestors)
        .filter(|p| {
            p.subject_pubkey.is_none()
                || p.subject_pubkey.as_deref() == Some(subject_lower.as_str())
        })
        .collect();
    let parsed_legacy_lists: Vec<ParsedTrustedAttestors> = direct_legacy_events
        .iter()
        .filter_map(attestations::parse_trusted_attestors)
        .filter(|p| {
            p.subject_pubkey.is_none()
                || p.subject_pubkey.as_deref() == Some(subject_lower.as_str())
        })
        .collect();
    for direct_list in attestations::merge_trusted_attestors(&parsed_tl_lists, &parsed_legacy_lists) {
        if !direct_list.kinds.contains(&assertion_kind) {
            continue;
        }
        for pk in direct_list.attestors {
            trust_map
                .entry(pk.clone())
                .or_insert_with(|| TrustedAttestorTrustReason {
                    attestor_pubkey: pk,
                    via_direct_list: true,
                    provider_pubkeys: Vec::new(),
                })
                .via_direct_list = true;
        }
    }
    // Direct non-self recommendations authored by subject (`30392` `t=trusted-attestor` + legacy `31873`).
    let parsed_tl_edges: Vec<attestations::ParsedTrustedAttestor> = direct_tl_events
        .iter()
        .filter_map(attestations::parse_trusted_attestor)
        .collect();
    let parsed_legacy_edges: Vec<attestations::ParsedTrustedAttestor> = direct_legacy_events
        .iter()
        .filter_map(attestations::parse_trusted_attestor)
        .collect();
    let direct_edges =
        attestations::merge_trusted_attestor_edges(&parsed_tl_edges, &parsed_legacy_edges);
    for edge in direct_edges {
        if edge.is_self_declaration {
            continue;
        }
        if edge.kinds.contains(&assertion_kind) {
            trust_map
                .entry(edge.target_pubkey.clone())
                .or_insert_with(|| TrustedAttestorTrustReason {
                    attestor_pubkey: edge.target_pubkey,
                    via_direct_list: true,
                    provider_pubkeys: Vec::new(),
                })
                .via_direct_list = true;
        }
    }

    // 2. Delegated providers from newest kind-10040 (public tags + optional private NIP-44 tags).
    if let Some(latest_10040) = kind_10040_events.into_iter().max_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| b.id.cmp(&a.id))
    }) {
        let mut delegations = nip85::parse_trusted_list_delegations(latest_10040.tags.as_slice());
        // Optional NIP-44 private delegations only for the signed-in user when a signer is attached.
        if !latest_10040.content.trim().is_empty()
            && auth_store::get_pubkey()
                .as_deref()
                .is_some_and(|me| me.eq_ignore_ascii_case(&subject_lower))
            && let Some(active_signer) = signer::CURRENT_SIGNER.peek().clone()
        {
            match active_signer
                .as_nostr_signer()
                .nip44_decrypt(&subject_pk, &latest_10040.content)
                .await
            {
                Ok(plaintext) => {
                    let private_tags = nip85::parse_private_kind_10040_tags(&plaintext);
                    delegations.extend(nip85::parse_trusted_list_delegations(&private_tags));
                }
                Err(e) => {
                    log::debug!("Skipping encrypted kind-10040 content (could not decrypt): {e}");
                }
            }
        }

        let applicable: Vec<nip85::TrustedListDelegation> = delegations
            .into_iter()
            .filter(|d| d.assertion_kind.is_none() || d.assertion_kind == Some(assertion_kind))
            .collect();

        let mut provider_pks: Vec<PublicKey> = Vec::new();
        let mut seen_providers: HashSet<String> = HashSet::new();
        let mut hint_relays: Vec<String> = Vec::new();
        for d in &applicable {
            if seen_providers.insert(d.provider_pubkey.clone())
                && let Ok(pk) = PublicKey::parse(&d.provider_pubkey)
            {
                provider_pks.push(pk);
            }
            if let Some(ref hint) = d.relay_hint
                && !hint.is_empty()
            {
                hint_relays.push(hint.clone());
            }
        }

        if !provider_pks.is_empty() {
            // Query personalized (`t=subject:<subject>`) and global-kind (`t=k:<kind>`)
            // in two separate filters so a provider serving thousands of customers
            // never evicts this user's personalized list behind a global limit.
            let personalized_filter = Filter::new()
                .authors(provider_pks.clone())
                .kinds((KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).map(Kind::Custom))
                .custom_tag(
                    SingleLetterTag::LOWERCASE_T,
                    format!("subject:{subject_lower}"),
                )
                .limit(50);
            let global_kind_filter = Filter::new()
                .authors(provider_pks)
                .kinds((KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).map(Kind::Custom))
                .custom_tag(
                    SingleLetterTag::LOWERCASE_T,
                    format!("k:{assertion_kind}"),
                )
                .limit(200);
            let provider_events = fetch_from_attestation_and_read_relays(
                vec![personalized_filter, global_kind_filter],
                &hint_relays,
                FetchProfile::Ui,
            )
            .await
            .unwrap_or_default();

            for d in &applicable {
                let attestors = resolve_provider_lists_for_subject(
                    &provider_events,
                    &d.provider_pubkey,
                    d.list_kind,
                    &subject_lower,
                    assertion_kind,
                );
                for att_pk in attestors {
                    let entry =
                        trust_map
                            .entry(att_pk.clone())
                            .or_insert_with(|| TrustedAttestorTrustReason {
                                attestor_pubkey: att_pk,
                                via_direct_list: false,
                                provider_pubkeys: Vec::new(),
                            });
                    if !entry.provider_pubkeys.contains(&d.provider_pubkey) {
                        entry.provider_pubkeys.push(d.provider_pubkey.clone());
                    }
                }
            }
        }
    }

    let mut result: Vec<TrustedAttestorTrustReason> = trust_map.into_values().collect();
    result.sort_compact_by(|a, b| {
        b.via_direct_list
            .cmp(&a.via_direct_list)
            .then_with(|| b.provider_pubkeys.len().cmp(&a.provider_pubkeys.len()))
            .then_with(|| a.attestor_pubkey.cmp(&b.attestor_pubkey))
    });

    TRUSTED_ATTESTORS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put((subject_lower, assertion_kind), (now, result.clone()));
    Ok(result)
}

/// Fetch declared attestor proficiency kinds for `pubkey_hex` (dual-read `30392`
/// self-declarations + legacy `11871`, strictly `authors: [pubkey]`).
pub async fn fetch_proficiencies_for_pubkey(pubkey_hex: &str) -> Result<Vec<u16>, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let hex_lower = pk.to_hex();
    let now = crate::platform::timestamp::now_secs();

    if let Some((cached_at, kinds)) = PROFICIENCY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&hex_lower)
        .cloned()
        && now.saturating_sub(cached_at) < TRUST_CACHE_TTL_SECS
    {
        return Ok(kinds);
    }

    let filter = Filter::new()
        .author(pk)
        .kinds([
            Kind::Custom(KIND_TRUSTED_LIST_MIN),
            Kind::Custom(KIND_ATTESTOR_PROFICIENCY),
        ])
        .limit(50);
    let events =
        fetch_from_attestation_and_read_relays(vec![filter], &[], FetchProfile::Fast).await?;

    let mut tl_events = Vec::new();
    let mut legacy_events = Vec::new();
    for ev in events {
        if ev.pubkey != pk {
            continue;
        }
        match ev.kind.as_u16() {
            KIND_TRUSTED_LIST_MIN => tl_events.push(ev),
            KIND_ATTESTOR_PROFICIENCY => legacy_events.push(ev),
            _ => {}
        }
    }
    let parsed_tl: Vec<attestations::ParsedTrustedAttestor> = tl_events
        .iter()
        .filter_map(attestations::parse_trusted_attestor)
        .collect();
    let parsed_legacy: Vec<attestations::ParsedTrustedAttestor> = legacy_events
        .iter()
        .filter_map(attestations::parse_trusted_attestor)
        .collect();
    let edges = attestations::merge_trusted_attestor_edges(&parsed_tl, &parsed_legacy);
    let mut kinds: Vec<u16> = edges
        .into_iter()
        .filter(|e| e.is_self_declaration)
        .flat_map(|e| e.kinds)
        .collect();
    kinds.sort_unstable();
    kinds.dedup();

    PROFICIENCY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(hex_lower, (now, kinds.clone()));
    Ok(kinds)
}

/// Publish (or update) a kind-`31871` Attestation event to user write relays +
/// `wss://relay.attestr.xyz`, updating [`ATTESTATIONS_BY_TARGET`] immediately.
#[allow(clippy::too_many_arguments)]
pub async fn publish_attestation(
    d_tag: &str,
    assertion_ref: &AssertionRef,
    assertion_relay_hint: Option<&str>,
    status: AttestationStatus,
    valid_from: Option<u64>,
    valid_to: Option<u64>,
    nip40_expiration: Option<u64>,
    request_ref: Option<&str>,
    reasoning: &str,
) -> Result<Event, String> {
    let builder = attestations::build_attestation_builder(
        d_tag,
        assertion_ref,
        assertion_relay_hint,
        status,
        valid_from,
        valid_to,
        nip40_expiration,
        request_ref,
        reasoning,
    );
    let event = publish_attestation_builder(builder, "Attestation").await?;
    let _ = merge_and_store_target(&assertion_ref.canonical_key(), std::slice::from_ref(&event));
    Ok(event)
}

/// Revoke an existing kind-`31871` attestation by publishing a replacement with
/// the same `d` tag, preserved `e`/`a` reference, and `s=revoked`.
pub async fn revoke_attestation(
    existing: &ParsedAttestation,
    reason: &str,
) -> Result<Event, String> {
    let my_pk = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in required to revoke an attestation".to_string())?;
    if !my_pk.eq_ignore_ascii_case(&existing.attestor_pubkey) {
        return Err("You can only revoke your own attestations".to_string());
    }
    let target = existing
        .assertion_ref
        .as_ref()
        .ok_or_else(|| "Cannot revoke attestation without assertion reference".to_string())?;
    // Omit NIP-40 `expiration` on revocation so an already-expired attestation can still be
    // superseded with `s=revoked` without relays immediately dropping the revocation event.
    publish_attestation(
        &existing.d_tag,
        target,
        existing.relay_hint.as_deref(),
        AttestationStatus::Revoked,
        existing.valid_from,
        existing.valid_to,
        None,
        existing.request_ref.as_deref(),
        reason,
    )
    .await
}

/// Publish a kind-`31872` Attestation Request event.
pub async fn publish_attestation_request(
    d_tag: &str,
    assertion_ref: &AssertionRef,
    assertion_relay_hint: Option<&str>,
    requested_attestors: &[String],
    cashu_token: Option<&str>,
    instructions: &str,
) -> Result<Event, String> {
    let builder = attestations::build_attestation_request_builder(
        d_tag,
        assertion_ref,
        assertion_relay_hint,
        requested_attestors,
        cashu_token,
        instructions,
    );
    publish_attestation_builder(builder, "Attestation Request").await
}

/// Dual-write an attestor recommendation (`30392` `t=trusted-attestor` + legacy `31873`),
/// preserving any previously recommended assertion kinds for `target_pubkey_hex`.
pub async fn publish_attestor_recommendation(
    target_pubkey_hex: &str,
    assertion_kind: u16,
    reason: &str,
) -> Result<Event, String> {
    let session_gen = auth_store::session_generation();
    let self_pk_hex = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in required to recommend an attestor".to_string())?;
    let self_pk =
        PublicKey::parse(&self_pk_hex).map_err(|e| format!("Invalid signer pubkey: {e}"))?;
    let target_pk = PublicKey::parse(target_pubkey_hex.trim())
        .map_err(|e| format!("Invalid target pubkey: {e}"))?;
    let target_lower = target_pk.to_hex();

    // Fail-closed read-modify-write: load existing recommendations for this
    // target so adding a new kind never clobbers previously recommended kinds.
    let existing_filters = vec![
        Filter::new()
            .author(self_pk)
            .kind(Kind::Custom(KIND_TRUSTED_LIST_MIN))
            .identifier(format!("trusted-attestor:{target_lower}"))
            .limit(5),
        Filter::new()
            .author(self_pk)
            .kind(Kind::Custom(KIND_ATTESTOR_RECOMMENDATION))
            .identifier(&target_lower)
            .limit(5),
    ];
    let existing_events = fetch_from_attestation_and_read_relays_strict(
        existing_filters,
        &[],
        FetchProfile::Fast,
    )
    .await?;

    let mut parsed_tl_edges = Vec::new();
    let mut parsed_legacy_edges = Vec::new();
    for ev in &existing_events {
        if ev.pubkey != self_pk {
            continue;
        }
        let Some(edge) = attestations::parse_trusted_attestor(ev) else {
            continue;
        };
        if edge.is_self_declaration || edge.target_pubkey != target_lower {
            continue;
        }
        let k = ev.kind.as_u16();
        if (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&k) {
            parsed_tl_edges.push(edge);
        } else if k == KIND_ATTESTOR_RECOMMENDATION {
            parsed_legacy_edges.push(edge);
        }
    }
    let mut merged_kinds: Vec<u16> = vec![assertion_kind];
    for edge in attestations::merge_trusted_attestor_edges(&parsed_tl_edges, &parsed_legacy_edges) {
        if edge.target_pubkey == target_lower {
            for k in edge.kinds {
                if !merged_kinds.contains(&k) {
                    merged_kinds.push(k);
                }
            }
        }
    }
    merged_kinds.sort_unstable();
    merged_kinds.dedup();

    if !auth_store::session_current(session_gen) {
        return Err("Session changed while publishing attestor recommendation".to_string());
    }

    let (tl_builder, legacy_builder) = attestations::build_dual_write_recommendation_builders(
        &target_lower,
        &merged_kinds,
        reason,
    )?;
    let primary = publish_attestation_builder(tl_builder, "Trusted Attestor").await?;
    if let Err(e) = publish_attestation_builder(legacy_builder, "Attestor Recommendation").await {
        log::warn!("Legacy kind-31873 companion publish failed (primary 30392 succeeded): {e}");
    }
    invalidate_trusted_attestors_cache(auth_store::get_pubkey().as_deref());
    Ok(primary)
}

/// Dual-write the signed-in user's attestor proficiency declaration
/// (`30392` self-claim + legacy `11871`).
pub async fn publish_proficiency_declaration(
    assertion_kinds: &[u16],
    statement: &str,
) -> Result<Event, String> {
    let self_pk = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in required to declare attestor proficiency".to_string())?;
    let (tl_builder, legacy_builder) =
        attestations::build_dual_write_proficiency_builders(&self_pk, assertion_kinds, statement)?;
    let primary = publish_attestation_builder(tl_builder, "Attestor Proficiency").await?;
    if let Err(e) = publish_attestation_builder(legacy_builder, "Legacy Proficiency").await {
        log::warn!("Legacy kind-11871 companion publish failed (primary 30392 succeeded): {e}");
    }
    PROFICIENCY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&self_pk.to_ascii_lowercase());
    Ok(primary)
}

/// Publish the user's direct kind-`30392` `trusted-attestors:<kind>` policy list,
/// and remove `assertion_kind` from any direct singular recommendations (`30392`
/// `t=trusted-attestor` / legacy `31873`) for attestors that were untrusted.
pub async fn publish_trusted_attestors_list(
    assertion_kind: u16,
    attestor_pubkeys: &[String],
) -> Result<Event, String> {
    let builder = attestations::build_trusted_attestors_builder(assertion_kind, attestor_pubkeys);
    let event = publish_attestation_builder(builder, "Trusted Attestors").await?;

    // Also clear `assertion_kind` from any direct singular recommendations for attestors
    // no longer in `attestor_pubkeys`, so `resolve_trusted_attestors` does not resurrect them.
    if let Some(self_pk_hex) = auth_store::get_pubkey()
        && let Ok(self_pk) = PublicKey::parse(&self_pk_hex)
    {
        let keep_set: HashSet<String> = attestor_pubkeys
            .iter()
            .filter_map(|p| PublicKey::parse(p.trim()).ok().map(|pk| pk.to_hex()))
            .collect();
        let filters = vec![
            Filter::new()
                .author(self_pk)
                .kinds((KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).map(Kind::Custom))
                .custom_tag(SingleLetterTag::LOWERCASE_T, "trusted-attestor")
                .limit(100),
            Filter::new()
                .author(self_pk)
                .kind(Kind::Custom(KIND_ATTESTOR_RECOMMENDATION))
                .limit(100),
        ];
        if let Ok(events) =
            fetch_from_attestation_and_read_relays(filters, &[], FetchProfile::Fast).await
        {
            let mut tl_edges = Vec::new();
            let mut legacy_edges = Vec::new();
            for ev in &events {
                if ev.pubkey != self_pk {
                    continue;
                }
                let Some(edge) = attestations::parse_trusted_attestor(ev) else {
                    continue;
                };
                if edge.is_self_declaration {
                    continue;
                }
                let k = ev.kind.as_u16();
                if (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&k) {
                    tl_edges.push(edge);
                } else if k == KIND_ATTESTOR_RECOMMENDATION {
                    legacy_edges.push(edge);
                }
            }
            for edge in attestations::merge_trusted_attestor_edges(&tl_edges, &legacy_edges) {
                if edge.kinds.contains(&assertion_kind) && !keep_set.contains(&edge.target_pubkey) {
                    let remaining: Vec<u16> = edge
                        .kinds
                        .into_iter()
                        .filter(|&k| k != assertion_kind)
                        .collect();
                    if let Ok((tl_b, leg_b)) = attestations::build_dual_write_recommendation_builders(
                        &edge.target_pubkey,
                        &remaining,
                        &edge.content,
                    ) {
                        if let Err(e) = publish_attestation_builder(tl_b, "Trusted Attestor").await {
                            log::warn!("Failed to revoke 30392 recommendation for {}: {e}", edge.target_pubkey);
                        }
                        if let Err(e) =
                            publish_attestation_builder(leg_b, "Attestor Recommendation").await
                        {
                            log::warn!("Failed to revoke 31873 recommendation for {}: {e}", edge.target_pubkey);
                        }
                    }
                }
            }
        }
    }

    invalidate_trusted_attestors_cache(auth_store::get_pubkey().as_deref());
    Ok(event)
}

/// Losslessly add or remove a Trusted Lists service provider delegation row
/// (`30392:k:<kind>` or bare `30392`) in the user's NIP-85 kind-`10040` event,
/// preserving all unrelated NIP-85 rows (`30382:rank`, `client`, etc.) and any
/// existing NIP-44 encrypted private `content`.
pub async fn update_trusted_list_provider_delegation(
    list_kind: u16,
    assertion_kind: Option<u16>,
    provider_pubkey_hex: &str,
    relay_hint: Option<&str>,
    add: bool,
) -> Result<Event, String> {
    let session_gen = auth_store::session_generation();
    let self_pk = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in required to update trusted provider delegations".to_string())?;
    let provider_pk = PublicKey::parse(provider_pubkey_hex.trim())
        .map_err(|e| format!("Invalid provider pubkey: {e}"))?;
    let existing = fetch_user_kind_10040_strict(&self_pk).await?;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while updating trusted providers".to_string());
    }
    let existing_tags: Vec<Tag> = existing
        .as_ref()
        .map(|ev| ev.tags.iter().cloned().collect())
        .unwrap_or_default();
    let existing_content: String = existing
        .as_ref()
        .map(|ev| ev.content.clone())
        .unwrap_or_default();

    let delegation = nip85::TrustedListDelegation {
        list_kind,
        assertion_kind,
        provider_pubkey: provider_pk.to_hex(),
        relay_hint: relay_hint.map(str::to_string),
    };
    let merged_tags = if add {
        nip85::merge_kind_10040_tags(&existing_tags, &[delegation], &[])
    } else {
        nip85::merge_kind_10040_tags(&existing_tags, &[], &[delegation])
    };

    let builder = EventBuilder::new(Kind::Custom(KIND_TRUSTED_PROVIDERS), existing_content)
        .tags(merged_tags);
    let event = publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("Trusted Providers".to_string()),
    )
    .await?;
    if let Some(client) = nostr_client::get_client() {
        let _ = client.database().save_event(&event).await;
    }
    invalidate_trusted_attestors_cache(Some(&self_pk));
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    #[test]
    fn provider_subject_specific_list_overrides_global_list() {
        let provider = Keys::generate();
        let subject = Keys::generate();
        let global_att = Keys::generate();
        let subject_att = Keys::generate();
        let stranger = Keys::generate();

        let global_ev = EventBuilder::new(Kind::Custom(30392), "")
            .custom_created_at(Timestamp::from(200))
            .tags(vec![
                Tag::identifier("trusted-attestors:1"),
                Tag::parse(["t", "trusted-attestors"]).unwrap(),
                Tag::parse(["t", "k:1"]).unwrap(),
                Tag::parse(["p", &global_att.public_key().to_hex()]).unwrap(),
            ])
            .finalize(&provider)
            .unwrap();

        let subj_ev = EventBuilder::new(Kind::Custom(30392), "")
            .custom_created_at(Timestamp::from(150))
            .tags(vec![
                Tag::identifier(format!(
                    "trusted-attestors:{}:1",
                    subject.public_key().to_hex()
                )),
                Tag::parse(["t", "trusted-attestors"]).unwrap(),
                Tag::parse(["t", "k:1"]).unwrap(),
                Tag::parse(["t", &format!("subject:{}", subject.public_key().to_hex())]).unwrap(),
                Tag::parse(["p", &subject_att.public_key().to_hex()]).unwrap(),
            ])
            .finalize(&provider)
            .unwrap();

        // Untrusted stranger attempting to spoof the subject's policy list.
        let spoof_ev = EventBuilder::new(Kind::Custom(30392), "")
            .custom_created_at(Timestamp::from(999))
            .tags(vec![
                Tag::identifier(format!(
                    "trusted-attestors:{}:1",
                    subject.public_key().to_hex()
                )),
                Tag::parse(["t", "trusted-attestors"]).unwrap(),
                Tag::parse(["t", "k:1"]).unwrap(),
                Tag::parse(["t", &format!("subject:{}", subject.public_key().to_hex())]).unwrap(),
                Tag::parse(["p", &stranger.public_key().to_hex()]).unwrap(),
            ])
            .finalize(&stranger)
            .unwrap();

        let events = vec![global_ev, subj_ev, spoof_ev];

        // Subject gets their subject-specific list (overriding newer global list and ignoring stranger!).
        let for_subject = resolve_provider_lists_for_subject(
            &events,
            &provider.public_key().to_hex(),
            30392,
            &subject.public_key().to_hex(),
            1,
        );
        assert_eq!(for_subject, vec![subject_att.public_key().to_hex()]);

        // Another user with no subject-specific list falls back to the provider's global list.
        let other = Keys::generate();
        let for_other = resolve_provider_lists_for_subject(
            &events,
            &provider.public_key().to_hex(),
            30392,
            &other.public_key().to_hex(),
            1,
        );
        assert_eq!(for_other, vec![global_att.public_key().to_hex()]);
    }

    #[test]
    fn tagless_revocation_supersedes_valid_and_survives_subsequent_merges() {
        let attestor = Keys::generate();
        let target_id = nostr::event::EventId::from_slice(&[0x42; 32]).unwrap();
        let target_ref = AssertionRef::EventId(target_id.to_hex());
        let target_key = target_ref.canonical_key();

        let valid_ev = EventBuilder::new(Kind::Custom(KIND_ATTESTATION), "verified")
            .custom_created_at(Timestamp::from(100))
            .tags(vec![
                Tag::identifier("att-slot-1"),
                Tag::event(target_id),
                Tag::parse(["s", "valid"]).unwrap(),
            ])
            .finalize(&attestor)
            .unwrap();

        // Spec-compliant tagless revocation (same author + d_tag, NO `e`/`a` tag).
        let revoked_ev = EventBuilder::new(Kind::Custom(KIND_ATTESTATION), "retracted")
            .custom_created_at(Timestamp::from(200))
            .tags(vec![
                Tag::identifier("att-slot-1"),
                Tag::parse(["s", "revoked"]).unwrap(),
            ])
            .finalize(&attestor)
            .unwrap();

        // Follow-up slot filter builder emits a tagless (author, #d) filter with non-zero limit.
        let mut slots = HashSet::new();
        slots.insert((attestor.public_key(), "att-slot-1".to_string()));
        let filters = build_replacement_filters_for_slots(&slots);
        assert_eq!(filters.len(), 1);
        assert!(filters[0].limit.unwrap_or(0) > 0);
        assert!(filters[0].authors.as_ref().is_some_and(|a| a.contains(&attestor.public_key())));

        // Merging both events flips the attestation to Revoked on the target.
        let merged = merge_and_store_target(&target_key, &[valid_ev, revoked_ev.clone()]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].parsed.status, Some(AttestationStatus::Revoked));
        assert_eq!(merged[0].parsed.assertion_ref, Some(target_ref.clone()));

        // A later merge when only the tagless revocation remains keeps Revoked intact.
        let after_second_merge = merge_and_store_target(&target_key, &[revoked_ev]);
        assert_eq!(after_second_merge.len(), 1);
        assert_eq!(
            after_second_merge[0].parsed.status,
            Some(AttestationStatus::Revoked)
        );
        assert_eq!(after_second_merge[0].parsed.assertion_ref, Some(target_ref));
    }
}
