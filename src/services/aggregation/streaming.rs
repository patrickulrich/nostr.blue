use super::*;

use crate::stores::nostr_client::get_client;
use crate::stores::notification_dispatcher::DispatcherHandle;
use crate::stores::subscription_manager::{subscribe_target_with_id, SubTarget};
use crate::stores::signer::SIGNER_INFO;
use crate::utils::format::safe_slice;
use dioxus::prelude::{ReadableExt, Signal, WritableExt};
use std::time::Duration;
use universal_time::Instant;
use nostr::prelude::SingleLetterTag;
use nostr::prelude::{
    Event, EventId, Filter, Kind, SubscriptionId, Timestamp,
};
use std::collections::{HashMap, HashSet};

/// Cancellation slot shared by every clone of an
/// [`InteractionStreamHandle`]. Holds the stream task until something
/// explicitly cancels it.
#[derive(Debug)]
struct TaskSlot(std::sync::Mutex<Option<dioxus::core::Task>>);

impl TaskSlot {
    fn new(task: dioxus::core::Task) -> Self {
        Self(std::sync::Mutex::new(Some(task)))
    }

    fn cancel(&self) {
        let mut guard = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(task) = guard.take() {
            task.cancel();
        }
    }
}

/// Subscription handle for cleanup.
///
/// The task is cancelled by [`unsubscribe`](InteractionStreamHandle::unsubscribe)
/// or when the **last** handle goes away — never by an intermediate clone
/// being dropped. The handle is routinely cloned out of the signal that
/// holds it (`peek().clone()` → spawn `unsubscribe` → `set(None)`), and with
/// a per-handle `Drop` that `set(None)` cancelled the task a tick before the
/// copy could run its relay-side unsubscribe. Clones share one
/// [`TaskSlot`]; the drop below checks whether any other handle still holds
/// it before cancelling.
#[derive(Debug)]
pub struct InteractionStreamHandle {
    pub subscription_id: SubscriptionId,
    /// Client that owns `subscription_id`, used so cleanup always sends `CLOSE`
    /// to the exact client even across rebuilds.
    client: std::sync::Arc<nostr_sdk::client::Client>,
    /// Task handle for cancellation (Dioxus pattern), shared with all clones.
    task: Option<std::rc::Rc<TaskSlot>>,
    /// Flipped to `false` once the stream task reaches its lifetime cap or exits.
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Coordinates one-shot `subscription_manager::unsubscribe` across task exit,
    /// explicit `unsubscribe()`, and last-handle `Drop`.
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Number of anchor event IDs covered by this stream.
    tracked_count: usize,
}

/// Post-partition stream-delta recorder (R4 review). Receives
/// `(anchor_hex, delta)` for every counter increment the stream applies
/// to the counts signal, so a later relay-truth batch replace can
/// re-apply post-partition increments instead of discarding them (see
/// `merge_counts_batch_into`). The implementation should validate epoch
/// freshness (e.g. the note viewer's load generation) before writing, so
/// a dying previous-epoch stream cannot poison a new partition's ledger.
///
/// Not `Send`/`Sync`-bounded: the recorder runs inside the stream's
/// spawned task on the single-threaded Dioxus runtime and captures
/// component signals (UnsyncStorage) — the same ownership the counts
/// signal itself has.
pub type StreamDeltaRecorder = std::sync::Arc<dyn Fn(&str, InteractionCounts)>;

impl Drop for InteractionStreamHandle {
    fn drop(&mut self) {
        let Some(slot) = self.task.take() else {
            return;
        };
        // `slot` is the reference this handle held; every other live handle
        // holds one more. Cancel and close the relay REQ only when this was the last.
        if std::rc::Rc::strong_count(&slot) == 1 {
            slot.cancel();
            if !self
                .closed
                .swap(true, std::sync::atomic::Ordering::AcqRel)
                && !std::thread::panicking()
            {
                let client = std::sync::Arc::clone(&self.client);
                let sub_id = self.subscription_id.clone();
                crate::platform::spawn::spawn_cleanup_catch_unwind(
                    "interaction_stream_drop_unsub",
                    async move {
                        crate::stores::subscription_manager::unsubscribe(&client, &sub_id).await;
                    },
                );
            }
        }
    }
}

impl InteractionStreamHandle {
    /// Returns `true` while the background stream task is still open and has
    /// not hit its lifetime cap or been shut down.
    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Number of anchor event IDs covered by this stream handle.
    pub fn tracked_count(&self) -> usize {
        self.tracked_count
    }

    /// Cancel the background notification handler and unsubscribe
    /// nostr-sdk pattern: graceful shutdown via signal, then cleanup
    pub async fn unsubscribe(mut self) {
        self.alive
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some(slot) = self.task.take() {
            slot.cancel();
            log::debug!(
                "Cancelled interaction stream task for {:?}",
                self.subscription_id
            );
        }
        if !self
            .closed
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            crate::stores::subscription_manager::unsubscribe(&self.client, &self.subscription_id)
                .await;
        }
    }
}

