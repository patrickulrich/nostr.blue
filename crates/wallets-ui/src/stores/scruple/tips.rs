//! Nostr Scruple Tips (`kind:10022` Tip Config & `kind:9322` Scruple Tip) workflows.
//!
//! Strictly obeys `nostr-sdk` 0.45 wrapper guardrails:
//! - Reads go through `nostr_client::fetch` and `relay::nip65::fetch_events_from_indexers`
//! - Writes go through `publish_queue::enqueue_builder*` and `relay::nip65::publish_event_to_indexers`
//! - Live incoming `kind:9322` subscriptions use `subscription_manager::spawn_subscription_forever`
//! - Authenticated operations gate on `HAS_SIGNER` + `USER_RELAYS_APPLIED`

use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::{Keys, PublicKey};
use nostr::types::url::RelayUrl;
use nostr::types::Timestamp;
use nostrblue_protocol::scruple_tips::{
    build_tip_config_tags, build_tip_tags, compute_tip_context_hash, config_signature,
    derive_context_note_secret, note_claim_key, parse_tip_config, parse_tip_event,
    ScrupleMintEntry, ScrupleTipConfig, ScrupleTipTagParams, KIND_SCRUPLE_TIP,
    KIND_SCRUPLE_TIP_CONFIG,
};
use nostrblue_protocol::scruple_types::{
    compute_nullifier, truncate_utf8_bytes, EcashTxKind, EcashTxRecord, ScrupleError,
    ScrupleWorkerOutcome, ScrupleWorkerRequest, ScrupleWorkerResponse, StoredUnsentTipRecord,
    TipActivityContext, MAX_MEMO_LEN, MAX_SWAP_INPUTS, PK_LEN,
};
use rand::RngCore;

use super::engine_client::{call_scruple_engine, call_scruple_engine_result};
use super::init::{
    apply_snapshot_to_signals, record_scruple_error, run_detached_wallet_op, update_scruple_prefs,
};
use super::operation_gate::acquire_operation;
use super::signals::{
    cache_tip_config, is_tip_commitment_claimed, peek_tip_config, record_claimed_tip_commitments,
    PendingScrupleTip, PendingTipStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::subscription_manager::{self, SpawnedSubscription, SubTarget};
use crate::stores::{auth_store, relay};

const TIP_CONFIG_NEGATIVE_COOLDOWN_SECS: u64 = 120;
const TIP_CONFIG_BATCH_DEBOUNCE_MS: u32 = 200;
const TIP_CURSOR_OVERLAP_SECS: u64 = 300;
const MAX_CUSTOM_TIP_RELAYS: usize = 8;

/// Filter and bound custom `kind:10022` tip relay URLs via `is_connectable_relay_url`
/// (rejecting loopback, private/non-websocket, and duplicate URLs; capped at 8).
fn filter_connectable_custom_tip_relays(raw_relays: &[String]) -> Vec<RelayUrl> {
    let mut urls: Vec<RelayUrl> = Vec::new();
    for raw in raw_relays {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !relay::coverage::is_connectable_relay_url(trimmed) {
            log::warn!("Skipping non-connectable Scruple tip relay URL: {trimmed}");
            continue;
        }
        if let Ok(url) = RelayUrl::parse(trimmed)
            && !urls.contains(&url)
        {
            urls.push(url);
            if urls.len() >= MAX_CUSTOM_TIP_RELAYS {
                break;
            }
        }
    }
    urls
}

/// Validate custom `kind:10022` tip relays, register them in the pool with
/// `RelayCapabilities::GOSSIP`, and kick off bounded parallel connections before
/// targeted subscription/fetch so custom relays actually receive subscriptions/REQs.
async fn prepare_custom_tip_relays(
    client: &nostr_sdk::client::Client,
    raw_relays: &[String],
) -> Vec<RelayUrl> {
    let urls = filter_connectable_custom_tip_relays(raw_relays);
    for url in &urls {
        let _ = client
            .add_relay(url.clone())
            .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
            .await;
    }
    let connect_futs = urls
        .iter()
        .map(|url| client.try_connect_relay(url.clone(), Duration::from_secs(3)));
    let _ = futures::future::join_all(connect_futs).await;
    urls
}

/// Tracks successfully claimed note keys (`nf:<hex>` or `cm:<hex>`) for the current session so
/// fabricated events claiming an occupied leaf index can never poison real tips.
static CLAIMED_KEYS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Tracks the last published `kind:10022` signature to prevent redundant republishes.
static LAST_PUBLISHED_CONFIG_SIG: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

/// Negative-cache cooldown (`pubkey_hex -> retry_after_secs`) for authors without `kind:10022`.
static TIP_CONFIG_NEGATIVE_CACHE: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Debounced batch queue for background `kind:10022` tip-config hydration on feeds.
#[derive(Default)]
struct TipConfigBatchQueue {
    pending: HashSet<String>,
    scheduled: bool,
}

static TIP_CONFIG_BATCH_QUEUE: LazyLock<Mutex<TipConfigBatchQueue>> =
    LazyLock::new(|| Mutex::new(TipConfigBatchQueue::default()));

/// Reference-counted per-target in-flight send lock (`target_key -> count`) preventing
/// accidental double-submits on the same recipient/event.
static IN_FLIGHT_TIP_TARGETS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Live `kind:9322` incoming tip subscription handles (Auto READ relays + custom `kind:10022`
/// Targeted relays) + generation counter.
static LIVE_TIP_SUB_GEN: AtomicU64 = AtomicU64::new(0);
static LIVE_TIP_SUBSCRIPTIONS: LazyLock<Mutex<Vec<SpawnedSubscription>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

struct InFlightTargetGuard {
    key: String,
}

impl InFlightTargetGuard {
    fn try_acquire(key: String) -> Result<Self, String> {
        let mut map = IN_FLIGHT_TIP_TARGETS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key.clone()).or_insert(0);
        if *entry > 0 {
            return Err("A Scruple tip to this recipient is already being sent…".to_string());
        }
        *entry = 1;
        Ok(Self { key })
    }
}

impl Drop for InFlightTargetGuard {
    fn drop(&mut self) {
        let mut map = IN_FLIGHT_TIP_TARGETS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.key);
            }
        }
    }
}

fn legacy_unsent_tips_storage_key(pubkey: &str) -> String {
    format!(
        "nostr_blue_unsent_scruple_tips_{}",
        pubkey.trim().to_ascii_lowercase()
    )
}

fn tip_cursor_storage_key(pubkey: &str) -> String {
    format!(
        "nostr_blue_scruple_tip_cursor_{}",
        pubkey.trim().to_ascii_lowercase()
    )
}

/// Read any pre-PR-1C plaintext B12 unsent tips from `platform::storage` for one-time
/// migration into the encrypted eCash vault (`P1-7`).
pub(crate) fn peek_legacy_plaintext_unsent_tips(pubkey: &str) -> Vec<StoredUnsentTipRecord> {
    let key = legacy_unsent_tips_storage_key(pubkey);
    if let Ok(typed) = crate::platform::storage::get::<Vec<StoredUnsentTipRecord>>(&key) {
        return typed;
    }
    let raw: Vec<serde_json::Value> = crate::platform::storage::get(&key).unwrap_or_default();
    raw.into_iter()
        .filter_map(|v| {
            let id = v.get("id")?.as_str()?.to_string();
            let recipient_pubkey = v
                .get("recipient_pubkey")
                .or_else(|| v.get("recipient"))?
                .as_str()?
                .to_ascii_lowercase();
            let fed_id = v.get("fed_id")?.as_str()?.to_ascii_lowercase();
            let amount_grains = v.get("amount_grains")?.as_u64()?;
            let token = v.get("token")?.as_str()?.to_string();
            let created_at = v.get("created_at").and_then(|x| x.as_u64()).unwrap_or(0);
            Some(StoredUnsentTipRecord {
                id,
                recipient_pubkey,
                fed_id,
                amount_grains,
                comment: v
                    .get("comment")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                token,
                salt_hex: v
                    .get("salt_hex")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                gateway_url: v
                    .get("gateway_url")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                locktime: v.get("locktime").and_then(|x| x.as_u64()).unwrap_or(0),
                anonymous: v
                    .get("anonymous")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
                created_at,
                last_error: v
                    .get("last_error")
                    .and_then(|x| x.as_str())
                    .unwrap_or("Relay publish did not complete")
                    .to_string(),
                target_event_id: v
                    .get("target_event_id")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                target_coordinate: v
                    .get("target_coordinate")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                target_kind: v
                    .get("target_kind")
                    .and_then(|x| x.as_u64())
                    .and_then(|k| u16::try_from(k).ok()),
            })
        })
        .collect()
}

/// Remove the legacy plaintext unsent-tips storage key ONLY after migration into the
/// encrypted eCash vault succeeds.
pub(crate) fn delete_legacy_plaintext_unsent_tips(pubkey: &str) {
    let _ = crate::platform::storage::delete(&legacy_unsent_tips_storage_key(pubkey));
}

/// Clear in-memory tip tracking caches and tear down live `kind:9322` subscriptions (called at logout).
pub fn clear_tip_session_caches() {
    LIVE_TIP_SUB_GEN.fetch_add(1, Ordering::SeqCst);
    LIVE_TIP_SUBSCRIPTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CLAIMED_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *LAST_PUBLISHED_CONFIG_SIG
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    TIP_CONFIG_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    {
        let mut q = TIP_CONFIG_BATCH_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.pending.clear();
        q.scheduled = false;
    }
    IN_FLIGHT_TIP_TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Returns `true` when the active Scruple wallet session is running inside an isolated
/// SIP-0003 sub-seed compartment rather than the account's primary Root Wallet.
pub(crate) fn active_compartment_is_sub_seed() -> bool {
    dioxus::core::Runtime::try_current().is_some()
        && SCRUPLE_WALLET
            .resolve()
            .active_compartment()
            .peek()
            .is_sub_seed()
}

/// Hydrate the active user's own `kind:10022` tip config after relays connect and attach
/// the live `kind:9322` incoming tip subscription (strictly Root Wallet only).
pub(crate) async fn hydrate_my_tip_config_and_start_live_sub(owner_pubkey: String) {
    if active_compartment_is_sub_seed() {
        return;
    }
    let session_gen = auth_store::session_generation();
    let _ = relay::wait_for_user_relays(Duration::from_secs(8), "scruple_tips_init").await;
    if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
        return;
    }
    if let Ok(Some(cfg)) = fetch_tip_config(&owner_pubkey, true).await
        && auth_store::session_current(session_gen)
    {
        SCRUPLE_WALLET.resolve().my_tip_config().set(Some(cfg));
    }
    if auth_store::session_current(session_gen) {
        start_live_tip_subscription(owner_pubkey, session_gen).await;
    }
}

