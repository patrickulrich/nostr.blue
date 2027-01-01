use nostrblue_protocol::CompactSortExt;
use super::super::*;
use super::attribution::{
    apply_count_for_reference, attribute_referenced_events, BchTipAccumulator,
    Bolt12ZapAccumulator, OnchainZapAccumulator, ScrupleTipAccumulator,
};
use super::fetch::resolve_anchor_recipients;
use crate::stores::nostr_client::get_client;
use crate::stores::signer::SIGNER_INFO;
use dioxus::prelude::ReadableExt;
use nostr::prelude::{Event, EventId, Filter, Kind, SingleLetterTag};
use std::collections::{HashMap, HashSet};

/// Fetch interaction counts for a time range (useful for trending/popular feeds)
///
/// Get interaction counts from the local database only (zero relay round-trips).
///
/// This provides instant counts by querying the nostr-sdk's local database.
/// Useful as a first-pass fast path before the full relay fetch resolves user-state.
///
/// The counts may be incomplete if the local DB hasn't seen all interactions.
/// Callers should overwrite with full relay-fetched counts when they arrive.
///
/// # Delivery-time ownership (why there is no `until` bound)
///
/// These counts are intentionally NOT bounded by a `since`/`until`
/// partition. Ownership is by DELIVERY time, and disjointness is enforced
/// by this codebase's own guards — NOT by the SDK:
///
/// * The SDK's relay handler only emits `ClientNotification::Event` from
///   the `NotExistent -> save` branch — it consults `check_id` first and
///   the `Saved` branch sends no notification (nostr-sdk
///   `relay/inner.rs`). BUT a save race between two relays can still
///   notify twice for one event: `SaveEventStatus::Rejected(Duplicate)`
///   also sends the notification (`relay/inner.rs`). The stream loop
///   dedups by event id at the consumer (`streaming.rs`'s
///   `seen_event_ids`) to close exactly that hole — do not remove it on
///   the assumption of SDK-level disjointness.
/// * This query therefore owns "everything the client has already
///   received, whenever created", while each live stream owns "everything
///   newly delivered after it subscribes". An interaction already
///   delivered by another subscription (e.g. the home feed's live stream)
///   is in the shared DB here and, outside the Duplicate race above, is
///   never re-notified — so the paint, not the stream, is the only place
///   it can be counted.
/// * The stream-vs-backfill `since`/`until` partition (see the note
///   viewer) governs the relay-side recount legs, and `merge_max` on
///   overlapping paints plus the delta ledger keep the two sides from
///   double-counting on the signal map.
pub async fn fetch_local_db_counts(
    event_ids: &[EventId],
) -> HashMap<String, InteractionCounts> {
    /// One bounded query per dimension (was 4 `db.count` calls per event).
    /// `db.count` matched `#e` any-tag and counted mention-marked quotes as
    /// replies — the attribution here is marker-aware and matches the batch
    /// backfill exactly, so local paint and backfill can't disagree.
    const LOCAL_COUNT_QUERY_LIMIT: usize = 500;

    let mut result: HashMap<String, InteractionCounts> = event_ids
        .iter()
        .map(|id| (id.to_hex(), InteractionCounts::default()))
        .collect();
    if event_ids.is_empty() {
        return result;
    }
    let client = match get_client() {
        Some(c) => c,
        None => return result,
    };
    let db = client.database();
    let requested_ids: HashSet<String> = event_ids.iter().map(|id| id.to_hex()).collect();

    let interaction_filter = Filter::new()
        .kinds(vec![
            Kind::TextNote,
            Kind::Comment,
            Kind::Reaction,
            Kind::Repost,
            Kind::GenericRepost,
            Kind::ZapReceipt,
            Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
            Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
            Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP),
            Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
            Kind::Custom(1010),
        ])
        .events(event_ids.to_vec())
        .limit(LOCAL_COUNT_QUERY_LIMIT);
    let quote_filter = Filter::new()
        .kinds(vec![Kind::TextNote, Kind::Comment])
        .custom_tags(
            SingleLetterTag::from_char('q').expect("valid single-letter tag"),
            event_ids.iter().map(|id| id.to_hex()),
        )
        .limit(LOCAL_COUNT_QUERY_LIMIT);
    let (interactions, quotes, anchor_recipients) = tokio::join!(
        db.query(interaction_filter),
        db.query(quote_filter),
        resolve_anchor_recipients(&client, event_ids),
    );
    let events: Vec<Event> = interactions
        .map(|e| e.into_iter().collect())
        .unwrap_or_default();
    let quote_events: Vec<Event> = quotes
        .map(|e| e.into_iter().collect())
        .unwrap_or_default();
    let allowed_recipients_union: HashSet<nostr::key::PublicKey> = anchor_recipients
        .values()
        .flat_map(|pks| pks.iter().copied())
        .collect();
    prime_zap_recipient_keys_filtered(&events, Some(&allowed_recipients_union)).await;

    let edit_events: Vec<Event> = events
        .iter()
        .filter(|e| e.kind.as_u16() == 1010)
        .cloned()
        .collect();
    if !edit_events.is_empty() {
        let mut event_map_for_edits: HashMap<String, Event> = HashMap::new();
        for id in event_ids {
            if let Ok(Some(event)) = db.event_by_id(id).await {
                event_map_for_edits.insert(id.to_hex(), event);
            }
        }
        crate::stores::edit_cache::apply_edits_to_event_map(&edit_events, &event_map_for_edits);
    }

    let current_user_pk: Option<nostr::key::PublicKey> = SIGNER_INFO
        .read()
        .as_ref()
        .and_then(|info| nostr::key::PublicKey::from_hex(&info.public_key).ok());
    fold_interaction_events(
        events.into_iter().chain(quote_events),
        &requested_ids,
        &mut result,
        current_user_pk,
        &anchor_recipients,
    );
    result
}