/// Increment cached counts from streaming update
///
/// Updates the L2 cache with a new interaction event.
/// Returns the updated counts if the event is in cache, None otherwise.
///
/// # Arguments
/// The counter-only effect of one interaction event on an anchor's
/// counts — the single source of truth shared by the L2 cache increment
/// ([`increment_cached_counts`]) and the post-partition delta ledger (R4
/// review), so the two can never drift. Carries no user-state.
fn counter_delta(
    kind: Kind,
    content: Option<&str>,
    is_quote: bool,
    zap_amount: Option<u64>,
) -> InteractionCounts {
    let mut delta = InteractionCounts::default();
    if is_quote {
        // NIP-18 q-tag quote: a reshare, never a reply (the
        // quote rule). No user-state: undoing a quote means deleting the note.
        delta.reposts += 1;
        return delta;
    }
    match kind {
        kind if is_reply_kind(kind) => delta.replies += 1,
        Kind::Reaction => {
            let content = content.unwrap_or("+");
            if content != "-" {
                delta.likes += 1;
            }
        }
        Kind::Repost | Kind::GenericRepost => {
            delta.reposts += 1;
        }
        Kind::ZapReceipt => {
            delta.zaps += 1;
            if let Some(amount) = zap_amount {
                delta.zap_amount_sats += amount;
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP => {
            delta.zaps += 1;
            if let Some(amount) = zap_amount {
                delta.zap_amount_sats = delta.zap_amount_sats.saturating_add(amount);
                delta.bolt12_zap_sats = delta.bolt12_zap_sats.saturating_add(amount);
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP => {
            delta.zaps += 1;
            if let Some(amount) = zap_amount {
                delta.zap_amount_sats = delta.zap_amount_sats.saturating_add(amount);
                delta.onchain_zap_sats = delta.onchain_zap_sats.saturating_add(amount);
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
            delta.scruple_tips += 1;
            if let Some(grains) = zap_amount {
                delta.scruple_tip_grains = delta.scruple_tip_grains.saturating_add(grains);
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
            delta.bch_tips += 1;
            if let Some(sats) = zap_amount {
                delta.bch_tip_sats = delta.bch_tip_sats.saturating_add(sats);
            }
        }
        _ => {}
    }
    delta
}

/// * `event_id` - The event ID being interacted with (hex string)
/// * `kind` - The interaction kind (TextNote, Reaction, Repost, GenericRepost, ZapReceipt)
/// * `content` - The event content (used for reactions to detect "-" unlikes)
/// * `is_current_user` - Whether this interaction is from the current user
/// * `zap_amount` - Optional zap amount in satoshis
/// * `repost_event_id` - Optional repost event ID for undo functionality
pub fn increment_cached_counts(
    event_id: &str,
    kind: Kind,
    content: Option<&str>,
    is_current_user: bool,
    zap_amount: Option<u64>,
    repost_event_id: Option<&str>,
    is_quote: bool,
) -> Option<InteractionCounts> {
    let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
        log::warn!("Counts cache mutex was poisoned, recovering");
        poisoned.into_inner()
    });
    let cache_ttl = cache.ttl;
    let current_session_gen = crate::stores::auth_store::session_generation();
    if let Some(cached) = cache.cache.get_mut(event_id) {
        if cached.session_gen != current_session_gen || cached.cached_at.elapsed() > cache_ttl {
            cache.cache.pop(event_id);
            return None;
        }
        cached.cached_at = Instant::now();
        // Counter effect — computed once in `counter_delta` so the delta
        // ledger records exactly the same effect (R4 review).
        let delta = counter_delta(kind, content, is_quote, zap_amount);
        cached.counts.add_counters(&delta);
        // User-state effects (no counter impact; quotes never carry
        // user-state — undoing a quote means deleting the note).
        if !is_quote && is_current_user {
            match kind {
                Kind::Reaction => {
                    let content = content.unwrap_or("+");
                    if content == "-" {
                        cached.counts.user_liked = Some(false);
                        cached.counts.user_reaction = None;
                        cached.counts.user_reaction_url = None;
                    } else {
                        cached.counts.user_liked = Some(true);
                        cached.counts.user_reaction = Some(content.to_string());
                    }
                }
                Kind::Repost | Kind::GenericRepost => {
                    cached.counts.user_reposted = Some(true);
                    if let Some(id) = repost_event_id {
                        cached.counts.user_repost_id = Some(id.to_string());
                    }
                }
                Kind::ZapReceipt => {
                    cached.counts.user_zapped = Some(true);
                }
                Kind::Custom(k)
                    if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP
                        || k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP =>
                {
                    cached.counts.user_zapped = Some(true);
                }
                Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
                    cached.counts.user_scruple_tipped = Some(true);
                }
                Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
                    cached.counts.user_bch_tipped = Some(true);
                }
                _ => {}
            }
        }
        Some(cached.counts.clone())
    } else {
        None
    }
}

/// Extract the event IDs being referenced by an interaction event from the
/// set of tracked IDs — marker-aware, multi-id, including NIP-18 `q`-tag
/// quotes (flagged `quote: true`, counted as reshares). See
/// `attribute_referenced_events` for the attribution semantics.
fn extract_referenced_events_for_streaming(
    event: &Event,
    tracked_ids: &HashSet<String>,
) -> Vec<(String, bool)> {
    super::counting::attribute_referenced_events(event, tracked_ids)
        .into_iter()
        .map(|r| (r.id.to_hex(), r.quote))
        .collect()
}

/// Start streaming interactions for a set of events
///
/// Opens a subscription for interaction events (replies, reactions, reposts, zaps)
/// that reference the given event IDs. Uses the handle_notifications() pattern
/// from nostr-sdk for event processing.
///
/// # Arguments
/// * `event_ids` - Vector of event IDs to track interactions for
/// * `interaction_counts` - Signal to update with new counts (Dioxus reactive state)
/// * `post_eose_timeout_secs` - Optional timeout in seconds after EOSE before closing subscription (default: 600)
///
/// # Returns
/// * `Ok(InteractionStreamHandle)` - Handle containing subscription ID for cleanup
/// * `Err(String)` - Error message if subscription fails
///
/// # Deduplication
/// - nostr-sdk automatically deduplicates events (ClientNotification::Event only fires once per event)
/// - Uses `since: Timestamp::now()` to only receive new events
/// - Only updates existing cache entries (no-op if event not in cache)
///
/// # Important: Event Gap Risk
/// Because the filter uses `since: Timestamp::now()`, events that occur between the last fetch
/// and when the subscription starts will be missed. Callers should start streaming before or
/// concurrently with their first fetch to avoid gaps. The nostr-sdk deduplication ensures
/// overlapping fetches don't cause double-counting.
pub async fn stream_interaction_counts(
    event_ids: Vec<EventId>,
    interaction_counts: Signal<HashMap<String, InteractionCounts>>,
    post_eose_timeout_secs: Option<u64>,
) -> Result<InteractionStreamHandle, String> {
    stream_interaction_counts_since_inner(
        event_ids,
        Some(interaction_counts),
        post_eose_timeout_secs,
        None,
        None,
        true,
    )
    .await
}

/// Stream live interaction updates directly into the O(1) global
/// `INTERACTION_REGISTRY` without maintaining a redundant route-local `HashMap`
/// signal (for surfaces like Home where every card uses `managed_counts: true`).
pub async fn stream_interaction_counts_global(
    event_ids: Vec<EventId>,
    post_eose_timeout_secs: Option<u64>,
) -> Result<InteractionStreamHandle, String> {
    stream_interaction_counts_since_inner(
        event_ids,
        None,
        post_eose_timeout_secs,
        None,
        None,
        true,
    )
    .await
}

/// Stream replies, reactions, reposts, and edits for `event_ids` while
/// excluding kind-9735 zap receipts (used for zap polls whose tallies are
/// fetched separately via [`fetch_zap_poll_votes_batch`]).
pub async fn stream_interaction_counts_without_zaps(
    event_ids: Vec<EventId>,
    interaction_counts: Signal<HashMap<String, InteractionCounts>>,
    post_eose_timeout_secs: Option<u64>,
) -> Result<InteractionStreamHandle, String> {
    stream_interaction_counts_since_inner(
        event_ids,
        Some(interaction_counts),
        post_eose_timeout_secs,
        None,
        None,
        false,
    )
    .await
}

/// [`stream_interaction_counts`] with an explicit `since` partition (R3
/// review): the note viewer captures `T = now` at thread open, gives the
/// live stream everything ≥ `T`, and bounds every backfill leg (inbox
/// sweep + counts batch) strictly below `T` — an interaction arriving on
/// both paths would otherwise be counted twice (the stream applies +1
/// increments while the batch recounts its fetched set).
///
/// R4 review — `delta_ledger`: the note viewer passes a recorder that
/// receives `(anchor_hex, delta)` for every counter increment this stream
/// applies to the counts signal, so a later relay-truth batch replace can
/// re-apply post-partition increments instead of discarding them (see
/// `merge_counts_batch_into`). The recorder implementation should
/// validate epoch freshness (the viewer's load generation) before
/// writing, so a dying previous-epoch stream cannot poison a new
/// partition's ledger.
pub async fn stream_interaction_counts_since(
    event_ids: Vec<EventId>,
    interaction_counts: Signal<HashMap<String, InteractionCounts>>,
    post_eose_timeout_secs: Option<u64>,
    since_override: Option<Timestamp>,
    delta_ledger: Option<StreamDeltaRecorder>,
) -> Result<InteractionStreamHandle, String> {
    stream_interaction_counts_since_inner(
        event_ids,
        Some(interaction_counts),
        post_eose_timeout_secs,
        since_override,
        delta_ledger,
        true,
    )
    .await
}

async fn stream_interaction_counts_since_inner(
    event_ids: Vec<EventId>,
    mut interaction_counts: Option<Signal<HashMap<String, InteractionCounts>>>,
    post_eose_timeout_secs: Option<u64>,
    since_override: Option<Timestamp>,
    delta_ledger: Option<StreamDeltaRecorder>,
    include_zaps: bool,
) -> Result<InteractionStreamHandle, String> {
    use nostr_sdk::relay::{RelayCapabilities, RelayStatus as PoolRelayStatus};
    if event_ids.is_empty() {
        return Err("No event IDs to stream".to_string());
    }
    let client = get_client().ok_or("Client not initialized")?;
    let tracked_ids: HashSet<String> = event_ids.iter().map(|id| id.to_hex()).collect();
    let since = since_override.unwrap_or_else(Timestamp::now);
    let anchor_hexes: Vec<String> = event_ids.iter().map(|id| id.to_hex()).collect();
    let mut kinds = vec![
        Kind::TextNote,
        Kind::Comment,
        Kind::Reaction,
        Kind::Repost,
        Kind::GenericRepost,
        Kind::Custom(1010),
    ];
    if include_zaps {
        kinds.push(Kind::ZapReceipt);
        kinds.push(Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP));
        kinds.push(Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP));
        kinds.push(Kind::Custom(
            nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP,
        ));
        kinds.push(Kind::Custom(
            nostrblue_protocol::bch_tips::KIND_BCH_TIP,
        ));
    }
    let interaction_filter = Filter::new()
        .kinds(kinds)
        .events(event_ids)
        .since(since);
    // NIP-18 quote arm: `q`-tag quotes are reshares the
    // `#e` dimensions can never see.
    let quote_filter = Filter::new()
        .kinds(vec![Kind::TextNote, Kind::Comment])
        .custom_tags(
            SingleLetterTag::from_char('q').expect("valid single-letter tag"),
            anchor_hexes,
        )
        .since(since);
    let mut attempts = 0;
    const MAX_ATTEMPTS: u32 = 5;
    let connected_urls = loop {
        let relays = client
            .relays()
            .with_capabilities(RelayCapabilities::READ)
            .await;
        let urls: Vec<nostr::types::url::RelayUrl> = relays
            .iter()
            .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
            .map(|(url, _)| url.clone())
            .collect();
        if !urls.is_empty() || attempts >= MAX_ATTEMPTS {
            break urls;
        }
        attempts += 1;
        log::debug!(
            "Waiting for relay connections (attempt {}/{})",
            attempts,
            MAX_ATTEMPTS
        );
        crate::platform::timer::sleep_ms(500).await;
    };
    if connected_urls.is_empty() {
        return Err("No connected relays for interaction streaming after retries".to_string());
    }
    log::info!(
        "Fast interaction streaming: subscribing to {} connected READ relays",
        connected_urls.len()
    );
    let timeout = Duration::from_secs(post_eose_timeout_secs.unwrap_or(600));
    let targets: Vec<_> = connected_urls
        .into_iter()
        .map(|u| (u, vec![interaction_filter.clone(), quote_filter.clone()]))
        .collect();
    // Pool-membership fallback: a relay disconnecting between the
    // connected-snapshot above and the subscribe would fail the WHOLE
    // targeted REQ (`RelayNotFound`), dropping the stream to cache-only
    // ("Failed to start interaction stream"). subscribe_target intersects
    // with current membership and retries.
    // The listener is registered before the REQ goes out, so no event is
    // dropped for want of a subscriber. Never pass `.close_on(...)` so
    // `unsubscribe()` always sends an immediate `CLOSE` frame; enforce the
    // lifetime cap inside the listener task below instead.
    let subscription_id = SubscriptionId::generate();
    let Some((listener, mut events)) = DispatcherHandle::create(subscription_id.clone()) else {
        return Err("Notification dispatcher not available".to_string());
    };
    if let Err(e) = subscribe_target_with_id(
        &client,
        SubTarget::Targeted(targets),
        None,
        subscription_id.clone(),
    )
    .await
    {
        listener.unregister().await;
        return Err(format!("Failed to subscribe: {}", e));
    }
    log::info!(
        "Started interaction stream subscription {:?} for {} events",
        subscription_id,
        tracked_ids.len()
    );
    let current_user_pk: Option<nostr::key::PublicKey> = SIGNER_INFO
        .read()
        .as_ref()
        .and_then(|info| nostr::key::PublicKey::from_hex(&info.public_key).ok());
    let tracked_count = tracked_ids.len();
    let tracked_ids = std::sync::Arc::new(tracked_ids);
    let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let alive_for_task = std::sync::Arc::clone(&alive);
    let closed_for_task = std::sync::Arc::clone(&closed);
    let client_for_task = std::sync::Arc::clone(&client);
    let sub_id_for_task = subscription_id.clone();
    let task = crate::platform::spawn::spawn_catch_unwind("interaction_stream", async move {
        struct StreamExitGuard {
            alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
            closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
            client: std::sync::Arc<nostr_sdk::client::Client>,
            sub_id: SubscriptionId,
        }
        impl Drop for StreamExitGuard {
            fn drop(&mut self) {
                self.alive
                    .store(false, std::sync::atomic::Ordering::Release);
                if !self
                    .closed
                    .swap(true, std::sync::atomic::Ordering::AcqRel)
                    && !std::thread::panicking()
                {
                    let client = std::sync::Arc::clone(&self.client);
                    let sub_id = self.sub_id.clone();
                    crate::platform::spawn::spawn_cleanup_catch_unwind(
                        "interaction_stream_exit_unsub",
                        async move {
                            crate::stores::subscription_manager::unsubscribe(&client, &sub_id)
                                .await;
                        },
                    );
                }
            }
        }
        let _exit_guard = StreamExitGuard {
            alive: alive_for_task,
            closed: std::sync::Arc::clone(&closed_for_task),
            client: std::sync::Arc::clone(&client_for_task),
            sub_id: sub_id_for_task.clone(),
        };
        let client = client_for_task;
        // Task-local cache of allowed NIP-57 zap recipients per anchor event id
        // (`{ author } ∪ zap split pubkeys`), populated lazily from event_cache/DB.
        let mut anchor_recipients_cache: HashMap<String, Vec<nostr::key::PublicKey>> =
            HashMap::new();
        // Stream-scoped Scruple Tip commitment (`cm -> (event_id, attributed)`) map so replayed
        // notes never inflate live counters and unattributed copies can be superseded (`P1-7`).
        let mut seen_scruple_commitments: HashMap<[u8; 32], (String, bool)> = HashMap::new();
        // Stream-scoped BCH `(txid, vout)` outpoint set so dual-published `kind:9323` +
        // legacy `kind:9735` `#bch-tip` events never double-count live counters.
        let mut seen_bch_outpoints: HashSet<(String, u32)> = HashSet::new();
        // Stream-scoped BOLT12 `payment_hash_hex` set so replayed `kind:9736` events never double-count.
        let mut seen_bolt12_payment_hashes: HashSet<String> = HashSet::new();
        // Stream-scoped NIP-BC `(txid, target_key)` set so duplicate `kind:8333` events never double-count.
        let mut seen_onchain_zaps: HashSet<(String, String)> = HashSet::new();
        // E9: Bounded event-ID and per-author reaction dedup caches so
        // multi-relay replays and own-reaction live echoes never double-count.
        let mut seen_event_ids: lru::LruCache<EventId, ()> =
            lru::LruCache::new(std::num::NonZeroUsize::new(8_192).expect("non-zero"));
        let mut seen_reactions: lru::LruCache<(String, nostr::key::PublicKey), ()> =
            lru::LruCache::new(std::num::NonZeroUsize::new(8_192).expect("non-zero"));
        // App-enforced lifetime cap replacing SDK `.close_on(...)` so
        // `unsubscribe()` always sends an immediate `CLOSE` frame while idle
        // tabs still release relay REQs after `timeout`.
        let lifetime = crate::platform::timer::sleep(timeout);
        tokio::pin!(lifetime);
        loop {
            let event = tokio::select! {
                _ = &mut lifetime => {
                    log::debug!("Interaction stream reached lifetime cap ({:?}), closing", timeout);
                    break;
                }
                maybe_event = events.recv() => {
                    match maybe_event {
                        Some(ev) => ev,
                        None => break,
                    }
                }
            };
            if seen_event_ids.put(event.id, ()).is_some() {
                continue;
            }
            let referenced_ids = extract_referenced_events_for_streaming(&event, &tracked_ids);
            if referenced_ids.is_empty() {
                continue;
            }
            let content = if event.kind == Kind::Reaction {
                Some(event.content.trim())
            } else {
                None
            };
            let base_is_current_user = current_user_pk
                .map(|pk| event.pubkey == pk)
                .unwrap_or(false);
            let repost_id = if matches!(event.kind, Kind::Repost | Kind::GenericRepost)
                && base_is_current_user
            {
                Some(event.id.to_hex())
            } else {
                None
            };
            for (referenced_id, is_quote) in referenced_ids {
                let is_bch_tip_event = event.kind
                    == Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP)
                    || (event.kind == Kind::ZapReceipt
                        && nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(&event));
                let effective_kind = if is_bch_tip_event {
                    Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP)
                } else {
                    event.kind
                };
                // Zap receipts are remote input: verify per anchor AND bind to
                // the anchor's legitimate recipients (author or NIP-57 splits).
                // Fails closed if the anchor event cannot be resolved locally.
                let (is_current_user, zap_amount) = if is_bch_tip_event {
                    if is_quote {
                        continue;
                    }
                    let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(&event)
                    else {
                        continue;
                    };
                    if parsed.target_event_id.as_deref() != Some(referenced_id.as_str()) {
                        continue;
                    }
                    let Some(target) = nostr::event::EventId::from_hex(&referenced_id).ok() else {
                        continue;
                    };
                    let allowed = if let Some(cached) = anchor_recipients_cache.get(&referenced_id)
                    {
                        cached.as_slice()
                    } else {
                        let resolved = crate::stores::event_cache::get_note(&target)
                            .map(|n| (*n.event).clone());
                        let anchor_event = match resolved {
                            Some(ev) => Some(ev),
                            None => client.database().event_by_id(&target).await.ok().flatten(),
                        };
                        if let Some(ev) = anchor_event {
                            let list = super::counting::allowed_zap_recipients(&ev);
                            anchor_recipients_cache.insert(referenced_id.clone(), list);
                            anchor_recipients_cache
                                .get(&referenced_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[])
                        } else {
                            &[]
                        }
                    };
                    if !allowed
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                    {
                        continue;
                    }
                    let Some(verified_sats) = super::counting::verify_live_bch_tip(
                        &event,
                        &parsed.recipient_pubkey,
                        &mut seen_bch_outpoints,
                    ) else {
                        continue;
                    };
                    (base_is_current_user, Some(verified_sats))
                } else if event.kind == Kind::ZapReceipt {
                    if is_quote {
                        continue;
                    }
                    let Some(target) = nostr::event::EventId::from_hex(&referenced_id).ok() else {
                        continue;
                    };
                    let allowed = if let Some(cached) = anchor_recipients_cache.get(&referenced_id)
                    {
                        cached.as_slice()
                    } else {
                        let resolved = crate::stores::event_cache::get_note(&target)
                            .map(|n| (*n.event).clone());
                        let anchor_event = match resolved {
                            Some(ev) => Some(ev),
                            None => client.database().event_by_id(&target).await.ok().flatten(),
                        };
                        if let Some(ev) = anchor_event {
                            let list = super::counting::allowed_zap_recipients(&ev);
                            anchor_recipients_cache.insert(referenced_id.clone(), list);
                            anchor_recipients_cache
                                .get(&referenced_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[])
                        } else {
                            &[]
                        }
                    };
                    let Some(zap) = super::counting::verified_zap_for_recipients(
                        &event,
                        Some(&target),
                        allowed,
                    ) else {
                        continue;
                    };
                    let sender_is_me = zap
                        .sender
                        .is_some_and(|sender| current_user_pk == Some(sender));
                    (sender_is_me, Some(zap.amount_sats()))
                } else if event.kind == Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP) {
                    if is_quote {
                        continue;
                    }
                    let Some(target) = nostr::event::EventId::from_hex(&referenced_id).ok() else {
                        continue;
                    };
                    let allowed = if let Some(cached) = anchor_recipients_cache.get(&referenced_id)
                    {
                        cached.as_slice()
                    } else {
                        let resolved = crate::stores::event_cache::get_note(&target)
                            .map(|n| (*n.event).clone());
                        let anchor_event = match resolved {
                            Some(ev) => Some(ev),
                            None => client.database().event_by_id(&target).await.ok().flatten(),
                        };
                        if let Some(ev) = anchor_event {
                            let list = super::counting::allowed_zap_recipients(&ev);
                            anchor_recipients_cache.insert(referenced_id.clone(), list);
                            anchor_recipients_cache
                                .get(&referenced_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[])
                        } else {
                            &[]
                        }
                    };
                    let Some((sats, payer_pk)) = super::counting::verify_live_bolt12_zap(
                        &event,
                        &referenced_id,
                        allowed,
                        &mut seen_bolt12_payment_hashes,
                    ) else {
                        continue;
                    };
                    let sender_is_me = current_user_pk.is_some_and(|me| {
                        payer_pk
                            .as_deref()
                            .is_some_and(|p| p.eq_ignore_ascii_case(&me.to_hex()))
                    });
                    (sender_is_me, Some(sats))
                } else if event.kind == Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP) {
                    if is_quote || !super::counting::is_onchain_zap_verification_enabled() {
                        continue;
                    }
                    let Ok(parsed) = nostrblue_protocol::nips::nip_bc::parse_onchain_zap_event(&event)
                    else {
                        continue;
                    };
                    if parsed.target_event_id.as_deref() != Some(referenced_id.as_str()) {
                        continue;
                    }
                    let Some(target) = nostr::event::EventId::from_hex(&referenced_id).ok() else {
                        continue;
                    };
                    let allowed = if let Some(cached) = anchor_recipients_cache.get(&referenced_id)
                    {
                        cached.as_slice()
                    } else {
                        let resolved = crate::stores::event_cache::get_note(&target)
                            .map(|n| (*n.event).clone());
                        let anchor_event = match resolved {
                            Some(ev) => Some(ev),
                            None => client.database().event_by_id(&target).await.ok().flatten(),
                        };
                        if let Some(ev) = anchor_event {
                            let list = super::counting::allowed_zap_recipients(&ev);
                            anchor_recipients_cache.insert(referenced_id.clone(), list);
                            anchor_recipients_cache
                                .get(&referenced_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[])
                        } else {
                            &[]
                        }
                    };
                    if !allowed
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                    {
                        continue;
                    }
                    let Ok(verified) =
                        super::counting::OnchainZapVerifier::verify_event(&event).await
                    else {
                        continue;
                    };
                    let Some((confirmed_sats, sender_pk)) = super::counting::record_live_onchain_zap(
                        &verified,
                        &referenced_id,
                        allowed,
                        &mut seen_onchain_zaps,
                    ) else {
                        continue;
                    };
                    let sender_is_me = current_user_pk
                        .is_some_and(|me| sender_pk.eq_ignore_ascii_case(&me.to_hex()));
                    (sender_is_me, Some(confirmed_sats))
                } else if event.kind
                    == Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP)
                {
                    if is_quote {
                        continue;
                    }
                    let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(&event)
                    else {
                        continue;
                    };
                    if parsed.target_event_id.as_deref() != Some(referenced_id.as_str()) {
                        continue;
                    }
                    let Some(target) = nostr::event::EventId::from_hex(&referenced_id).ok() else {
                        continue;
                    };
                    let allowed = if let Some(cached) = anchor_recipients_cache.get(&referenced_id)
                    {
                        cached.as_slice()
                    } else {
                        let resolved = crate::stores::event_cache::get_note(&target)
                            .map(|n| (*n.event).clone());
                        let anchor_event = match resolved {
                            Some(ev) => Some(ev),
                            None => client.database().event_by_id(&target).await.ok().flatten(),
                        };
                        if let Some(ev) = anchor_event {
                            let list = super::counting::allowed_zap_recipients(&ev);
                            anchor_recipients_cache.insert(referenced_id.clone(), list);
                            anchor_recipients_cache
                                .get(&referenced_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[])
                        } else {
                            &[]
                        }
                    };
                    if !allowed
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                    {
                        continue;
                    }
                    let Some(verified_grains) = super::counting::verify_live_scruple_tip(
                        &event,
                        &parsed.recipient_pubkey,
                        &mut seen_scruple_commitments,
                    ) else {
                        continue;
                    };
                    (base_is_current_user, Some(verified_grains))
                } else {
                    (base_is_current_user, None)
                };
                // E9: Deduplicate NIP-25 reactions per (anchor, author), and
                // skip incrementing when the current user's own reaction echo
                // arrives for a note already marked `user_liked == Some(true)`
                // by an optimistic local reaction.
                if event.kind == Kind::Reaction {
                    if seen_reactions
                        .put((referenced_id.clone(), event.pubkey), ())
                        .is_some()
                    {
                        continue;
                    }
                    if is_current_user {
                        let already_liked_locally = interaction_counts
                            .as_ref()
                            .and_then(|sig| sig.peek().get(&referenced_id).and_then(|c| c.user_liked))
                            .unwrap_or(false)
                            || crate::hooks::peek_global_interaction(&referenced_id)
                                .and_then(|c| c.user_liked)
                                .unwrap_or(false);
                        if already_liked_locally {
                            continue;
                        }
                    }
                }
                let delta = counter_delta(effective_kind, content, is_quote, zap_amount);
                let updated_counts = if let Some(cached_updated) = increment_cached_counts(
                    &referenced_id,
                    effective_kind,
                    content,
                    is_current_user,
                    zap_amount,
                    repost_id.as_deref(),
                    is_quote,
                ) {
                    crate::hooks::merge_global_interaction_max(&referenced_id, &cached_updated);
                    cached_updated
                } else {
                    // E9: L2 cache miss — update `INTERACTION_REGISTRY` + route
                    // signal only; NEVER insert partial live deltas into
                    // `COUNTS_CACHE`, which would poison L2 with under-counts
                    // for the full 5-minute TTL.
                    let seed = interaction_counts
                        .as_ref()
                        .and_then(|sig| sig.peek().get(&referenced_id).cloned());
                    crate::hooks::apply_global_interaction_delta(
                        &referenced_id,
                        &delta,
                        effective_kind,
                        content,
                        is_current_user,
                        repost_id.as_deref(),
                        is_quote,
                        seed.as_ref(),
                    )
                };
                // R4 review: record the applied increment in the caller's delta ledger
                // BEFORE merging, so a later relay-truth batch replace can re-apply it.
                if let Some(record) = delta_ledger.as_ref() {
                    record(&referenced_id, delta);
                }
                // Merge into optional route-local signal (when the caller reads it).
                if let Some(ref mut counts_sig) = interaction_counts {
                    let mut map = counts_sig.write();
                    match map.get_mut(&referenced_id) {
                        Some(existing) => existing.merge_max(&updated_counts),
                        None => {
                            map.insert(referenced_id.clone(), updated_counts);
                        }
                    }
                }
                log::debug!(
                    "Streamed interaction update for {}: kind={} quote={}",
                    safe_slice(&referenced_id, 8),
                    event.kind.as_u16(),
                    is_quote
                );
                if event.kind.as_u16() == 1010
                    && let Ok(original_id) = nostr::event::EventId::from_hex(&referenced_id)
                    && event.tags.event_ids().next() == Some(original_id)
                {
                    // E9: Restrict NIP-41 edit attribution strictly to the
                    // canonical first `e` tag, verify authorship from the stored
                    // original, and require `edit.created_at >= original.created_at`.
                    if let Ok(Some(original)) =
                        client.database().event_by_id(&original_id).await
                        && event.created_at >= original.created_at
                    {
                        crate::stores::edit_cache::process_edit_event(
                            &original_id,
                            &event,
                            original.pubkey,
                        );
                    }
                }
            }
        }
        // The stream ended (600s lifetime cap, client shut down, or channel closed).
        // Detach from the dispatcher synchronously and explicitly send `CLOSE` via
        // `subscription_manager::unsubscribe` so relay REQs are never leaked.
        log::debug!("Interaction stream: stream ended");
        drop(listener);
        if !closed_for_task.swap(true, std::sync::atomic::Ordering::AcqRel) {
            crate::stores::subscription_manager::unsubscribe(&client, &sub_id_for_task).await;
        }
    });
    Ok(InteractionStreamHandle {
        subscription_id,
        client,
        task: Some(std::rc::Rc::new(TaskSlot::new(task))),
        alive,
        closed,
        tracked_count,
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "test-only: runs on the host, where std has a clock")]
mod tests {
    use super::*;