async fn start_live_tip_subscription(my_pk_hex: String, session_gen: u64) {
    if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
        return;
    }
    let Ok(my_pk) = PublicKey::parse(&my_pk_hex) else {
        return;
    };
    let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone() else {
        return;
    };

    let sub_gen = LIVE_TIP_SUB_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let since_ts = Timestamp::from(crate::platform::timestamp::now_secs().saturating_sub(60));
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(my_pk)
        .since(since_ts);

    let is_stale = subscription_manager::stale_check(move || {
        !auth_store::session_current(session_gen)
            || LIVE_TIP_SUB_GEN.load(Ordering::SeqCst) != sub_gen
    });

    let my_pk_cb = my_pk_hex.clone();
    let on_event = subscription_manager::on_event(move |ev: &Event| {
        if ev.kind.as_u16() != KIND_SCRUPLE_TIP {
            return;
        }
        if let Ok(parsed) = parse_tip_event(ev)
            && parsed.recipient_pubkey == my_pk_cb
        {
            if let Some(cfg) = peek_tip_config(&my_pk_cb) {
                super::verifier::enqueue_mode2_tip_verification(&[(ev.clone(), cfg)]);
            }
            if !active_compartment_is_sub_seed()
                && SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim
            {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "scruple_live_tip_claim",
                    async {
                        let _ = fetch_and_claim_incoming_tips().await;
                    },
                );
            }
        }
    });

    let mut spawned: Vec<SpawnedSubscription> = Vec::new();
    match subscription_manager::spawn_subscription_forever(
        client.clone(),
        SubTarget::Auto(filter.clone()),
        None,
        is_stale.clone(),
        on_event.clone(),
    )
    .await
    {
        Ok(sub) => spawned.push(sub),
        Err(e) => {
            log::debug!("Scruple live kind:9322 Auto subscription deferred: {e}");
        }
    }

    // Honor custom `kind:10022` `relay` tags on live subscriptions (`P1-7`) in addition to
    // NIP-65 READ relays so tips published solely to custom tip relays arrive immediately.
    let raw_custom_relays: Vec<String> = SCRUPLE_WALLET
        .resolve()
        .my_tip_config()
        .peek()
        .as_ref()
        .map(|cfg| cfg.relays.clone())
        .unwrap_or_else(|| SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone());
    let custom_relays = prepare_custom_tip_relays(&client, &raw_custom_relays).await;
    if !custom_relays.is_empty() {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = custom_relays
            .into_iter()
            .map(|url| (url, vec![filter.clone()]))
            .collect();
        match subscription_manager::spawn_subscription_forever(
            client,
            SubTarget::Targeted(targets),
            None,
            is_stale,
            on_event,
        )
        .await
        {
            Ok(sub) => spawned.push(sub),
            Err(e) => {
                log::debug!("Scruple live kind:9322 custom-relay subscription deferred: {e}");
            }
        }
    }

    if !spawned.is_empty() {
        *LIVE_TIP_SUBSCRIPTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = spawned;
    }
}

/// Queue a pubkey for debounced batched `kind:10022` fetching (used by feed/notification
/// aggregation so viewing a feed with 30 authors issues ONE batched REQ + indexer fetch).
pub fn queue_tip_config_request(pubkey_hex: String) {
    let norm = pubkey_hex.trim().to_ascii_lowercase();
    if norm.len() != 64 || peek_tip_config(&norm).is_some() {
        return;
    }
    let now_secs = crate::platform::timestamp::now_secs();
    if TIP_CONFIG_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&norm)
        .is_some_and(|&until| now_secs < until)
    {
        return;
    }

    let should_spawn = {
        let mut q = TIP_CONFIG_BATCH_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.pending.insert(norm);
        if !q.scheduled {
            q.scheduled = true;
            true
        } else {
            false
        }
    };

    if should_spawn {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "scruple_tip_config_batch",
            async move {
                loop {
                    crate::platform::timer::sleep_ms(TIP_CONFIG_BATCH_DEBOUNCE_MS).await;
                    if !auth_store::session_current(session_gen) {
                        // Logout's own `clear_tip_session_caches()` clears the outgoing session's
                        // queue; never wipe a newer session's pending tip-config batch or flag.
                        return;
                    }
                    let batch: Vec<String> = {
                        let mut q = TIP_CONFIG_BATCH_QUEUE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if q.pending.is_empty() {
                            q.scheduled = false;
                            return;
                        }
                        let mut out = Vec::with_capacity(q.pending.len().min(50));
                        for pk in q.pending.iter().take(50).cloned().collect::<Vec<_>>() {
                            q.pending.remove(&pk);
                            out.push(pk);
                        }
                        out
                    };
                    let _ = fetch_tip_configs_batch(&batch).await;
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                }
            },
        );
    }
}

/// Fetch `kind:10022` Scruple Tip Configurations for up to 50 authors in one batched
/// query across connected relays AND DISCOVERY indexers.
pub async fn fetch_tip_configs_batch(
    pubkeys_hex: &[String],
) -> Result<HashMap<String, ScrupleTipConfig>, String> {
    let mut parsed_pks = Vec::new();
    let mut requested = HashSet::new();
    for raw in pubkeys_hex {
        let norm = raw.trim().to_ascii_lowercase();
        if let Ok(pk) = PublicKey::parse(&norm)
            && requested.insert(norm)
        {
            parsed_pks.push(pk);
        }
    }
    if parsed_pks.is_empty() {
        return Ok(HashMap::new());
    }

    let filter = Filter::new()
        .authors(parsed_pks)
        .kind(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG))
        .limit(requested.len().saturating_mul(2).max(10));

    let mut all_events: Vec<Event> = nostr_client::fetch(filter.clone(), FetchProfile::Fast)
        .await
        .unwrap_or_default();

    if let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone()
        && let Ok(idx_events) =
            relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(4)).await
    {
        all_events.extend(idx_events);
    }

    let mut best: HashMap<String, ScrupleTipConfig> = HashMap::new();
    for ev in &all_events {
        let Ok(cfg) = parse_tip_config(ev) else {
            continue;
        };
        let key = cfg.nostr_pubkey.clone();
        let replace = match best.get(&key) {
            None => true,
            Some(prev) => {
                cfg.created_at > prev.created_at
                    || (cfg.created_at == prev.created_at && cfg.event_id < prev.event_id)
            }
        };
        if replace {
            best.insert(key, cfg);
        }
    }

    let now_secs = crate::platform::timestamp::now_secs();
    {
        let mut neg = TIP_CONFIG_NEGATIVE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if neg.len() > 512 {
            neg.retain(|_, until| *until > now_secs);
        }
        for pk in &requested {
            if !best.contains_key(pk) {
                neg.insert(pk.clone(), now_secs.saturating_add(TIP_CONFIG_NEGATIVE_COOLDOWN_SECS));
            } else {
                neg.remove(pk);
            }
        }
    }

    for cfg in best.values() {
        cache_tip_config(cfg.clone());
    }
    Ok(best)
}

/// Fetch a user's replaceable `kind:10022` Scruple Tip Configuration across BOTH
/// connected relays (`nostr_client::fetch`) AND DISCOVERY indexers (`relay::nip65`),
/// caching the newest valid event in `SCRUPLE_TIP_CONFIG_CACHE`.
pub async fn fetch_tip_config(
    pubkey_hex: &str,
    force_refresh: bool,
) -> Result<Option<ScrupleTipConfig>, String> {
    let norm = pubkey_hex.trim().to_ascii_lowercase();
    if !force_refresh
        && let Some(cached) = peek_tip_config(&norm)
    {
        return Ok(Some(cached));
    }
    let pk = PublicKey::parse(&norm).map_err(|e| format!("Invalid pubkey '{norm}': {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG))
        .limit(5);

    let mut events = Vec::new();
    let mut any_fetch_ok = false;
    let mut last_err: Option<String> = None;

    match nostr_client::fetch(filter.clone(), FetchProfile::Fast).await {
        Ok(main_events) => {
            any_fetch_ok = true;
            events.extend(main_events);
        }
        Err(e) => {
            last_err = Some(e.to_string());
        }
    }

    if let Some(client) = nostr_client::get_client() {
        match relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(4))
            .await
        {
            Ok(idx_events) => {
                any_fetch_ok = true;
                events.extend(idx_events);
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    let newest = events
        .iter()
        .filter_map(|ev| parse_tip_config(ev).ok())
        .max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| b.event_id.cmp(&a.event_id))
        });

    if let Some(cfg) = newest {
        TIP_CONFIG_NEGATIVE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm);
        cache_tip_config(cfg.clone());
        return Ok(Some(cfg));
    }

    if !any_fetch_ok {
        return Err(last_err.unwrap_or_else(|| {
            "Failed to query relays and indexers for kind:10022 tip config".to_string()
        }));
    }

    let until = crate::platform::timestamp::now_secs()
        .saturating_add(TIP_CONFIG_NEGATIVE_COOLDOWN_SECS);
    TIP_CONFIG_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(norm, until);
    Ok(None)
}

