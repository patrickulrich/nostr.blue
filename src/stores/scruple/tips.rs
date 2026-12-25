//! Nostr Scruple Tips (`kind:10022` Tip Config & `kind:9322` Scruple Tip) workflows.
//!
//! Strictly obeys `nostr-sdk` 0.45 wrapper guardrails:
//! - Reads go through `nostr_client::fetch` and `relay::nip65::fetch_events_from_indexers`
//! - Writes go through `publish_queue::enqueue_builder*` and `relay::nip65::publish_event_to_indexers`
//! - Live incoming `kind:9322` subscriptions use `subscription_manager::spawn_subscription_forever`
//! - Authenticated operations gate on `HAS_SIGNER` + `USER_RELAYS_APPLIED`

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
use nostrblue_scruple::ecash::{EcashTxKind, EcashTxRecord};
use nostrblue_scruple::{MAX_SWAP_INPUTS, PK_LEN};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::init::{
    record_scruple_error, sync_signals_from_engines, update_scruple_prefs, SCRUPLE_ENGINES,
};
use super::operation_gate::acquire_operation;
use super::signals::{
    cache_tip_config, peek_tip_config, PendingScrupleTip, PendingTipStatus,
    ScrupleWalletStoreStoreExt, UnsentScrupleTip, SCRUPLE_WALLET,
};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::subscription_manager::{self, SpawnedSubscription, SubTarget};
use crate::stores::{auth_store, relay};

const TIP_CONFIG_NEGATIVE_COOLDOWN_SECS: u64 = 120;
const TIP_CONFIG_BATCH_DEBOUNCE_MS: u32 = 200;
const TIP_CURSOR_OVERLAP_SECS: u64 = 300;

/// Persisted full B12 recovery snapshot for a minted P2PK tip whose `kind:9322` event
/// failed to sign or publish. Raw `token` stays in storage and is not projected into `GlobalStore`.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredUnsentTip {
    pub id: String,
    pub recipient_pubkey: String,
    pub fed_id: String,
    pub amount_grains: u64,
    #[serde(default)]
    pub comment: String,
    pub token: String,
    #[serde(default)]
    pub salt_hex: Option<String>,
    #[serde(default)]
    pub gateway_url: Option<String>,
    #[serde(default)]
    pub locktime: u64,
    #[serde(default)]
    pub anonymous: bool,
    pub created_at: u64,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub target_event_id: Option<String>,
    #[serde(default)]
    pub target_coordinate: Option<String>,
    #[serde(default)]
    pub target_kind: Option<u16>,
}