    #[test]
    fn increment_cached_counts_treats_comment_as_reply() {
        let event_id = format!(
            "event-id-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time should be after unix epoch")
                .as_nanos()
        );
        {
            let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
                log::warn!("Counts cache mutex was poisoned, recovering");
                poisoned.into_inner()
            });
            cache.invalidate(&event_id);
            cache.insert(event_id.clone(), InteractionCounts::default());
        }

        let updated = increment_cached_counts(&event_id, Kind::Comment, None, false, None, None, false)
            .expect("counts should be updated");

        assert_eq!(updated.replies, 1);

        let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Counts cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        cache.invalidate(&event_id);
    }

    /// A streamed NIP-18 `q`-tag quote increments the reshare counter —
    /// never the reply counter — even though the carrying event is a
    /// kind-1 text note (the quote rule).
    #[test]
    fn increment_cached_counts_treats_quote_as_repost() {
        let event_id = format!(
            "event-id-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time should be after unix epoch")
                .as_nanos()
        );
        {
            let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
                log::warn!("Counts cache mutex was poisoned, recovering");
                poisoned.into_inner()
            });
            cache.invalidate(&event_id);
            cache.insert(event_id.clone(), InteractionCounts::default());
        }

        let updated = increment_cached_counts(&event_id, Kind::TextNote, None, false, None, None, true)
            .expect("counts should be updated");

        assert_eq!(updated.reposts, 1);
        assert_eq!(updated.replies, 0);
        assert_eq!(updated.user_reposted, None, "quotes carry no undo state");

        let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Counts cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        cache.invalidate(&event_id);
    }

    /// R4 review: `counter_delta` is the single source of truth for an
    /// interaction's counter effect (the L2 increment and the delta
    /// ledger both use it). Pin the per-kind effects — including the
    /// reactions a `"-"` un-like must not add.
    #[test]
    fn counter_delta_matches_kind_effects() {
        // Quote → reshare, never a reply, regardless of kind.
        let quote = counter_delta(Kind::TextNote, None, true, None);
        assert_eq!(quote.reposts, 1);
        assert_eq!(quote.replies, 0);

        // Reply kinds.
        assert_eq!(counter_delta(Kind::TextNote, None, false, None).replies, 1);
        assert_eq!(counter_delta(Kind::Comment, None, false, None).replies, 1);

        // Reactions: "+" adds a like, "-" (un-like) adds nothing.
        assert_eq!(counter_delta(Kind::Reaction, Some("+"), false, None).likes, 1);
        assert_eq!(counter_delta(Kind::Reaction, Some("-"), false, None).likes, 0);
        // Missing reaction content defaults to "+".
        assert_eq!(counter_delta(Kind::Reaction, None, false, None).likes, 1);

        // Repost kinds.
        assert_eq!(counter_delta(Kind::Repost, None, false, None).reposts, 1);
        assert_eq!(counter_delta(Kind::GenericRepost, None, false, None).reposts, 1);

        // Zaps: count + amount + rail breakdowns.
        let zap = counter_delta(Kind::ZapReceipt, None, false, Some(21));
        assert_eq!(zap.zaps, 1);
        assert_eq!(zap.zap_amount_sats, 21);
        assert_eq!(zap.bolt12_zap_sats, 0);
        assert_eq!(zap.onchain_zap_sats, 0);
        assert_eq!(counter_delta(Kind::ZapReceipt, None, false, None).zap_amount_sats, 0);

        let b12 = counter_delta(
            Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
            None,
            false,
            Some(500),
        );
        assert_eq!(b12.zaps, 1);
        assert_eq!(b12.zap_amount_sats, 500);
        assert_eq!(b12.bolt12_zap_sats, 500);
        assert_eq!(b12.onchain_zap_sats, 0);

        let onchain = counter_delta(
            Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
            None,
            false,
            Some(21_000),
        );
        assert_eq!(onchain.zaps, 1);
        assert_eq!(onchain.zap_amount_sats, 21_000);
        assert_eq!(onchain.onchain_zap_sats, 21_000);
        assert_eq!(onchain.bolt12_zap_sats, 0);

        // Everything else (e.g. kind-1010 edits): no counter effect.
        let edit = counter_delta(Kind::Custom(1010), None, false, None);
        assert_eq!(edit, InteractionCounts::default());
    }

    /// R4 review: `increment_cached_counts` applies exactly
    /// `counter_delta` to the counters — the drift guard between the L2
    /// increment and the delta ledger.
    #[test]
    fn increment_cached_counts_applies_counter_delta_exactly() {
        let event_id = format!(
            "event-id-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time should be after unix epoch")
                .as_nanos()
        );
        {
            let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
                log::warn!("Counts cache mutex was poisoned, recovering");
                poisoned.into_inner()
            });
            cache.invalidate(&event_id);
            cache.insert(event_id.clone(), InteractionCounts::default());
        }

        let updated =
            increment_cached_counts(&event_id, Kind::ZapReceipt, None, false, Some(50), None, false)
                .expect("counts should be updated");
        let expected = counter_delta(Kind::ZapReceipt, None, false, Some(50));
        assert_eq!(updated.zaps, expected.zaps);
        assert_eq!(updated.zap_amount_sats, expected.zap_amount_sats);

        let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Counts cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        cache.invalidate(&event_id);
    }
}