/// Publish (or update) the active account's replaceable `kind:10022` Scruple Tip Configuration.
///
/// Merges any remote `pubkey` + `pubkey_prev` tags from an existing `kind:10022` so
/// publishing from a fresh device never clobbers rotated keys, persists the config digest
/// in `ScruplePrefsData`, and advertises to BOTH user WRITE relays AND DISCOVERY indexers.
pub async fn publish_my_tip_config(
    custom_relays: Option<Vec<String>>,
) -> Result<ScrupleTipConfig, String> {
    if active_compartment_is_sub_seed() {
        return Err(
            "Switch back to your Root Wallet before publishing your Nostr kind:10022 tip configuration."
                .to_string(),
        );
    }
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer not ready; sign in to publish kind:10022".to_string());
    }
    let Some(my_pk) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Err("Not signed in".to_string());
    };

    let (active_pk, local_all_pks, mints) = {
        let snap = match call_scruple_engine(ScrupleWorkerRequest::EnsureFreshAndSnapshot {
            owner_pubkey: my_pk.clone(),
        })
        .await
        {
            ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
            } => snap,
            _ => {
                return Err(
                    "Initialize your Scruple wallet before enabling Scruple Tips".to_string(),
                );
            }
        };
        if snap.subseed_index.is_some() || snap.storage_namespace.is_some() {
            return Err(
                "Switch back to your Root Wallet before publishing your Nostr kind:10022 tip configuration."
                    .to_string(),
            );
        }
        let mints: Vec<ScrupleMintEntry> = snap
            .federations
            .iter()
            .filter_map(|b| {
                b.guardian_urls.first().map(|u| ScrupleMintEntry {
                    fed_id: b.federation_id.clone(),
                    gateway_url: u.clone(),
                })
            })
            .collect();
        (snap.tip_sqisign_pk.clone(), snap.all_tip_sqisign_pks.clone(), mints)
    };
    if mints.is_empty() {
        return Err(
            "Join at least one Scruple federation before publishing tip config".to_string(),
        );
    }

    // Fetch existing remote `kind:10022` first so we preserve historical `pubkey` / `pubkey_prev`.
    // Fail closed on relay/indexer fetch errors so transient failures never overwrite rotated keys.
    let remote_existing = fetch_tip_config(&my_pk, true)
        .await
        .map_err(|e| format!("Failed to fetch existing kind:10022 before update: {e}"))?;
    let mut merged_prev_pks: Vec<String> = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .prev_tip_pks
        .clone();
    for pk in local_all_pks {
        if !pk.eq_ignore_ascii_case(&active_pk)
            && !merged_prev_pks.iter().any(|p| p.eq_ignore_ascii_case(&pk))
        {
            merged_prev_pks.push(pk);
        }
    }
    if let Some(ref remote) = remote_existing {
        for cand in std::iter::once(&remote.active_sqisign_pk).chain(remote.prev_sqisign_pks.iter())
        {
            if !cand.eq_ignore_ascii_case(&active_pk)
                && !merged_prev_pks
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(cand))
            {
                merged_prev_pks.push(cand.clone());
            }
        }
    }

    let relays = match custom_relays {
        Some(list) => {
            let list_clone = list.clone();
            let prev_clone = merged_prev_pks.clone();
            update_scruple_prefs(move |prefs| {
                prefs.tip_relays = list_clone;
                prefs.prev_tip_pks = prev_clone;
                prefs.tips_enabled = true;
            });
            list
        }
        None => {
            let prev_clone = merged_prev_pks.clone();
            update_scruple_prefs(move |prefs| {
                prefs.prev_tip_pks = prev_clone;
                prefs.tips_enabled = true;
            });
            SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone()
        }
    };

    let sig = config_signature(&active_pk, &merged_prev_pks, &mints, &relays);
    let persisted_sig = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .last_published_tip_config_sig
        .clone();
    let existing_same = {
        let last = LAST_PUBLISHED_CONFIG_SIG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        last.as_deref() == Some(sig.as_str()) || persisted_sig.as_deref() == Some(sig.as_str())
    };
    if existing_same
        && let Some(cached) = SCRUPLE_WALLET
            .resolve()
            .my_tip_config()
            .peek()
            .clone()
            .or(remote_existing)
    {
        SCRUPLE_WALLET
            .resolve()
            .my_tip_config()
            .set(Some(cached.clone()));
        return Ok(cached);
    }

    let tags = build_tip_config_tags(&active_pk, &merged_prev_pks, &mints, &relays)?;
    let builder = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "").tags(tags);
    let event = publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign kind:10022 tip config: {e}"))?;

    // Confirm NIP-20 `OK` on at least one relay via `enqueue_and_await` with bounded retry
    // backoff (`P1-7`), and advertise to DISCOVERY indexers so senders on any relay set find it.
    let mut last_pub_err = None;
    for (attempt, delay_ms) in [0u32, 500, 1500].into_iter().enumerate() {
        if delay_ms > 0 {
            crate::platform::timer::sleep_ms(delay_ms).await;
        }
        match publish_queue::enqueue_and_await(
            event.clone(),
            QueueEventType::Other("scruple".to_string()),
            None,
            HashMap::new(),
        )
        .await
        {
            Ok(_) => {
                last_pub_err = None;
                break;
            }
            Err(e) => {
                log::warn!(
                    "kind:10022 publish attempt {} failed: {e}",
                    attempt.saturating_add(1)
                );
                last_pub_err = Some(e);
            }
        }
    }
    let indexer_client = nostr_client::NOSTR_CLIENT.peek().clone();
    let mut indexer_ok = false;
    if let Some(client) = indexer_client
        && relay::nip65::publish_event_to_indexers(&client, &event)
            .await
            .is_ok()
    {
        indexer_ok = true;
    }
    if let Some(err) = last_pub_err
        && !indexer_ok
    {
        return Err(format!(
            "Failed to confirm kind:10022 tip config publish on relays: {err}"
        ));
    }

    let cfg = parse_tip_config(&event)?;
    *LAST_PUBLISHED_CONFIG_SIG
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(sig.clone());
    update_scruple_prefs(move |prefs| {
        prefs.last_published_tip_config_sig = Some(sig);
    });
    cache_tip_config(cfg.clone());
    SCRUPLE_WALLET
        .resolve()
        .my_tip_config()
        .set(Some(cfg.clone()));

    // Refresh live `kind:9322` subscription so newly added custom `kind:10022` relays attach immediately.
    let session_gen = auth_store::session_generation();
    start_live_tip_subscription(my_pk, session_gen).await;
    Ok(cfg)
}

/// Structured outcome of publishing Scruple receiving targets to Nostr
/// (NIP-A3 `kind:10133` L1 address and/or `kind:10022` instant eCash tip config).
/// Never modifies `kind:0` profile metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleProfilePublishResult {
    pub l1_nipa3_address: Option<String>,
    pub ecash_10022_mints: Option<usize>,
    pub warnings: Vec<String>,
}

/// Publish the signed-in user's Scruple L1 receiving address (`xsl1p…`) via
/// canonical NIP-A3 `kind:10133` (`["payto", "scruple", "xsl1p..."]`) using safe
/// read-modify-write across local DB, DISCOVERY indexers, and outbox relays.
///
/// Strictly adheres to `/home/patrick/nips/A3.md` and never writes non-standard
/// fields to `kind:0`.
pub async fn publish_my_l1_payto_address(address: &str) -> Result<String, String> {
    if active_compartment_is_sub_seed() {
        return Err(
            "Switch back to your Root Wallet before publishing your public NIP-A3 Scruple L1 address."
                .to_string(),
        );
    }
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to publish your Scruple address".to_string());
    }
    let trimmed = address.trim();
    let stripped = trimmed
        .strip_prefix("scruple:")
        .or_else(|| trimmed.strip_prefix("SCRUPLE:"))
        .unwrap_or(trimmed)
        .trim();
    match nostrblue_protocol::scruple_tips::parse_scruple_l1_address(stripped) {
        Ok((hrp, _, _)) if hrp == "xsl" => {}
        Ok((hrp, _, _)) => {
            return Err(format!(
                "Unsupported Scruple network address '{hrp}' (mainnet xsl1p… / xsl1z… required)"
            ));
        }
        Err(_) => {
            return Err("Invalid Scruple L1 address format (expected xsl1p… / xsl1z…)".to_string());
        }
    }
    let canonical = stripped.to_ascii_lowercase();
    crate::utils::nips::nipa3::upsert_payment_target("scruple", &canonical).await?;
    update_scruple_prefs(|p| p.last_published_l1_payto_address = Some(canonical.clone()));
    Ok(canonical)
}

/// Publish selected Scruple Nostr receiving standards in one action:
/// - `publish_nipa3_l1`: NIP-A3 `kind:10133` (`["payto", "scruple", "xsl1p..."]`)
/// - `publish_ecash_10022`: Replaceable `kind:10022` Scruple Tips config
///
/// Succeeds if at least one selected target publishes, returning any secondary
/// error in `warnings`.
pub async fn publish_my_scruple_profile(
    publish_nipa3_l1: bool,
    publish_ecash_10022: bool,
    l1_address_override: Option<&str>,
) -> Result<ScrupleProfilePublishResult, String> {
    if active_compartment_is_sub_seed() {
        return Err(
            "Switch back to your Root Wallet before publishing Nostr receiving addresses."
                .to_string(),
        );
    }
    if !publish_nipa3_l1 && !publish_ecash_10022 {
        return Err("Select at least one Scruple receiving option to publish".to_string());
    }

    let mut out = ScrupleProfilePublishResult::default();
    let mut hard_errors: Vec<String> = Vec::new();

    if publish_nipa3_l1 {
        let addr_opt = l1_address_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| SCRUPLE_WALLET.resolve().current_l1_address().peek().clone());
        match addr_opt {
            Some(addr) => match publish_my_l1_payto_address(&addr).await {
                Ok(canonical) => out.l1_nipa3_address = Some(canonical),
                Err(e) => hard_errors.push(format!("NIP-A3 L1: {e}")),
            },
            None => hard_errors.push(
                "NIP-A3 L1: initialize Scruple wallet first to derive an L1 address".to_string(),
            ),
        }
    }

    if publish_ecash_10022 {
        match publish_my_tip_config(None).await {
            Ok(cfg) => out.ecash_10022_mints = Some(cfg.mints.len()),
            Err(e) => hard_errors.push(format!("eCash Tips (kind:10022): {e}")),
        }
    }

    if out.l1_nipa3_address.is_none() && out.ecash_10022_mints.is_none() {
        return Err(hard_errors.join(" · "));
    }
    out.warnings = hard_errors;
    Ok(out)
}

/// Reactive read of the signed-in user's currently cached NIP-A3 `kind:10133`
/// `"scruple"` L1 receiving address (tracks `PAYTO_TARGETS_VERSION`).
pub fn get_own_nipa3_scruple_address_tracked() -> Option<String> {
    let _ver = *crate::stores::payto_targets_cache::PAYTO_TARGETS_VERSION.read();
    let my_pk = auth_store::get_pubkey()?.trim().to_ascii_lowercase();
    crate::stores::payto_targets_cache::peek_targets(&my_pk)?
        .into_iter()
        .find(|t| t.payto_type == "scruple")
        .map(|t| t.address)
}