impl StoredUnsentTip {
    fn to_summary(&self) -> UnsentScrupleTip {
        UnsentScrupleTip {
            id: self.id.clone(),
            recipient_pubkey: self.recipient_pubkey.clone(),
            fed_id: self.fed_id.clone(),
            amount_grains: self.amount_grains,
            comment: self.comment.clone(),
            locktime: self.locktime,
            created_at: self.created_at,
            last_error: self.last_error.clone(),
            target_event_id: self.target_event_id.clone(),
            target_coordinate: self.target_coordinate.clone(),
            target_kind: self.target_kind,
        }
    }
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

/// Live `kind:9322` incoming tip subscription handle + generation counter.
static LIVE_TIP_SUB_GEN: AtomicU64 = AtomicU64::new(0);
static LIVE_TIP_SUBSCRIPTION: LazyLock<Mutex<Option<SpawnedSubscription>>> =
    LazyLock::new(|| Mutex::new(None));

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

fn unsent_tips_storage_key(pubkey: &str) -> String {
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

fn load_stored_unsent_tips(pubkey: &str) -> Vec<StoredUnsentTip> {
    let key = unsent_tips_storage_key(pubkey);
    if let Ok(typed) = crate::platform::storage::get::<Vec<StoredUnsentTip>>(&key) {
        return typed;
    }
    // Backward-compatible migration from pre-Phase-3 untyped JSON array entries.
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
            Some(StoredUnsentTip {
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

fn save_stored_unsent_tips(pubkey: &str, items: &[StoredUnsentTip]) {
    let key = unsent_tips_storage_key(pubkey);
    if items.is_empty() {
        let _ = crate::platform::storage::delete(&key);
    } else {
        let _ = crate::platform::storage::set(&key, items);
    }
    let summaries: Vec<UnsentScrupleTip> = items.iter().map(StoredUnsentTip::to_summary).collect();
    SCRUPLE_WALLET.resolve().unsent_tips().set(summaries);
}

/// Load persisted B12 stranded unsent tips for `pubkey` into `SCRUPLE_WALLET.unsent_tips`.
pub(crate) fn load_unsent_tips_into_store(pubkey: &str) {
    let items = load_stored_unsent_tips(pubkey);
    let summaries: Vec<UnsentScrupleTip> = items.iter().map(StoredUnsentTip::to_summary).collect();
    SCRUPLE_WALLET.resolve().unsent_tips().set(summaries);
}

/// Clear in-memory tip tracking caches and tear down live `kind:9322` subscription (called at logout).
pub fn clear_tip_session_caches() {
    LIVE_TIP_SUB_GEN.fetch_add(1, Ordering::SeqCst);
    let _ = LIVE_TIP_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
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

/// Hydrate the active user's own `kind:10022` tip config after relays connect and attach
/// the live `kind:9322` incoming tip subscription.
pub(crate) async fn hydrate_my_tip_config_and_start_live_sub(owner_pubkey: String) {
    let session_gen = auth_store::session_generation();
    let _ = relay::wait_for_user_relays(Duration::from_secs(8), "scruple_tips_init").await;
    if !auth_store::session_current(session_gen) {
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
            if SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "scruple_live_tip_claim",
                    async {
                        let _ = fetch_and_claim_incoming_tips().await;
                    },
                );
            }
        }
    });

    match subscription_manager::spawn_subscription_forever(
        client,
        SubTarget::Auto(filter),
        None,
        is_stale,
        on_event,
    )
    .await
    {
        Ok(sub) => {
            *LIVE_TIP_SUBSCRIPTION
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(sub);
        }
        Err(e) => {
            log::debug!("Scruple live kind:9322 subscription deferred: {e}");
        }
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
                        let mut q = TIP_CONFIG_BATCH_QUEUE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        q.pending.clear();
                        q.scheduled = false;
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

    let mut events = nostr_client::fetch(filter.clone(), FetchProfile::Fast)
        .await
        .unwrap_or_default();

    if let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone()
        && let Ok(idx_events) =
            relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(4)).await
    {
        events.extend(idx_events);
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
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer not ready; sign in to publish kind:10022".to_string());
    }
    let Some(my_pk) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Err("Not signed in".to_string());
    };

    let (active_pk, local_all_pks, mints) = {
        let guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard.as_ref().ok_or_else(|| {
            "Initialize your Scruple wallet before enabling Scruple Tips".to_string()
        })?;
        let pk_hex = pair.ecash.user_lock_pubkey_hex();
        let all_pks = pair.ecash.all_user_lock_pubkeys_hex();
        let mints: Vec<ScrupleMintEntry> = pair
            .ecash
            .balances()
            .into_iter()
            .filter_map(|b| {
                b.guardian_urls.first().map(|u| ScrupleMintEntry {
                    fed_id: b.federation_id,
                    gateway_url: u.clone(),
                })
            })
            .collect();
        (pk_hex, all_pks, mints)
    };
    if mints.is_empty() {
        return Err(
            "Join at least one Scruple federation before publishing tip config".to_string(),
        );
    }

    // Fetch existing remote `kind:10022` first so we preserve historical `pubkey` / `pubkey_prev`.
    let remote_existing = fetch_tip_config(&my_pk, true).await.ok().flatten();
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
    let event =
        publish_queue::enqueue_builder(builder, QueueEventType::Other("scruple".to_string()))
            .await
            .map_err(|e| format!("Failed to publish kind:10022 tip config: {e}"))?;

    // Advertise to DISCOVERY indexers so senders on any relay set can discover our tip config.
    let indexer_client = nostr_client::NOSTR_CLIENT.peek().clone();
    if let Some(client) = indexer_client {
        let _ = relay::nip65::publish_event_to_indexers(&client, &event).await;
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
    Ok(cfg)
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
        return config.relays.clone();
    }
    if let Ok(pk) = PublicKey::parse(&config.nostr_pubkey)
        && let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone()
        && let Ok(events) = relay::nip65::fetch_events_from_indexers(
            &client,
            Filter::new().author(pk).kind(Kind::RelayList).limit(1),
            Duration::from_secs(4),
        )
        .await
        && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
    {
        let mut read_relays = Vec::new();
        for tag in ev.tags.iter() {
            let s = tag.as_slice();
            if s.len() >= 2 && s[0] == "r" {
                let marker = s.get(2).map(String::as_str);
                if marker.is_none() || marker == Some("read") {
                    read_relays.push(s[1].clone());
                }
            }
        }
        if !read_relays.is_empty() {
            return read_relays;
        }
    }
    Vec::new()
}

/// Create a context-bound P2PK-locked SIP-0002 note and publish a `kind:9322` Scruple Tip.
pub async fn send_scruple_tip(req: SendScrupleTipRequest) -> Result<SendScrupleTipResult, String> {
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

    let _op = acquire_operation("Proving STARK & sending Scruple tip…").await;
    let send_res = {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Initialize your Scruple wallet first".to_string())?;

        // Choose a shared federation listed in recipient's `kind:10022` that has sufficient balance.
        let balances = pair.ecash.balances();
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

        let fed_id = super::init::parse_fed_id_hex(&chosen.federation_id)?;
        let res = pair
            .ecash
            .send_p2pk(
                &fed_id,
                req.amount_grains,
                receiver_pk_bytes,
                0, // irrevocable tip
                Some(secret),
                &req.comment,
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;

        // Enrich the send activity record with the recipient's Nostr pubkey for Activity UI.
        let _ = pair
            .ecash
            .record_activity_dedup(EcashTxRecord {
                id: format!("send:{}", res.swap.request_id),
                kind: EcashTxKind::SendTip,
                fed_id_hex: res.fed_id_hex.clone(),
                amount_grains: res.amount_grains,
                fee_grains: res.fee_grains,
                timestamp: crate::platform::timestamp::now_secs(),
                memo: req.comment.clone(),
                reference: Some(res.swap.request_id.clone()),
                counterparty_pubkey: Some(recipient_hex.clone()),
            })
            .await;

        sync_signals_from_engines(pair);
        res
    };

    // CRITICAL FUND SAFETY (B12): Persist the P2PK-locked `scashA...` tip token
    // locally IMMEDIATELY after federation minting and BEFORE signing/enqueuing
    // `kind:9322`, so a signing prompt dismissal, crash, or relay error never
    // loses the minted irrevocable tip token.
    let recovery_tip_id = format!("scruple_tip_{}", uuid::Uuid::new_v4());
    let owner_pk = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase());
    let gateway_hint = config
        .gateway_for_federation(&send_res.fed_id_hex)
        .map(str::to_string);
    let now_secs = crate::platform::timestamp::now_secs();
    if let Some(ref pk) = owner_pk {
        let mut saved = load_stored_unsent_tips(pk);
        saved.push(StoredUnsentTip {
            id: recovery_tip_id.clone(),
            recipient_pubkey: recipient_hex.clone(),
            fed_id: send_res.fed_id_hex.clone(),
            amount_grains: req.amount_grains,
            comment: req.comment.clone(),
            token: send_res.token.clone(),
            salt_hex: Some(salt_hex.clone()),
            gateway_url: gateway_hint.clone(),
            locktime: 0,
            anonymous: req.anonymous,
            created_at: now_secs,
            last_error: "Pending relay publish".to_string(),
            target_event_id: req.target_event_id.clone(),
            target_coordinate: req.target_coordinate.clone(),
            target_kind: req.target_kind,
        });
        save_stored_unsent_tips(pk, &saved);
    }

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
            if let Some(ref pk) = owner_pk {
                let mut saved = load_stored_unsent_tips(pk);
                saved.retain(|entry| entry.id != recovery_tip_id);
                save_stored_unsent_tips(pk, &saved);
            }
            Ok(SendScrupleTipResult {
                amount_grains: send_res.amount_grains,
            })
        }
        Err(err) => {
            if let Some(ref pk) = owner_pk {
                let mut saved = load_stored_unsent_tips(pk);
                if let Some(entry) = saved.iter_mut().find(|e| e.id == recovery_tip_id) {
                    entry.last_error = err.clone();
                }
                save_stored_unsent_tips(pk, &saved);
            }
            Err(format!(
                "{err}. Your P2PK tip token was saved locally in Scruple Wallet for safe retry."
            ))
        }
    }
}