/// Fold a chain of interaction events into a counts map, deduplicating by
/// event id first. The local-DB paint path chains two query results (the
/// `#e` interaction leg and the `#q` quote leg); an event referencing the
/// anchor via BOTH an `e` tag and a `q` tag matches both queries and must
/// only be attributed once — without the dedup it counts twice as a
/// reshare, disagreeing with the batch path's shared event set (R4
/// review).
pub(super) fn fold_interaction_events<I: IntoIterator<Item = Event>>(
    events: I,
    requested_ids: &HashSet<String>,
    result: &mut HashMap<String, InteractionCounts>,
    current_user_pk: Option<nostr::key::PublicKey>,
    anchor_recipients: &HashMap<String, Vec<nostr::key::PublicKey>>,
) {
    let mut reactions_seen: HashSet<(String, nostr::key::PublicKey)> = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();
    let mut attributed: HashSet<EventId> = HashSet::new();
    let mut ordered: Vec<Event> = events
        .into_iter()
        .filter(|e| attributed.insert(e.id))
        .collect();
    // Process newest-first so NIP-25 reaction deduplication keeps each
    // author's latest reaction per target anchor (matching `batch.rs`).
    ordered.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    for event in &ordered {
        fold_interaction_event(
            event,
            requested_ids,
            result,
            &mut reactions_seen,
            &mut scruple_tips,
            &mut bch_tips,
            &mut bolt12_zaps,
            &mut onchain_zaps,
            current_user_pk,
            anchor_recipients,
        );
    }
    scruple_tips.finalize_into(result, current_user_pk);
    bch_tips.finalize_into(result, current_user_pk);
    bolt12_zaps.finalize_into(result, current_user_pk);
    // Zero-network local DB paint: uses only cached confirmed Esplora checks when opt-in is enabled.
    let empty_preverified = HashMap::new();
    onchain_zaps.finalize_into(result, current_user_pk, &empty_preverified);
}

/// Fold one interaction event's attribution into a counts map. Extracted
/// from the local-DB paint path so the `e`+`q` dedup above is unit-testable
/// without a database. Uses the same [`attribute_referenced_events`] /
/// [`apply_count_for_reference`] pair as the batch backfill, so their
/// semantics cannot drift.
#[allow(clippy::too_many_arguments)]
pub(super) fn fold_interaction_event(
    event: &Event,
    requested_ids: &HashSet<String>,
    result: &mut HashMap<String, InteractionCounts>,
    reactions_seen: &mut HashSet<(String, nostr::key::PublicKey)>,
    scruple_tips: &mut ScrupleTipAccumulator,
    bch_tips: &mut BchTipAccumulator,
    bolt12_zaps: &mut Bolt12ZapAccumulator,
    onchain_zaps: &mut OnchainZapAccumulator,
    current_user_pk: Option<nostr::key::PublicKey>,
    anchor_recipients: &HashMap<String, Vec<nostr::key::PublicKey>>,
) {
    for referenced in attribute_referenced_events(event, requested_ids) {
        let event_key = referenced.id.to_hex();
        let allowed = anchor_recipients
            .get(&event_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let counts = result.entry(event_key.clone()).or_default();
        apply_count_for_reference(
            event,
            referenced.quote,
            counts,
            reactions_seen,
            scruple_tips,
            bch_tips,
            bolt12_zaps,
            onchain_zaps,
            &event_key,
            current_user_pk,
            allowed,
        );
    }
}