/// Force-refresh both the signed-in user's NIP-A3 `kind:10133` payment targets
/// and replaceable `kind:10022` Scruple Tip config from relays & indexers.
pub async fn refresh_own_scruple_profile_status() {
    let Some(my_pk) = auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase()) else {
        return;
    };
    let (_, tip_cfg_res) = futures::future::join(
        crate::stores::payto_targets_cache::refresh_targets(my_pk.clone()),
        fetch_tip_config(&my_pk, true),
    )
    .await;
    if let Ok(Some(cfg)) = tip_cfg_res {
        SCRUPLE_WALLET.resolve().my_tip_config().set(Some(cfg));
    }
}

/// Parameters for sending a `kind:9322` Scruple Tip.
#[derive(Clone, Debug)]
pub struct SendScrupleTipRequest {
    pub recipient_pubkey: String,
    pub amount_grains: u64,
    pub comment: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    /// When true, sign `kind:9322` with a fresh ephemeral Nostr keypair for sender privacy.
    pub anonymous: bool,
    /// Optional explicit federation override; otherwise picks a shared funded federation.
    pub federation_id: Option<String>,
}

/// Outcome of sending a `kind:9322` Scruple Tip.
#[derive(Clone, Debug)]
pub struct SendScrupleTipResult {
    pub amount_grains: u64,
}

/// Resolve delivery relays for a recipient: their `kind:10022` `relay` tags, falling back
/// to their NIP-65 `kind:10002` read relays via DISCOVERY indexers.
async fn resolve_recipient_tip_relays(config: &ScrupleTipConfig) -> Vec<String> {
    if !config.relays.is_empty() {
        let valid: Vec<String> = config
            .relays
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| relay::coverage::is_connectable_relay_url(r))
            .collect();
        if !valid.is_empty() {
            return valid;
        }
    }
    if let Ok(pk) = PublicKey::parse(&config.nostr_pubkey)
        && let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone()
        && let Ok(events) = relay::nip65::fetch_events_from_indexers(
            &client,
            Filter::new().author(pk).kind(Kind::RelayList).limit(5),
            Duration::from_secs(4),
        )
        .await
        && let Some(ev) = events
            .into_iter()
            .filter(|e| e.kind == Kind::RelayList && e.pubkey == pk && e.verify().is_ok())
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let read_relays: Vec<String> = relay::nip65::parse_relay_list_event(&ev)
            .into_iter()
            .filter(|r| r.read && relay::coverage::is_connectable_relay_url(&r.url))
            .map(|r| r.url)
            .collect();
        if !read_relays.is_empty() {
            return read_relays;
        }
    }
    Vec::new()
}

/// Create a context-bound P2PK-locked SIP-0002 note and publish a `kind:9322` Scruple Tip.
///
/// Runs inside a detached root task (`P0-24`) so closing `ZapModal` mid-STARK-prove or
/// mid-publish NEVER cancels the swap or skips persisting/publishing `kind:9322`.
pub async fn send_scruple_tip(req: SendScrupleTipRequest) -> Result<SendScrupleTipResult, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_send_tip", async move {
        if req.amount_grains == 0 {
            return Err("Tip amount must be greater than 0 grains".to_string());
        }
        if !req.anonymous && !*nostr_client::HAS_SIGNER.peek() {
            return Err("Sign in to send a public Scruple tip (or toggle Anonymous)".to_string());
        }

        let recipient_hex = req.recipient_pubkey.trim().to_ascii_lowercase();
        let target_lock_key = format!(
            "{}:{}",
            recipient_hex,
            req.target_event_id.as_deref().unwrap_or("")
        );
        let _in_flight = InFlightTargetGuard::try_acquire(target_lock_key)?;

        let config = fetch_tip_config(&recipient_hex, false)
            .await?
            .ok_or_else(|| {
                "Recipient has not published a kind:10022 Scruple Tip Configuration yet".to_string()
            })?;

        let receiver_pk_bytes: [u8; PK_LEN] = hex::decode(&config.active_sqisign_pk)
            .map_err(|e| format!("Invalid recipient SQIsign pubkey: {e}"))?
            .try_into()
            .map_err(|_| "Recipient SQIsign pubkey must be 83 bytes".to_string())?;

        // Determine signing pubkey upfront so context_hash binds the exact `.pubkey` of `kind:9322`.
        let ephemeral_keys = if req.anonymous {
            Some(Keys::generate())
        } else {
            None
        };
        let sender_pubkey_hex = match &ephemeral_keys {
            Some(k) => k.public_key().to_hex(),
            None => auth_store::get_pubkey()
                .map(|s| s.to_ascii_lowercase())
                .ok_or_else(|| "Not signed in".to_string())?,
        };

        let mut salt = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let salt_hex = hex::encode(salt);
        let context_hash = compute_tip_context_hash(
            &sender_pubkey_hex,
            &recipient_hex,
            req.target_event_id.as_deref(),
            req.target_coordinate.as_deref(),
        )?;
        let secret = derive_context_note_secret(&context_hash, 0, &salt);

        let recovery_tip_id = format!("scruple_tip_{}", uuid::Uuid::new_v4());
        let now_secs = crate::platform::timestamp::now_secs();

        let _op = acquire_operation("Proving STARK & sending Scruple tip…").await;
        let (send_res, gateway_hint, unsent_rec) = {
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during Scruple tip send".to_string());
            }
            let owner_pk = auth_store::get_pubkey()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or_else(|| "Initialize your Scruple wallet first".to_string())?;
            let snap = match call_scruple_engine(ScrupleWorkerRequest::EnsureFreshAndSnapshot {
                owner_pubkey: owner_pk,
            })
            .await
            {
                ScrupleWorkerOutcome::Ok {
                    response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(s) },
                } => s,
                _ => return Err("Initialize your Scruple wallet first".to_string()),
            };

            // Choose a shared federation listed in recipient's `kind:10022` that has sufficient balance.
            let balances = &snap.federations;
            let chosen = if let Some(ref explicit_fed) = req.federation_id {
                let norm = explicit_fed.trim().to_ascii_lowercase();
                if !config.accepts_federation(&norm) {
                    return Err(
                        "Selected federation is not accepted by recipient's kind:10022".to_string(),
                    );
                }
                balances
                    .iter()
                    .find(|b| b.federation_id == norm)
                    .cloned()
                    .ok_or_else(|| "Selected federation is not joined in your wallet".to_string())?
            } else {
                balances
                    .iter()
                    .filter(|b| {
                        config.accepts_federation(&b.federation_id)
                            && req.amount_grains > b.swap_fee_grains
                            && b.unspent_grains >= req.amount_grains.saturating_add(b.swap_fee_grains)
                    })
                    .max_by_key(|b| b.unspent_grains)
                    .cloned()
                    .ok_or_else(|| {
                        "No shared funded Scruple federation matches recipient's kind:10022 mints (or amount <= swap fee)"
                            .to_string()
                    })?
            };

            if req.amount_grains <= chosen.swap_fee_grains {
                return Err(format!(
                    "Tip amount ({} grains) must exceed federation swap fee ({} grains)",
                    req.amount_grains, chosen.swap_fee_grains
                ));
            }

            let token_memo = truncate_utf8_bytes(&req.comment, MAX_MEMO_LEN);
            let resp = call_scruple_engine_result(
                ScrupleWorkerRequest::SendEcashP2pk {
                    fed_id_hex: Some(chosen.federation_id.clone()),
                    default_federation_id: None,
                    amount_grains: req.amount_grains,
                    receiver_pk_hex: hex::encode(receiver_pk_bytes),
                    locktime: 0, // irrevocable tip
                    secret_override_hex: Some(hex::encode(secret)),
                    memo: token_memo,
                },
                |s| {
                    if auth_store::session_current(session_gen) {
                        apply_snapshot_to_signals(s);
                    }
                },
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;

            let (res, mut latest_snap) = match resp {
                ScrupleWorkerResponse::SendResultWithSnapshot { result, snapshot } => {
                    (result, snapshot)
                }
                _ => return Err("Unexpected response sending Scruple tip".to_string()),
            };

            // Enrich the send activity record with the recipient's Nostr pubkey for Activity UI.
            if let ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(s) },
            } = call_scruple_engine(ScrupleWorkerRequest::RecordActivityDedup {
                record: EcashTxRecord {
                    id: format!("send:{}", res.request_id),
                    kind: EcashTxKind::SendTip,
                    fed_id_hex: res.fed_id_hex.clone(),
                    amount_grains: res.amount_grains,
                    fee_grains: res.fee_grains,
                    timestamp: now_secs,
                    memo: req.comment.clone(),
                    reference: Some(res.request_id.clone()),
                    counterparty_pubkey: Some(recipient_hex.clone()),
                },
            })
            .await
            {
                latest_snap = s;
            }

            // CRITICAL FUND SAFETY (B12 + P1-7): Persist the P2PK-locked `scashA...` tip token
            // inside the ENCRYPTED eCash vault IMMEDIATELY after federation minting and BEFORE
            // signing/enqueuing `kind:9322`, so a signing prompt dismissal, crash, or relay error
            // never loses the minted irrevocable tip token or leaks it into plaintext storage.
            let gateway_hint = config
                .gateway_for_federation(&res.fed_id_hex)
                .map(str::to_string);
            let rec = StoredUnsentTipRecord {
                id: recovery_tip_id.clone(),
                recipient_pubkey: recipient_hex.clone(),
                fed_id: res.fed_id_hex.clone(),
                amount_grains: req.amount_grains,
                comment: req.comment.clone(),
                token: res.token.clone(),
                salt_hex: Some(salt_hex.clone()),
                gateway_url: gateway_hint.clone(),
                locktime: 0,
                anonymous: req.anonymous,
                created_at: now_secs,
                last_error: "Pending relay publish".to_string(),
                target_event_id: req.target_event_id.clone(),
                target_coordinate: req.target_coordinate.clone(),
                target_kind: req.target_kind,
            };
            if let ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(s) },
            } = call_scruple_engine(ScrupleWorkerRequest::UpsertStoredUnsentTip {
                record: rec.clone(),
            })
            .await
            {
                latest_snap = s;
            }

            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(*latest_snap);
            }
            (res, gateway_hint, rec)
        };

        // Record our newly minted note commitments as federation-verified for live feed totals.
        if let Ok(decoded_tok) =
            nostrblue_protocol::scruple_tips::decode_scash_token_offline(&send_res.token)
        {
            let cms: Vec<[u8; 32]> = decoded_tok
                .notes
                .iter()
                .filter_map(|n| n.commitment(&decoded_tok.fed_id).ok())
                .collect();
            if !cms.is_empty() {
                super::signals::record_verified_tip_commitments(&cms);
            }
        }

        let target_relays = resolve_recipient_tip_relays(&config).await;
        let first_relay_hint = target_relays.first().map(String::as_str);

        let tags = build_tip_tags(&ScrupleTipTagParams {
            scash_token: &send_res.token,
            salt_hex: Some(&salt_hex),
            recipient_pubkey: &recipient_hex,
            fed_id: &send_res.fed_id_hex,
            gateway_url: gateway_hint.as_deref(),
            amount_grains: req.amount_grains,
            target_event_id: req.target_event_id.as_deref(),
            target_relay_hint: first_relay_hint,
            target_coordinate: req.target_coordinate.as_deref(),
            target_kind: req.target_kind,
        })?;
        let builder = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), req.comment).tags(tags);

        let publish_res: Result<(), String> = if let Some(keys) = ephemeral_keys {
            match builder.finalize(&keys) {
                Ok(signed) => {
                    publish_queue::enqueue_to_relays_and_outbox(
                        signed,
                        QueueEventType::Other("scruple".to_string()),
                        &target_relays,
                    )
                    .await;
                    Ok(())
                }
                Err(e) => Err(format!("Failed to sign anonymous tip event ({e})")),
            }
        } else {
            publish_queue::enqueue_builder_to_relays_and_outbox(
                builder,
                QueueEventType::Other("scruple".to_string()),
                &target_relays,
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("Failed to publish kind:9322 Scruple tip ({e})"))
        };

        match publish_res {
            Ok(()) => {
                if auth_store::session_current(session_gen) {
                    let _cleanup_op = acquire_operation("Finalizing sent Scruple tip…").await;
                    if auth_store::session_current(session_gen)
                        && let ScrupleWorkerOutcome::Ok {
                            response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
                        } = call_scruple_engine(ScrupleWorkerRequest::RemoveStoredUnsentTip {
                            id: recovery_tip_id,
                        })
                        .await
                        && auth_store::session_current(session_gen)
                    {
                        apply_snapshot_to_signals(*snap);
                    }
                }
                Ok(SendScrupleTipResult {
                    amount_grains: send_res.amount_grains,
                })
            }
            Err(err) => {
                let mut updated = unsent_rec;
                updated.last_error = err.clone();
                if auth_store::session_current(session_gen) {
                    let _upsert_op = acquire_operation("Saving stranded Scruple tip…").await;
                    if auth_store::session_current(session_gen)
                        && let ScrupleWorkerOutcome::Ok {
                            response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
                        } = call_scruple_engine(ScrupleWorkerRequest::UpsertStoredUnsentTip {
                            record: updated,
                        })
                        .await
                        && auth_store::session_current(session_gen)
                    {
                        apply_snapshot_to_signals(*snap);
                    }
                }
                Err(format!(
                    "{err}. Your P2PK tip token was saved encrypted in Scruple Wallet for safe retry."
                ))
            }
        }
    })
    .await
}