/// Retry publishing a stranded B12 unsent `kind:9322` Scruple tip from local recovery storage.
pub async fn retry_publish_unsent_tip(id: &str) -> Result<(), String> {
    let owner_pk = auth_store::get_pubkey()
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "Not signed in".to_string())?;
    let mut saved = load_stored_unsent_tips(&owner_pk);
    let tip = saved
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .ok_or_else(|| "Stranded tip not found".to_string())?;

    let target_relays = match fetch_tip_config(&tip.recipient_pubkey, false).await {
        Ok(Some(cfg)) => resolve_recipient_tip_relays(&cfg).await,
        _ => Vec::new(),
    };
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

    saved.retain(|t| t.id != id);
    save_stored_unsent_tips(&owner_pk, &saved);
    Ok(())
}

/// Reclaim a stranded P2PK tip via `P2pkWitness::Refund` if it carries an elapsed `locktime > 0`.
pub async fn reclaim_unsent_tip_refund(id: &str) -> Result<u64, String> {
    let owner_pk = auth_store::get_pubkey()
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "Not signed in".to_string())?;
    let mut saved = load_stored_unsent_tips(&owner_pk);
    let tip = saved
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .ok_or_else(|| "Stranded tip not found".to_string())?;
    if tip.locktime == 0 {
        return Err(
            "This tip is irrevocable (no refund locktime). Retry publishing to Nostr or copy the token to send directly to the recipient."
                .to_string(),
        );
    }
    let note = super::init::reclaim_expired_p2pk_token(&tip.token).await?;
    saved.retain(|t| t.id != id);
    save_stored_unsent_tips(&owner_pk, &saved);
    Ok(note.amount)
}