/// Retry publishing a stranded B12 unsent `kind:9322` Scruple tip from encrypted vault storage.
pub async fn retry_publish_unsent_tip(id: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let tip = match call_scruple_engine_result(
        ScrupleWorkerRequest::GetStoredUnsentTip { id: id.to_string() },
        |snap| {
            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(snap);
            }
        },
    )
    .await
    .map_err(|e| e.to_string())?
    {
        ScrupleWorkerResponse::StoredUnsentTip { record } => record,
        _ => return Err("Stranded tip not found".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed while retrying tip".to_string());
    }

    let target_relays = match fetch_tip_config(&tip.recipient_pubkey, false).await {
        Ok(Some(cfg)) => resolve_recipient_tip_relays(&cfg).await,
        _ => Vec::new(),
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed while retrying tip".to_string());
    }
    let first_relay_hint = target_relays.first().map(String::as_str);

    // For anonymous retries with a fresh ephemeral key, omit `salt` so context binding does not mismatch.
    let salt_for_tags = if tip.anonymous {
        None
    } else {
        tip.salt_hex.as_deref()
    };
    let tags = build_tip_tags(&ScrupleTipTagParams {
        scash_token: &tip.token,
        salt_hex: salt_for_tags,
        recipient_pubkey: &tip.recipient_pubkey,
        fed_id: &tip.fed_id,
        gateway_url: tip.gateway_url.as_deref(),
        amount_grains: tip.amount_grains,
        target_event_id: tip.target_event_id.as_deref(),
        target_relay_hint: first_relay_hint,
        target_coordinate: tip.target_coordinate.as_deref(),
        target_kind: tip.target_kind,
    })?;
    let builder = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), tip.comment.clone()).tags(tags);

    if tip.anonymous {
        let keys = Keys::generate();
        let signed = builder
            .finalize(&keys)
            .map_err(|e| format!("Failed to sign anonymous retry tip: {e}"))?;
        publish_queue::enqueue_to_relays_and_outbox(
            signed,
            QueueEventType::Other("scruple".to_string()),
            &target_relays,
        )
        .await;
    } else {
        if !*nostr_client::HAS_SIGNER.peek() {
            return Err("Signer not ready; sign in to publish tip".to_string());
        }
        publish_queue::enqueue_builder_to_relays_and_outbox(
            builder,
            QueueEventType::Other("scruple".to_string()),
            &target_relays,
        )
        .await
        .map_err(|e| format!("Failed to publish stranded tip: {e}"))?;
    }

    if auth_store::session_current(session_gen) {
        let _op = acquire_operation("Clearing retried Scruple tip…").await;
        if auth_store::session_current(session_gen)
            && let ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
            } = call_scruple_engine(ScrupleWorkerRequest::RemoveStoredUnsentTip {
                id: id.to_string(),
            })
            .await
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snap);
        }
    }
    Ok(())
}

/// Reclaim a stranded P2PK tip via `P2pkWitness::Refund` if it carries an elapsed `locktime > 0`.
pub async fn reclaim_unsent_tip_refund(id: &str) -> Result<u64, String> {
    let session_gen = auth_store::session_generation();
    let tip = match call_scruple_engine_result(
        ScrupleWorkerRequest::GetStoredUnsentTip { id: id.to_string() },
        |snap| {
            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(snap);
            }
        },
    )
    .await
    .map_err(|e| e.to_string())?
    {
        ScrupleWorkerResponse::StoredUnsentTip { record } => record,
        _ => return Err("Stranded tip not found".to_string()),
    };
    if tip.locktime == 0 {
        return Err(
            "This tip is irrevocable (no refund locktime). Retry publishing to Nostr or copy the token to send directly to the recipient."
                .to_string(),
        );
    }
    let note = super::init::reclaim_expired_p2pk_token(&tip.token).await?;
    if auth_store::session_current(session_gen) {
        let _op = acquire_operation("Clearing reclaimed Scruple tip…").await;
        if auth_store::session_current(session_gen)
            && let ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
            } = call_scruple_engine(ScrupleWorkerRequest::RemoveStoredUnsentTip {
                id: id.to_string(),
            })
            .await
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snap);
        }
    }
    Ok(note.amount)
}

/// Retrieve the raw `scashA...` token string for a stranded unsent tip from the encrypted vault
/// (for manual delivery).
pub async fn get_unsent_tip_token(id: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    match call_scruple_engine_result(
        ScrupleWorkerRequest::GetStoredUnsentTip { id: id.to_string() },
        |snap| {
            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(snap);
            }
        },
    )
    .await
    .map_err(|e| e.to_string())?
    {
        ScrupleWorkerResponse::StoredUnsentTip { record } => Ok(record.token.clone()),
        _ => Err("Stranded tip not found".to_string()),
    }
}

/// Remove a stranded unsent tip entry from the encrypted vault after the user confirms manual
/// delivery or abandonment.
pub async fn dismiss_unsent_tip(id: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Dismissing stranded Scruple tip…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if let ScrupleWorkerOutcome::Ok {
        response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
    } = call_scruple_engine(ScrupleWorkerRequest::RemoveStoredUnsentTip { id: id.to_string() })
        .await
        && auth_store::session_current(session_gen)
    {
        apply_snapshot_to_signals(*snap);
    }
    Ok(())
}

fn pending_tips_storage_key(pubkey: &str) -> String {
    format!("nostr_blue_scruple_pending_tips_{pubkey}")
}

/// Hydrate persisted unclaimed/recent `PendingScrupleTip` entries into reactive store on wallet open.
pub(crate) fn load_pending_tips_into_store(pubkey: &str) {
    let key = pending_tips_storage_key(pubkey);
    let saved: Vec<PendingScrupleTip> = crate::platform::storage::get(&key).unwrap_or_default();
    if !saved.is_empty() {
        SCRUPLE_WALLET.resolve().pending_tips().set(saved);
    }
}

fn save_pending_tips(pubkey: &str, tips: &[PendingScrupleTip]) {
    let key = pending_tips_storage_key(pubkey);
    let _ = crate::platform::storage::set(&key, &tips);
}

/// Compute the highest safe persistent `tip_cursor` timestamp (`P0-9`):
/// NEVER advances past the oldest event whose status is still `Pending`, `Claiming`, or `Failed`,
/// so manual-claim users and transient mint/CORS failures never permanently lose unclaimed tips.
pub(crate) fn compute_safe_tip_cursor(
    saved_cursor: u64,
    max_seen_ts: u64,
    pending_tips: &[PendingScrupleTip],
) -> u64 {
    let min_unclaimed_ts = pending_tips
        .iter()
        .filter(|t| !matches!(t.status, PendingTipStatus::Claimed))
        .map(|t| t.created_at)
        .min();
    match min_unclaimed_ts {
        Some(min_ts) => max_seen_ts.min(min_ts.saturating_sub(1)),
        None => max_seen_ts.max(saved_cursor),
    }
}

/// Extract all per-note claim dedup keys (`nf:` -> `cm:`) and 32-byte commitments from a decoded
/// SIP-0002 token (`P1-7`: multi-note tips dedup across ALL notes, never just `notes[0]`).
pub(crate) fn extract_token_claim_keys_and_cms(
    token: &nostrblue_protocol::scruple_tips::DecodedScashToken,
) -> (Vec<String>, Vec<[u8; 32]>) {
    let mut keys = Vec::with_capacity(token.notes.len());
    let mut cms = Vec::with_capacity(token.notes.len());
    for note in &token.notes {
        if let Ok(cm) = note.commitment(&token.fed_id) {
            let nf = compute_nullifier(
                &token.fed_id,
                note.tree_id,
                &cm,
                &note.secret,
            );
            keys.push(note_claim_key(Some(&nf), &cm));
            cms.push(cm);
        }
    }
    (keys, cms)
}

fn all_notes_already_claimed(claim_keys: &[String], cms: &[[u8; 32]]) -> bool {
    if claim_keys.is_empty() {
        return true;
    }
    let claimed_set = CLAIMED_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    claim_keys.iter().enumerate().all(|(idx, k)| {
        claimed_set.contains(k) || cms.get(idx).is_some_and(is_tip_commitment_claimed)
    })
}

fn mark_tip_notes_claimed(owner_pk: &str, claim_keys: &[String], cms: &[[u8; 32]]) {
    {
        let mut claimed_set = CLAIMED_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        for k in claim_keys {
            claimed_set.insert(k.clone());
        }
    }
    if !cms.is_empty() {
        super::signals::record_verified_tip_commitments(cms);
        record_claimed_tip_commitments(Some(owner_pk), cms);
    }
}

/// Query historical `kind:9322` Nostr tips (received AND sent) during full 24-word wallet restore
/// (`P1-6`). Strictly validates against `joined_fed_ids` (NEVER auto-joins untrusted `fed_url`s!)
/// and gates `SendTip` history import on seed-to-account SQIsign key identity match.
pub(crate) async fn sweep_historical_tip_history(
    owner_pk_hex: &str,
    owned_sqisign_pks: &[String],
    joined_fed_ids: &[String],
    remote_cfg: Option<&ScrupleTipConfig>,
) -> Result<(Vec<EcashTxRecord>, bool), String> {
    let my_pk = PublicKey::parse(owner_pk_hex)
        .map_err(|e| format!("Invalid owner pubkey for tip history sweep: {e}"))?;
    let rx_filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(my_pk)
        .limit(250);
    let tx_filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .author(my_pk)
        .limit(250);

    let mut events = nostr_client::fetch(rx_filter.clone(), FetchProfile::Ui)
        .await
        .unwrap_or_default();
    events.extend(
        nostr_client::fetch(tx_filter.clone(), FetchProfile::Ui)
            .await
            .unwrap_or_default(),
    );

    let client_opt = nostr_client::NOSTR_CLIENT.peek().clone();
    let raw_custom_relays: Vec<String> = remote_cfg
        .map(|cfg| cfg.relays.clone())
        .unwrap_or_else(|| SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone());
    if let Some(ref client) = client_opt {
        let custom_relays = prepare_custom_tip_relays(client, &raw_custom_relays).await;
        if !custom_relays.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = custom_relays
                .into_iter()
                .map(|u| (u, vec![rx_filter.clone(), tx_filter.clone()]))
                .collect();
            if let Ok(extra) =
                nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Ui).await
            {
                events.extend(extra);
            }
        }
    }
    if let Some(client) = client_opt {
        if let Ok(idx_rx) =
            relay::nip65::fetch_events_from_indexers(&client, rx_filter, Duration::from_secs(4))
                .await
        {
            events.extend(idx_rx);
        }
        if let Ok(idx_tx) =
            relay::nip65::fetch_events_from_indexers(&client, tx_filter, Duration::from_secs(4))
                .await
        {
            events.extend(idx_tx);
        }
    }

    let mut seen_ids = HashSet::new();
    events.retain(|ev| seen_ids.insert(ev.id));

    let mut incoming_records: Vec<EcashTxRecord> = Vec::new();
    let mut outgoing_candidates: Vec<EcashTxRecord> = Vec::new();
    let mut matched_incoming_seed = false;

    for ev in &events {
        let Ok(parsed) = parse_tip_event(ev) else {
            continue;
        };
        // CRITICAL security guardrail (`P1-6`): NEVER auto-join untrusted `fed_url` from
        // incoming `kind:9322` events — only accept events from already-joined federations!
        if !joined_fed_ids
            .iter()
            .any(|f| f.eq_ignore_ascii_case(&parsed.fed_id))
        {
            continue;
        }
        if parsed.recipient_pubkey.eq_ignore_ascii_case(owner_pk_hex) {
            let locked_to_owned = parsed.token.notes.iter().all(|n| {
                n.p2pk_lock.as_ref().is_some_and(|l| {
                    owned_sqisign_pks
                        .iter()
                        .any(|pk| pk.eq_ignore_ascii_case(&l.receiver_pk_hex()))
                })
            });
            if !locked_to_owned {
                continue;
            }
            matched_incoming_seed = true;
            incoming_records.push(EcashTxRecord {
                id: format!("tip_hist_rx:{}", parsed.event_id),
                kind: EcashTxKind::Receive,
                fed_id_hex: parsed.fed_id.clone(),
                amount_grains: parsed.total_grains,
                fee_grains: 0,
                timestamp: parsed.created_at,
                memo: if parsed.comment.trim().is_empty() {
                    "Incoming Scruple tip".to_string()
                } else {
                    parsed.comment.clone()
                },
                reference: Some(parsed.event_id.clone()),
                counterparty_pubkey: Some(parsed.sender_pubkey.clone()),
            });
        } else if parsed.sender_pubkey.eq_ignore_ascii_case(owner_pk_hex) {
            outgoing_candidates.push(EcashTxRecord {
                id: format!("tip_hist_tx:{}", parsed.event_id),
                kind: EcashTxKind::SendTip,
                fed_id_hex: parsed.fed_id.clone(),
                amount_grains: parsed.total_grains,
                fee_grains: 0,
                timestamp: parsed.created_at,
                memo: parsed.comment.clone(),
                reference: Some(parsed.event_id.clone()),
                counterparty_pubkey: Some(parsed.recipient_pubkey.clone()),
            });
        }
    }

    // Gate `SendTip` history import on seed-to-account identity match (`P1-6`): restored SQIsign
    // pubkey matches `kind:10022` `active`/`prev` OR matched >= 1 valid incoming tip.
    let cfg_matches_seed = remote_cfg.is_some_and(|cfg| {
        std::iter::once(&cfg.active_sqisign_pk)
            .chain(cfg.prev_sqisign_pks.iter())
            .any(|remote_pk| {
                owned_sqisign_pks
                    .iter()
                    .any(|mine| mine.eq_ignore_ascii_case(remote_pk))
            })
    });
    let seed_matches_account = cfg_matches_seed || matched_incoming_seed;
    let mut combined = incoming_records;
    if seed_matches_account {
        combined.extend(outgoing_candidates);
    }
    Ok((combined, seed_matches_account))
}

struct ClaimCandidate {
    tip: PendingScrupleTip,
    claim_keys: Vec<String>,
    commitments: Vec<[u8; 32]>,
    /// `Some(tree_id)` if all notes share one tree AND fit in `MAX_SWAP_INPUTS` (batchable).
    batchable_tree_id: Option<u32>,
    note_count: usize,
}

fn tip_activity_ctx(tip: &PendingScrupleTip) -> TipActivityContext {
    TipActivityContext {
        event_id: tip.event_id.clone(),
        sender_pubkey: tip.sender_pubkey.clone(),
        comment: tip.comment.clone(),
        created_at: tip.created_at,
    }
}

/// Fetch incoming `kind:9322` Scruple Tips targeting the active account's pubkey & accepted
/// federations (`#p` + `#u`) across READ relays, custom `kind:10022` relays, and indexers,
/// matching all owned SQIsign lock keys (including rotated `pubkey_prev`), and batch-claiming
/// up to `MAX_SWAP_INPUTS = 4` notes per STARK proof.
pub async fn fetch_and_claim_incoming_tips() -> Result<usize, String> {
    fetch_and_claim_incoming_tips_with_options(false).await
}

fn is_tip_already_claimed_error(e: &ScrupleError) -> bool {
    let lower = e.to_string().to_ascii_lowercase();
    matches!(e, ScrupleError::Api { code: 4002, .. })
        || lower.contains("already spent")
        || lower.contains("already been claimed")
        || lower.contains("already claimed")
        || lower.contains("double spend")
}

/// Result of manually claiming an individual pending `kind:9322` Scruple tip (`P2-29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimPendingTipResult {
    pub amount_grains: u64,
    pub already_claimed: bool,
}