/// Retrieve the raw `scashA...` token string for a stranded unsent tip (for manual delivery).
pub fn get_unsent_tip_token(id: &str) -> Result<String, String> {
    let owner_pk = auth_store::get_pubkey()
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "Not signed in".to_string())?;
    load_stored_unsent_tips(&owner_pk)
        .into_iter()
        .find(|t| t.id == id)
        .map(|t| t.token)
        .ok_or_else(|| "Stranded tip not found".to_string())
}

/// Remove a stranded unsent tip entry after the user confirms manual delivery or abandonment.
pub fn dismiss_unsent_tip(id: &str) -> Result<(), String> {
    let owner_pk = auth_store::get_pubkey()
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "Not signed in".to_string())?;
    let mut saved = load_stored_unsent_tips(&owner_pk);
    saved.retain(|t| t.id != id);
    save_stored_unsent_tips(&owner_pk, &saved);
    Ok(())
}

/// Fetch incoming `kind:9322` Scruple Tips targeting the active account's pubkey & accepted
/// federations (`#p` + `#u`) across READ relays, custom `kind:10022` relays, and indexers,
/// matching all owned SQIsign lock keys (including rotated `pubkey_prev`), and batch-claiming
/// up to `MAX_SWAP_INPUTS = 4` notes per STARK proof.
pub async fn fetch_and_claim_incoming_tips() -> Result<usize, String> {
    if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
        return Ok(0);
    }
    let Some(my_pk_hex) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Ok(0);
    };
    let Ok(my_pk) = PublicKey::parse(&my_pk_hex) else {
        return Ok(0);
    };

    let (my_sqisign_pks, accepted_feds) = {
        let guard = SCRUPLE_ENGINES.lock().await;
        let Some(pair) = guard.as_ref() else {
            return Ok(0);
        };
        let pks = pair.ecash.all_user_lock_pubkeys_hex();
        let feds: Vec<String> = pair
            .ecash
            .balances()
            .into_iter()
            .map(|b| b.federation_id)
            .collect();
        (pks, feds)
    };
    if accepted_feds.is_empty() {
        return Ok(0);
    }

    let u_tag = SingleLetterTag::from_char('u').expect("valid single-letter tag");
    let cursor_key = tip_cursor_storage_key(&my_pk_hex);
    let saved_cursor: Option<u64> = crate::platform::storage::get(&cursor_key).ok();
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(my_pk)
        .custom_tags(u_tag, accepted_feds.clone())
        .limit(100);
    if let Some(c) = saved_cursor.filter(|&v| v > TIP_CURSOR_OVERLAP_SECS) {
        filter = filter.since(Timestamp::from(c.saturating_sub(TIP_CURSOR_OVERLAP_SECS)));
    }

    let mut events = nostr_client::fetch(filter.clone(), FetchProfile::Ui)
        .await
        .unwrap_or_default();

    // Also query any explicit `kind:10022` custom tip relays if configured.
    let custom_relays: Vec<RelayUrl> = SCRUPLE_WALLET
        .resolve()
        .my_tip_config()
        .peek()
        .as_ref()
        .map(|cfg| cfg.relays.clone())
        .unwrap_or_else(|| SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone())
        .into_iter()
        .filter_map(|r| RelayUrl::parse(&r).ok())
        .collect();
    if !custom_relays.is_empty() {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = custom_relays
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        if let Ok(extra) = nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Ui).await
        {
            events.extend(extra);
        }
    }

    // Deduplicate fetched events by event ID.
    let mut seen_event_ids = HashSet::new();
    events.retain(|ev| seen_event_ids.insert(ev.id));

    let mut max_seen_ts = saved_cursor.unwrap_or(0);
    let mut to_claim: Vec<(PendingScrupleTip, String, u32, usize)> = Vec::new();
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
        let Some(first_note) = parsed.token.notes.first() else {
            continue;
        };
        let Ok(first_cm) = first_note.commitment(&parsed.token.fed_id) else {
            continue;
        };
        let first_nf = nostrblue_scruple::compute_nullifier(
            &parsed.token.fed_id,
            first_note.tree_id,
            &first_cm,
            &first_note.secret,
        );
        let claim_dedup_key = note_claim_key(Some(&first_nf), &first_cm);
        if CLAIMED_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&claim_dedup_key)
        {
            continue;
        }
        let tree_id = first_note.tree_id;
        let note_count = parsed.token.notes.len();
        to_claim.push((
            PendingScrupleTip {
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
            claim_dedup_key,
            tree_id,
            note_count,
        ));
    }

    if max_seen_ts > saved_cursor.unwrap_or(0) {
        let _ = crate::platform::storage::set(&cursor_key, &max_seen_ts);
    }

    if to_claim.is_empty() {
        return Ok(0);
    }

    let auto_claim = SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim;
    let mut updated_pending = SCRUPLE_WALLET.resolve().pending_tips().peek().clone();
    let mut claimed_count = 0usize;

    if !auto_claim {
        for (tip, _, _, _) in to_claim {
            if !updated_pending.iter().any(|p| p.event_id == tip.event_id) {
                updated_pending.push(tip);
            }
        }
        updated_pending.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        updated_pending.truncate(100);
        SCRUPLE_WALLET.resolve().pending_tips().set(updated_pending);
        return Ok(0);
    }

    // Group claimable tips by `(fed_id, tree_id)` so we can batch up to `MAX_SWAP_INPUTS` (4)
    // notes into a SINGLE STARK proof!
    type ClaimableTipGroup = Vec<(PendingScrupleTip, String, usize)>;
    let mut by_fed_tree: BTreeMap<(String, u32), ClaimableTipGroup> = BTreeMap::new();
    for (tip, claim_key, tree_id, note_count) in to_claim {
        if updated_pending
            .iter()
            .any(|p| p.commitment_hex == tip.commitment_hex && p.status == PendingTipStatus::Claimed)
        {
            continue;
        }
        by_fed_tree
            .entry((tip.fed_id.clone(), tree_id))
            .or_default()
            .push((tip, claim_key, note_count));
    }

    for (_group_key, items) in by_fed_tree {
        // Pack into batches whose summed note count <= MAX_SWAP_INPUTS (4).
        let mut batches: Vec<Vec<(PendingScrupleTip, String)>> = Vec::new();
        let mut current: Vec<(PendingScrupleTip, String)> = Vec::new();
        let mut current_notes = 0usize;
        for (tip, ckey, ncount) in items {
            if !current.is_empty() && current_notes + ncount > MAX_SWAP_INPUTS {
                batches.push(std::mem::take(&mut current));
                current_notes = 0;
            }
            current.push((tip, ckey));
            current_notes += ncount;
        }
        if !current.is_empty() {
            batches.push(current);
        }

        for batch in batches {
            let _op = acquire_operation("Claiming incoming Scruple tips…").await;
            if batch.len() > 1 {
                let raw_tokens: Vec<String> =
                    batch.iter().map(|(t, _)| t.raw_token.clone()).collect();
                let batch_res = {
                    let mut guard = SCRUPLE_ENGINES.lock().await;
                    match guard.as_mut() {
                        Some(pair) => {
                            let r = pair.ecash.receive_tokens_batch(&raw_tokens).await;
                            if r.is_ok() {
                                for (tip, _) in &batch {
                                    let _ = pair
                                        .ecash
                                        .record_activity_dedup(EcashTxRecord {
                                            id: format!("tip_rx:{}", tip.event_id),
                                            kind: EcashTxKind::Receive,
                                            fed_id_hex: tip.fed_id.clone(),
                                            amount_grains: tip.amount_grains,
                                            fee_grains: 0,
                                            timestamp: tip.created_at,
                                            memo: if tip.comment.trim().is_empty() {
                                                "Incoming Scruple tip".to_string()
                                            } else {
                                                tip.comment.clone()
                                            },
                                            reference: Some(tip.event_id.clone()),
                                            counterparty_pubkey: Some(tip.sender_pubkey.clone()),
                                        })
                                        .await;
                                }
                                sync_signals_from_engines(pair);
                            }
                            r
                        }
                        None => Err(nostrblue_scruple::ScrupleError::InvalidArgument(
                            "Scruple wallet not initialized".into(),
                        )),
                    }
                };
                if batch_res.is_ok() {
                    for (mut tip, ckey) in batch {
                        record_verified_commitments_for_raw_token(&tip.raw_token);
                        CLAIMED_KEYS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(ckey);
                        tip.status = PendingTipStatus::Claimed;
                        claimed_count += 1;
                        updated_pending.retain(|p| p.event_id != tip.event_id);
                        updated_pending.push(tip);
                    }
                    continue;
                }
                // Batch swap failed (e.g., one tip was already claimed); fall back to claiming individually
                // so one spent/bad tip never poisons the other tips in the batch!
            }

            for (mut tip, ckey) in batch {
                tip.status = PendingTipStatus::Claiming;
                let claim_res = {
                    let mut guard = SCRUPLE_ENGINES.lock().await;
                    match guard.as_mut() {
                        Some(pair) => {
                            let r = pair.ecash.receive_token(&tip.raw_token).await;
                            if r.is_ok() {
                                let _ = pair
                                    .ecash
                                    .record_activity_dedup(EcashTxRecord {
                                        id: format!("tip_rx:{}", tip.event_id),
                                        kind: EcashTxKind::Receive,
                                        fed_id_hex: tip.fed_id.clone(),
                                        amount_grains: tip.amount_grains,
                                        fee_grains: 0,
                                        timestamp: tip.created_at,
                                        memo: if tip.comment.trim().is_empty() {
                                            "Incoming Scruple tip".to_string()
                                        } else {
                                            tip.comment.clone()
                                        },
                                        reference: Some(tip.event_id.clone()),
                                        counterparty_pubkey: Some(tip.sender_pubkey.clone()),
                                    })
                                    .await;
                                sync_signals_from_engines(pair);
                            }
                            r
                        }
                        None => Err(nostrblue_scruple::ScrupleError::InvalidArgument(
                            "Scruple wallet not initialized".into(),
                        )),
                    }
                };

                match claim_res {
                    Ok(_) => {
                        record_verified_commitments_for_raw_token(&tip.raw_token);
                        CLAIMED_KEYS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(ckey);
                        tip.status = PendingTipStatus::Claimed;
                        claimed_count += 1;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let lower = msg.to_ascii_lowercase();
                        // Already spent/claimed (SIP-0002 code 4002 NULLIFIER_ALREADY_SPENT, local
                        // duplicate claim, or double spend). Never treat 4003 (NULLIFIER_PENDING) or
                        // 1003 (BODY_TOO_LARGE) as claimed.
                        let is_already_claimed = matches!(
                            &e,
                            nostrblue_scruple::ScrupleError::Api { code: 4002, .. }
                        ) || lower.contains("already spent")
                            || lower.contains("already been claimed")
                            || lower.contains("already claimed")
                            || lower.contains("double spend");
                        if is_already_claimed {
                            CLAIMED_KEYS
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(ckey);
                            tip.status = PendingTipStatus::Claimed;
                        } else {
                            tip.status = PendingTipStatus::Failed(msg);
                        }
                    }
                }
                updated_pending.retain(|p| p.event_id != tip.event_id);
                updated_pending.push(tip);
            }
        }
    }

    updated_pending.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    updated_pending.truncate(100);
    SCRUPLE_WALLET.resolve().pending_tips().set(updated_pending);
    Ok(claimed_count)
}

fn record_verified_commitments_for_raw_token(raw_token: &str) {
    if let Ok(decoded_tok) = nostrblue_protocol::scruple_tips::decode_scash_token_offline(raw_token)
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
}