/// Claim a single persisted `PendingScrupleTip` by its Nostr `event_id` (`P2-29`).
///
/// Used by Settings -> Manual Tip Claiming so clicking "Claim" updates `pending_tips`,
/// marks note commitments claimed, persists state, and advances `tip_cursor` safely.
pub async fn claim_pending_tip(event_id: &str) -> Result<ClaimPendingTipResult, String> {
    let target_id = event_id.trim().to_string();
    if target_id.is_empty() {
        return Err("Missing tip event ID".to_string());
    }
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_claim_pending_tip", async move {
        if active_compartment_is_sub_seed() {
            return Err(
                "Switch back to your Root Scruple compartment before claiming incoming tips."
                    .to_string(),
            );
        }
        let my_pk_hex = auth_store::get_pubkey()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Sign in before claiming Scruple tips".to_string())?;

        let _op = acquire_operation("Claiming Scruple tip…").await;
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed while claiming tip".to_string());
        }
        if active_compartment_is_sub_seed() {
            return Err(
                "Switch back to your Root Scruple compartment before claiming incoming tips."
                    .to_string(),
            );
        }

        let mut updated_pending = SCRUPLE_WALLET.resolve().pending_tips().peek().clone();
        let Some(existing) = updated_pending
            .iter()
            .find(|p| p.event_id == target_id)
            .cloned()
        else {
            return Err("Pending tip not found".to_string());
        };
        if matches!(existing.status, PendingTipStatus::Claimed) {
            return Ok(ClaimPendingTipResult {
                amount_grains: existing.amount_grains,
                already_claimed: true,
            });
        }
        if matches!(existing.status, PendingTipStatus::Claiming) {
            return Err("This tip is already being claimed".to_string());
        }

        let (claim_keys, commitments) =
            nostrblue_protocol::scruple_tips::decode_scash_token_offline(&existing.raw_token)
                .map(|tok| extract_token_claim_keys_and_cms(&tok))
                .unwrap_or_default();

        let mut claiming_tip = existing.clone();
        claiming_tip.status = PendingTipStatus::Claiming;
        updated_pending.retain(|p| p.event_id != target_id);
        updated_pending.push(claiming_tip);
        updated_pending.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
        SCRUPLE_WALLET
            .resolve()
            .pending_tips()
            .set(updated_pending.clone());

        let ctx = tip_activity_ctx(&existing);
        let claim_res = call_scruple_engine_result(
            ScrupleWorkerRequest::ReceiveEcashTokenWithTipContext {
                raw_token: existing.raw_token.clone(),
                tip_ctx: ctx,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await;

        if !auth_store::session_current(session_gen) {
            return Err("Account session changed while claiming tip".to_string());
        }

        let mut final_tip = existing.clone();
        let outcome = match claim_res {
            Ok(ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot }) => {
                apply_snapshot_to_signals(*snapshot);
                if !claim_keys.is_empty() || !commitments.is_empty() {
                    mark_tip_notes_claimed(&my_pk_hex, &claim_keys, &commitments);
                }
                final_tip.status = PendingTipStatus::Claimed;
                Ok(ClaimPendingTipResult {
                    amount_grains: note.amount,
                    already_claimed: false,
                })
            }
            Ok(_) => {
                if !claim_keys.is_empty() || !commitments.is_empty() {
                    mark_tip_notes_claimed(&my_pk_hex, &claim_keys, &commitments);
                }
                final_tip.status = PendingTipStatus::Claimed;
                Ok(ClaimPendingTipResult {
                    amount_grains: existing.amount_grains,
                    already_claimed: false,
                })
            }
            Err(e) => {
                if is_tip_already_claimed_error(&e) {
                    if !claim_keys.is_empty() || !commitments.is_empty() {
                        mark_tip_notes_claimed(&my_pk_hex, &claim_keys, &commitments);
                    }
                    final_tip.status = PendingTipStatus::Claimed;
                    Ok(ClaimPendingTipResult {
                        amount_grains: existing.amount_grains,
                        already_claimed: true,
                    })
                } else {
                    let msg = e.to_string();
                    final_tip.status = PendingTipStatus::Failed(msg.clone());
                    Err(msg)
                }
            }
        };

        // Re-read current pending_tips so concurrent discoveries aren't clobbered.
        let mut latest_pending = SCRUPLE_WALLET.resolve().pending_tips().peek().clone();
        latest_pending.retain(|p| p.event_id != target_id);
        latest_pending.push(final_tip);
        latest_pending.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
        latest_pending.truncate(100);
        save_pending_tips(&my_pk_hex, &latest_pending);

        let cursor_key = tip_cursor_storage_key(&my_pk_hex);
        let saved_cursor: u64 = crate::platform::storage::get(&cursor_key).unwrap_or(0);
        let max_seen_ts = latest_pending
            .iter()
            .map(|t| t.created_at)
            .max()
            .unwrap_or(0);
        let safe_cursor = compute_safe_tip_cursor(saved_cursor, max_seen_ts, &latest_pending);
        if safe_cursor > saved_cursor {
            let _ = crate::platform::storage::set(&cursor_key, &safe_cursor);
        }
        SCRUPLE_WALLET.resolve().pending_tips().set(latest_pending);
        outcome
    })
    .await
}

/// Variant of [`fetch_and_claim_incoming_tips`] allowing `ignore_cursor = true` during
/// full 24-word wallet restore so historical unclaimed tips are always rediscovered (`P0-9`).
pub async fn fetch_and_claim_incoming_tips_with_options(
    ignore_cursor: bool,
) -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    if active_compartment_is_sub_seed() {
        return Ok(0);
    }
    if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
        return Ok(0);
    }
    let Some(my_pk_hex) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Ok(0);
    };
    let Ok(my_pk) = PublicKey::parse(&my_pk_hex) else {
        return Ok(0);
    };

    let (my_sqisign_pks, accepted_feds) = match call_scruple_engine(
        ScrupleWorkerRequest::EnsureFreshAndSnapshot {
            owner_pubkey: my_pk_hex.clone(),
        },
    )
    .await
    {
        ScrupleWorkerOutcome::Ok {
            response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
        } => {
            if !auth_store::session_current(session_gen)
                || !snap.owner_pubkey.eq_ignore_ascii_case(&my_pk_hex)
                || snap.subseed_index.is_some()
                || snap.storage_namespace.is_some()
                || active_compartment_is_sub_seed()
            {
                return Ok(0);
            }
            let feds: Vec<String> = snap
                .federations
                .into_iter()
                .map(|b| b.federation_id)
                .collect();
            (snap.all_tip_sqisign_pks, feds)
        }
        _ => return Ok(0),
    };
    if accepted_feds.is_empty() {
        return Ok(0);
    }

    let u_tag = SingleLetterTag::from_char('u').expect("valid single-letter tag");
    let cursor_key = tip_cursor_storage_key(&my_pk_hex);
    let saved_cursor: Option<u64> = if ignore_cursor {
        None
    } else {
        crate::platform::storage::get(&cursor_key).ok()
    };
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(my_pk)
        .custom_tags(u_tag, accepted_feds.clone())
        .limit(if ignore_cursor { 250 } else { 100 });
    if let Some(c) = saved_cursor.filter(|&v| v > TIP_CURSOR_OVERLAP_SECS) {
        filter = filter.since(Timestamp::from(c.saturating_sub(TIP_CURSOR_OVERLAP_SECS)));
    }

    let mut events = nostr_client::fetch(filter.clone(), FetchProfile::Ui)
        .await
        .unwrap_or_default();
    if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
        return Ok(0);
    }

    // Also query any explicit `kind:10022` custom tip relays if configured.
    let raw_custom_relays: Vec<String> = SCRUPLE_WALLET
        .resolve()
        .my_tip_config()
        .peek()
        .as_ref()
        .map(|cfg| cfg.relays.clone())
        .unwrap_or_else(|| SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone());
    if let Some(client) = nostr_client::get_client() {
        let custom_relays = prepare_custom_tip_relays(&client, &raw_custom_relays).await;
        if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
            return Ok(0);
        }
        if !custom_relays.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = custom_relays
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            if let Ok(extra) =
                nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Ui).await
            {
                events.extend(extra);
            }
        }
    }
    if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
        return Ok(0);
    }

    // Deduplicate fetched events by event ID.
    let mut seen_event_ids = HashSet::new();
    events.retain(|ev| seen_event_ids.insert(ev.id));

    let mut max_seen_ts = saved_cursor.unwrap_or(0);
    let mut to_claim: Vec<ClaimCandidate> = Vec::new();
    for ev in &events {
        max_seen_ts = max_seen_ts.max(ev.created_at.as_secs());
        let Ok(parsed) = parse_tip_event(ev) else {
            continue;
        };
        if parsed.recipient_pubkey != my_pk_hex {
            continue;
        }
        if !accepted_feds.iter().any(|f| f == &parsed.fed_id) {
            continue;
        }
        // Match notes locked to ANY of our owned SQIsign lock keys (`0..=active_lock_key_index`).
        let locked_to_me = parsed.token.notes.iter().all(|n| {
            n.p2pk_lock
                .as_ref()
                .is_some_and(|l| my_sqisign_pks.iter().any(|pk| pk == &l.receiver_pk_hex()))
        });
        if !locked_to_me {
            continue;
        }
        let (claim_keys, commitments) = extract_token_claim_keys_and_cms(&parsed.token);
        let Some(first_cm) = commitments.first() else {
            continue;
        };
        if all_notes_already_claimed(&claim_keys, &commitments) {
            continue;
        }
        let first_tree = parsed.token.notes[0].tree_id;
        let single_tree = parsed.token.notes.iter().all(|n| n.tree_id == first_tree);
        let note_count = parsed.token.notes.len();
        let batchable_tree_id =
            (single_tree && note_count <= MAX_SWAP_INPUTS).then_some(first_tree);
        to_claim.push(ClaimCandidate {
            tip: PendingScrupleTip {
                event_id: parsed.event_id,
                sender_pubkey: parsed.sender_pubkey,
                fed_id: parsed.fed_id,
                amount_grains: parsed.total_grains,
                comment: parsed.comment,
                raw_token: parsed.raw_token,
                commitment_hex: hex::encode(first_cm),
                target_event_id: parsed.target_event_id,
                created_at: parsed.created_at,
                status: PendingTipStatus::Pending,
            },
            claim_keys,
            commitments,
            batchable_tree_id,
            note_count,
        });
    }

    let auto_claim = SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim;
    let mut updated_pending = SCRUPLE_WALLET.resolve().pending_tips().peek().clone();
    let mut claimed_count = 0usize;

    // Also re-enqueue any previously persisted Pending/Failed tips when auto_claim is enabled
    // so transient mint/CORS failures retry automatically on next sync.
    if auto_claim {
        for existing in updated_pending.iter() {
            if matches!(existing.status, PendingTipStatus::Claimed)
                || to_claim.iter().any(|c| c.tip.event_id == existing.event_id)
                || !accepted_feds.iter().any(|f| f == &existing.fed_id)
            {
                continue;
            }
            if let Ok(decoded) =
                nostrblue_protocol::scruple_tips::decode_scash_token_offline(&existing.raw_token)
                && !decoded.notes.is_empty()
            {
                let (claim_keys, commitments) = extract_token_claim_keys_and_cms(&decoded);
                if !all_notes_already_claimed(&claim_keys, &commitments) {
                    let first_tree = decoded.notes[0].tree_id;
                    let single_tree = decoded.notes.iter().all(|n| n.tree_id == first_tree);
                    let note_count = decoded.notes.len();
                    let batchable_tree_id =
                        (single_tree && note_count <= MAX_SWAP_INPUTS).then_some(first_tree);
                    to_claim.push(ClaimCandidate {
                        tip: existing.clone(),
                        claim_keys,
                        commitments,
                        batchable_tree_id,
                        note_count,
                    });
                }
            }
        }
    }

    if to_claim.is_empty() {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let safe_cursor = compute_safe_tip_cursor(
            saved_cursor.unwrap_or(0),
            max_seen_ts,
            &updated_pending,
        );
        if safe_cursor > saved_cursor.unwrap_or(0) {
            let _ = crate::platform::storage::set(&cursor_key, &safe_cursor);
        }
        return Ok(0);
    }

    if !auto_claim {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        for cand in to_claim {
            if !updated_pending
                .iter()
                .any(|p| p.event_id == cand.tip.event_id)
            {
                updated_pending.push(cand.tip);
            }
        }
        updated_pending.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
        updated_pending.truncate(100);
        save_pending_tips(&my_pk_hex, &updated_pending);
        let safe_cursor = compute_safe_tip_cursor(
            saved_cursor.unwrap_or(0),
            max_seen_ts,
            &updated_pending,
        );
        let _ = crate::platform::storage::set(&cursor_key, &safe_cursor);
        SCRUPLE_WALLET.resolve().pending_tips().set(updated_pending);
        return Ok(0);
    }

    // Group single-tree `<= MAX_SWAP_INPUTS` tips by `(fed_id, tree_id)` so we can batch up to 4
    // notes into a SINGLE STARK proof; multi-tree or `>4`-note tips run individually via
    // `receive_token_with_tip_context` which chunks across trees cleanly.
    let mut by_fed_tree: BTreeMap<(String, u32), Vec<ClaimCandidate>> = BTreeMap::new();
    let mut solo_candidates: Vec<ClaimCandidate> = Vec::new();
    for cand in to_claim {
        if updated_pending
            .iter()
            .any(|p| p.event_id == cand.tip.event_id && p.status == PendingTipStatus::Claimed)
        {
            continue;
        }
        if let Some(tree_id) = cand.batchable_tree_id {
            by_fed_tree
                .entry((cand.tip.fed_id.clone(), tree_id))
                .or_default()
                .push(cand);
        } else {
            solo_candidates.push(cand);
        }
    }

    let mut all_batches: Vec<Vec<ClaimCandidate>> = Vec::new();
    for (_group_key, items) in by_fed_tree {
        let mut current: Vec<ClaimCandidate> = Vec::new();
        let mut current_notes = 0usize;
        for cand in items {
            if !current.is_empty() && current_notes + cand.note_count > MAX_SWAP_INPUTS {
                all_batches.push(std::mem::take(&mut current));
                current_notes = 0;
            }
            current_notes += cand.note_count;
            current.push(cand);
        }
        if !current.is_empty() {
            all_batches.push(current);
        }
    }
    for solo in solo_candidates {
        all_batches.push(vec![solo]);
    }

    for batch in all_batches {
        // Acquire exclusive operation gate FIRST and re-verify session + Root compartment
        // before mutating UI status or submitting any tip swap (`P1-26` / `P1-27`).
        let _op = acquire_operation("Claiming incoming Scruple tips…").await;
        if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
            return Ok(claimed_count);
        }

        // Persist `PendingTipStatus::Claiming` into the reactive store BEFORE awaiting STARK prove (`P1-7`).
        for cand in &batch {
            let mut claiming_tip = cand.tip.clone();
            claiming_tip.status = PendingTipStatus::Claiming;
            updated_pending.retain(|p| p.event_id != claiming_tip.event_id);
            updated_pending.push(claiming_tip);
        }
        updated_pending.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
        SCRUPLE_WALLET
            .resolve()
            .pending_tips()
            .set(updated_pending.clone());

        if batch.len() > 1 {
            let raw_tokens: Vec<String> = batch.iter().map(|c| c.tip.raw_token.clone()).collect();
            let tip_ctxs: Vec<TipActivityContext> =
                batch.iter().map(|c| tip_activity_ctx(&c.tip)).collect();
            let batch_res = call_scruple_engine_result(
                ScrupleWorkerRequest::ReceiveEcashTokensBatchWithTipContexts {
                    raw_tokens,
                    tip_ctxs,
                },
                |snap| {
                    if auth_store::session_current(session_gen) {
                        apply_snapshot_to_signals(snap);
                    }
                },
            )
            .await;
            if !auth_store::session_current(session_gen) {
                return Ok(claimed_count);
            }
            if let Ok(ScrupleWorkerResponse::Snapshot { snapshot }) = batch_res {
                apply_snapshot_to_signals(*snapshot);
                for mut cand in batch {
                    mark_tip_notes_claimed(&my_pk_hex, &cand.claim_keys, &cand.commitments);
                    cand.tip.status = PendingTipStatus::Claimed;
                    claimed_count += 1;
                    updated_pending.retain(|p| p.event_id != cand.tip.event_id);
                    updated_pending.push(cand.tip);
                }
                continue;
            }
            // Batch swap failed (e.g., one tip was already claimed); fall back to claiming individually
            // so one spent/bad tip never poisons the other tips in the batch!
        }

        for mut cand in batch {
            if !auth_store::session_current(session_gen) || active_compartment_is_sub_seed() {
                return Ok(claimed_count);
            }
            let ctx = tip_activity_ctx(&cand.tip);
            let claim_res = call_scruple_engine_result(
                ScrupleWorkerRequest::ReceiveEcashTokenWithTipContext {
                    raw_token: cand.tip.raw_token.clone(),
                    tip_ctx: ctx,
                },
                |snap| {
                    if auth_store::session_current(session_gen) {
                        apply_snapshot_to_signals(snap);
                    }
                },
            )
            .await;
            if !auth_store::session_current(session_gen) {
                return Ok(claimed_count);
            }

            match claim_res {
                Ok(ScrupleWorkerResponse::NoteWithSnapshot { snapshot, .. }) => {
                    apply_snapshot_to_signals(*snapshot);
                    mark_tip_notes_claimed(&my_pk_hex, &cand.claim_keys, &cand.commitments);
                    cand.tip.status = PendingTipStatus::Claimed;
                    claimed_count += 1;
                }
                Ok(_) => {
                    mark_tip_notes_claimed(&my_pk_hex, &cand.claim_keys, &cand.commitments);
                    cand.tip.status = PendingTipStatus::Claimed;
                    claimed_count += 1;
                }
                Err(e) => {
                    if is_tip_already_claimed_error(&e) {
                        mark_tip_notes_claimed(&my_pk_hex, &cand.claim_keys, &cand.commitments);
                        cand.tip.status = PendingTipStatus::Claimed;
                    } else {
                        cand.tip.status = PendingTipStatus::Failed(e.to_string());
                    }
                }
            }
            updated_pending.retain(|p| p.event_id != cand.tip.event_id);
            updated_pending.push(cand.tip);
        }
    }

    if !auth_store::session_current(session_gen) {
        return Ok(claimed_count);
    }
    updated_pending.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
    updated_pending.truncate(100);
    save_pending_tips(&my_pk_hex, &updated_pending);
    let safe_cursor = compute_safe_tip_cursor(
        saved_cursor.unwrap_or(0),
        max_seen_ts,
        &updated_pending,
    );
    let _ = crate::platform::storage::set(&cursor_key, &safe_cursor);
    SCRUPLE_WALLET.resolve().pending_tips().set(updated_pending);
    Ok(claimed_count)
}

#[cfg(test)]
mod pr0d_tip_tests {
    use super::*;

    fn sample_pending_tip(id: &str, created_at: u64, status: PendingTipStatus) -> PendingScrupleTip {
        PendingScrupleTip {
            event_id: id.into(),
            sender_pubkey: "aa".repeat(32),
            fed_id: "bb".repeat(32),
            amount_grains: 5_000,
            comment: String::new(),
            raw_token: "scashA...".into(),
            commitment_hex: "cc".repeat(32),
            target_event_id: None,
            created_at,
            status,
        }
    }

    #[test]
    fn tip_cursor_does_not_advance_past_unclaimed_tip() {
        let tips = vec![
            sample_pending_tip("ev_claimed_old", 1_000, PendingTipStatus::Claimed),
            sample_pending_tip("ev_failed_mid", 2_000, PendingTipStatus::Failed("mint offline".into())),
            sample_pending_tip("ev_claimed_new", 3_000, PendingTipStatus::Claimed),
        ];
        // Even though max_seen_ts is 3_000, ev_failed_mid at 2_000 is still unclaimed:
        // cursor MUST NOT advance past 1_999!
        assert_eq!(compute_safe_tip_cursor(900, 3_000, &tips), 1_999);

        // Once all tips are Claimed, cursor safely advances to 3_000.
        let all_claimed = vec![
            sample_pending_tip("ev_claimed_old", 1_000, PendingTipStatus::Claimed),
            sample_pending_tip("ev_failed_mid", 2_000, PendingTipStatus::Claimed),
            sample_pending_tip("ev_claimed_new", 3_000, PendingTipStatus::Claimed),
        ];
        assert_eq!(compute_safe_tip_cursor(900, 3_000, &all_claimed), 3_000);
    }

    #[test]
    fn filter_connectable_custom_tip_relays_validates_dedups_and_caps() {
        let raw = vec![
            "ws://127.0.0.1:7777".to_string(),
            "http://example.com".to_string(),
            "wss://relay1.example.com".to_string(),
            "wss://relay1.example.com/".to_string(),
            "wss://relay2.example.com".to_string(),
            "wss://relay3.example.com".to_string(),
            "wss://relay4.example.com".to_string(),
            "wss://relay5.example.com".to_string(),
            "wss://relay6.example.com".to_string(),
            "wss://relay7.example.com".to_string(),
            "wss://relay8.example.com".to_string(),
            "wss://relay9.example.com".to_string(),
        ];
        let filtered = filter_connectable_custom_tip_relays(&raw);
        assert_eq!(filtered.len(), MAX_CUSTOM_TIP_RELAYS);
        assert!(filtered
            .iter()
            .all(|u| u.as_str().starts_with("wss://relay")));
        assert!(!filtered.iter().any(|u| u.as_str().contains("relay9")));
    }

    #[test]
    fn p2_29_already_claimed_classifier_distinguishes_4002_from_transient_errors() {
        assert!(is_tip_already_claimed_error(&ScrupleError::Api {
            status: 409,
            code: 4002,
            detail: "NULLIFIER_ALREADY_SPENT".into(),
        }));
        assert!(!is_tip_already_claimed_error(&ScrupleError::Api {
            status: 409,
            code: 4003,
            detail: "NULLIFIER_PENDING".into(),
        }));
        assert!(!is_tip_already_claimed_error(&ScrupleError::Transport(
            "gateway offline".into()
        )));
    }
}
