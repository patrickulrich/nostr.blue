//! Nostr Bitcoin Cash Address Discovery (`kind:10133`, `kind:30078`, `kind:0`),
//! 3-Layer Interop Publishing, Canonical (`kind:9323`) + Legacy (`kind:9735` `#bch-tip`)
//! Tip Sending, and Live Incoming Tip Subscription (`SubTarget::AutoMulti`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::{EventBuilder, FinalizeEvent, Kind};
use nostr::filter::Filter;
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip01::Metadata;
use nostr::types::Timestamp;
use nostrblue_protocol::bch_types::StrandedTipReceipt;
use nostrblue_protocol::bch_tips::{
    build_bch_tip_tags, build_legacy_bch_address_tags, build_legacy_bch_tip_event_parts,
    compute_bch_tip_op_return, normalize_cashaddr, parse_bch_tip_event, parse_cashaddr_mainnet,
    parse_kind0_bch_address, parse_legacy_30078_bch_address, strip_cashaddr_prefix,
    BchTipReceiptParams, KIND_BCH_TIP, LEGACY_BCH_ADDRESS_D_TAG, LEGACY_BCH_TIP_TAG,
};

use super::init::{self, clear_stranded_receipt, record_stranded_receipt, update_bch_prefs};
use super::signals::{
    cache_recipient_info, peek_recipient_info, BchRecipientInfo, BchWalletStoreStoreExt, BCH_WALLET,
};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::subscription_manager::{self, SpawnedSubscription, SubTarget};
use crate::stores::{auth_store, relay};
use crate::utils::nips::nipa3::{self, KIND_PAYMENT_TARGETS};

const ADDRESS_NEGATIVE_COOLDOWN_SECS: u64 = 120;
const ADDRESS_BATCH_DEBOUNCE_MS: u32 = 200;
const ADDRESS_BATCH_CHUNK: usize = 50;

/// Negative cache (`pubkey_hex -> retry_after_secs`) preventing repeat queries for authors without BCH.
static ADDRESS_NEGATIVE_CACHE: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Default)]
struct AddressBatchQueue {
    pending: HashSet<String>,
    scheduled: bool,
}

static ADDRESS_BATCH_QUEUE: LazyLock<Mutex<AddressBatchQueue>> =
    LazyLock::new(|| Mutex::new(AddressBatchQueue::default()));

static IN_FLIGHT_TIP_TARGETS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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
            return Err("A Bitcoin Cash tip to this recipient is already being sent…".to_string());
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

/// Clear all session tip caches and drop live tip subscription (called on logout).
pub fn clear_tip_session_caches() {
    stop_live_bch_tip_subscription();
    ADDRESS_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let mut q = ADDRESS_BATCH_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    q.pending.clear();
    q.scheduled = false;
    IN_FLIGHT_TIP_TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Invalidate cached discovery & negative-cache entry for `pubkey_hex` (e.g. manual refresh or profile edit).
pub fn invalidate_recipient_bch_cache(pubkey_hex: &str) {
    use crate::stores::entity_store::EntityStoreExt;
    let key = pubkey_hex.trim().to_ascii_lowercase();
    ADDRESS_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    if dioxus::core::Runtime::try_current().is_some() {
        super::signals::BCH_ADDRESS_CACHE.resolve().remove_entry(&key);
    }
}

/// Queue a pubkey for debounced multi-source BCH CashAddr discovery (`kind:10133`, `30078`, `0`).
pub fn queue_bch_address_request(pubkey_hex: String) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.len() != 64 || peek_recipient_info(&pk).is_some() {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    if ADDRESS_NEGATIVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&pk)
        .is_some_and(|&until| now < until)
    {
        return;
    }

    let should_spawn = {
        let mut q = ADDRESS_BATCH_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.pending.insert(pk);
        if !q.scheduled {
            q.scheduled = true;
            true
        } else {
            false
        }
    };

    if should_spawn {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind("bch_address_batch", async move {
            crate::platform::timer::sleep_ms(ADDRESS_BATCH_DEBOUNCE_MS).await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            let batch: Vec<String> = {
                let mut q = ADDRESS_BATCH_QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                q.scheduled = false;
                q.pending.drain().collect()
            };
            for chunk in batch.chunks(ADDRESS_BATCH_CHUNK) {
                if !auth_store::session_current(session_gen) {
                    break;
                }
                let _ = fetch_recipient_bch_info_batch(chunk, false).await;
            }
        });
    }
}

/// Discover a single recipient's mainnet Bitcoin Cash receiving addresses across
/// NIP-A3 (`kind:10133`), legacy `kind:30078` (`d = "bchnostr/bch-address"`), and `kind:0`.
pub async fn fetch_recipient_bch_info(
    pubkey_hex: &str,
    force_refresh: bool,
) -> Option<BchRecipientInfo> {
    let key = pubkey_hex.trim().to_ascii_lowercase();
    if key.len() != 64 {
        return None;
    }
    if !force_refresh {
        if let Some(cached) = peek_recipient_info(&key) {
            return Some(cached);
        }
    } else {
        invalidate_recipient_bch_cache(&key);
    }
    let mut map = fetch_recipient_bch_info_batch(std::slice::from_ref(&key), force_refresh).await;
    map.remove(&key)
}

/// Batch-discover up to 50 pubkeys' BCH CashAddrs using:
/// 1. Local SDK database check first
/// 2. ONE `FetchTarget::Auto(vec![filter_10133_0, filter_30078_d])` under `FetchProfile::Discovery`
/// 3. `relay::nip65::fetch_events_from_indexers` for `kind:0` profile metadata
pub async fn fetch_recipient_bch_info_batch(
    pubkeys_hex: &[String],
    force_refresh: bool,
) -> HashMap<String, BchRecipientInfo> {
    let session_gen = auth_store::session_generation();
    let mut result: HashMap<String, BchRecipientInfo> = HashMap::new();
    let now = crate::platform::timestamp::now_secs();

    let mut to_fetch: Vec<PublicKey> = Vec::new();
    let mut to_fetch_hex: Vec<String> = Vec::new();

    for raw in pubkeys_hex {
        let hex_pk = raw.trim().to_ascii_lowercase();
        if !force_refresh {
            if let Some(cached) = peek_recipient_info(&hex_pk) {
                result.insert(hex_pk, cached);
                continue;
            }
            if ADDRESS_NEGATIVE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&hex_pk)
                .is_some_and(|&until| now < until)
            {
                continue;
            }
        }
        if let Ok(pk) = PublicKey::parse(&hex_pk) {
            to_fetch.push(pk);
            to_fetch_hex.push(hex_pk);
        }
    }

    if to_fetch.is_empty() {
        return result;
    }

    // Two distinct NIP-01 OR'd filters: NEVER attach `#d` onto the `10133`/`0` filter!
    let filter_10133_0 = Filter::new()
        .authors(to_fetch.clone())
        .kinds([Kind::Custom(KIND_PAYMENT_TARGETS), Kind::Metadata]);
    let filter_30078_d = Filter::new()
        .authors(to_fetch.clone())
        .kind(Kind::ApplicationSpecificData)
        .identifier(LEGACY_BCH_ADDRESS_D_TAG);

    let mut all_events: Vec<nostr::event::Event> = Vec::new();

    // 1. Fast local DB check first.
    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter_10133_0.clone()).await {
            all_events.extend(local);
        }
        if let Ok(local) = client.database().query(filter_30078_d.clone()).await {
            all_events.extend(local);
        }
    }

    // 2. Network fetch under FetchProfile::Discovery (3s min-collect floor prevents fast-EOSE truncation).
    if let Ok(remote) = nostr_client::fetch(
        FetchTarget::Auto(vec![filter_10133_0, filter_30078_d]),
        FetchProfile::Discovery,
    )
    .await
    {
        all_events.extend(remote);
    }

    // 3. Indexer fallback for `kind:0` (DISCOVERY-only indexers cannot be reached by plain fetch).
    let filter_kind0_idx = Filter::new().authors(to_fetch).kind(Kind::Metadata);
    if let Some(client) = nostr_client::get_client()
        && let Ok(idx_events) =
            relay::nip65::fetch_events_from_indexers(&client, filter_kind0_idx, Duration::from_secs(4))
                .await
    {
        all_events.extend(idx_events);
    }

    if !auth_store::session_current(session_gen) {
        return result;
    }

    // Reduce to newest verified event per (author, kind) for deterministic precedence resolution.
    let (newest_10133, newest_30078, newest_kind0) = reduce_verified_recipient_events(all_events);

    for pk_hex in to_fetch_hex {
        let mut addresses: Vec<String> = Vec::new();
        let mut has_nip_a3 = false;
        let mut has_legacy_30078 = false;
        let mut has_kind0 = false;

        // Precedence 1: NIP-A3 kind:10133 `"bitcoincash"` (and `"bch"` alias).
        if let Some(ev) = newest_10133.get(&pk_hex) {
            for target in nipa3::parse_payto_targets(ev) {
                if target.payto_type == "bitcoincash"
                    && let Ok(norm) = normalize_cashaddr(&target.address)
                {
                    has_nip_a3 = true;
                    if !addresses.contains(&norm) {
                        addresses.push(norm);
                    }
                }
            }
        }

        // Precedence 2: Legacy kind:30078 `d = "bchnostr/bch-address"`.
        if let Some(ev) = newest_30078.get(&pk_hex)
            && let Some(norm) = parse_legacy_30078_bch_address(ev)
        {
            has_legacy_30078 = true;
            if !addresses.contains(&norm) {
                addresses.push(norm);
            }
        }

        // Precedence 3: Profile kind:0 `bch_address` (or cached profile fallback).
        let kind0_addr = newest_kind0
            .get(&pk_hex)
            .and_then(|ev| parse_kind0_bch_address(&ev.content))
            .or_else(|| {
                crate::stores::profiles::get_cached_profile(&pk_hex)
                    .and_then(|p| p.bch_address)
                    .and_then(|a| normalize_cashaddr(&a).ok())
            });
        if let Some(norm) = kind0_addr {
            has_kind0 = true;
            if !addresses.contains(&norm) {
                addresses.push(norm);
            }
        }

        if !addresses.is_empty() {
            let info = BchRecipientInfo {
                pubkey: pk_hex.clone(),
                addresses: addresses.clone(),
                has_nip_a3,
                has_legacy_30078,
                has_kind0,
                updated_at: now,
            };
            cache_recipient_info(info.clone());
            // Immediately wake any feed/notification tip events waiting on this recipient's address!
            super::verifier::drain_tip_events_for_resolved_address(&pk_hex, &addresses);
            result.insert(pk_hex, info);
        } else {
            ADDRESS_NEGATIVE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pk_hex, now.saturating_add(ADDRESS_NEGATIVE_COOLDOWN_SECS));
        }
    }

    result
}

type ReducedRecipientEvents = (
    HashMap<String, nostr::event::Event>,
    HashMap<String, nostr::event::Event>,
    HashMap<String, nostr::event::Event>,
);

/// Verify signatures & IDs (`ev.verify().is_ok()`) BEFORE reducing `kind:10133`,
/// `kind:30078` (`d = "bchnostr/bch-address"`), and `kind:0` events per author using
/// canonical NIP-01 tie-breaking (`created_at` desc, `id` asc).
fn reduce_verified_recipient_events(
    events: impl IntoIterator<Item = nostr::event::Event>,
) -> ReducedRecipientEvents {
    let mut newest_10133: HashMap<String, nostr::event::Event> = HashMap::new();
    let mut newest_30078: HashMap<String, nostr::event::Event> = HashMap::new();
    let mut newest_kind0: HashMap<String, nostr::event::Event> = HashMap::new();

    let is_newer = |cand: &nostr::event::Event, cur: &nostr::event::Event| -> bool {
        (cand.created_at, std::cmp::Reverse(cand.id)) > (cur.created_at, std::cmp::Reverse(cur.id))
    };

    for ev in events {
        if ev.verify().is_err() {
            continue;
        }
        let author = ev.pubkey.to_hex();
        match ev.kind {
            k if k.as_u16() == KIND_PAYMENT_TARGETS => {
                newest_10133
                    .entry(author)
                    .and_modify(|cur| {
                        if is_newer(&ev, cur) {
                            *cur = ev.clone();
                        }
                    })
                    .or_insert(ev);
            }
            Kind::ApplicationSpecificData => {
                // Reduce ALL verified events matching `d = "bchnostr/bch-address"` by newest
                // `created_at` BEFORE parsing content so a newer empty tombstone (`content == ""`)
                // properly clears deleted addresses instead of resurrecting an older cached event!
                if ev.tags.identifier().as_deref() == Some(LEGACY_BCH_ADDRESS_D_TAG) {
                    newest_30078
                        .entry(author)
                        .and_modify(|cur| {
                            if is_newer(&ev, cur) {
                                *cur = ev.clone();
                            }
                        })
                        .or_insert(ev);
                }
            }
            Kind::Metadata => {
                newest_kind0
                    .entry(author)
                    .and_modify(|cur| {
                        if is_newer(&ev, cur) {
                            *cur = ev.clone();
                        }
                    })
                    .or_insert(ev);
            }
            _ => {}
        }
    }

    (newest_10133, newest_30078, newest_kind0)
}

/// Publish the signed-in user's mainnet CashAddr across:
/// 1. Canonical NIP-A3 `kind:10133` (`["payto", "bitcoincash", "bitcoincash:q..."]`)
/// 2. When `legacy_interop_writes` is ON:
///    - Legacy `kind:30078` (`d = "bchnostr/bch-address"`, content `bitcoincash:q...`)
///    - Safe read-modify-write `kind:0` `bch_address` (bare CashAddr payload `q...`) via
///      native `Metadata.custom` + `nostr_client::publish_metadata_with_extra_tags` (preserving
///      existing `kind:0` tags and aborting safely if no verified existing `kind:0` profile with
///      identity fields exists!).
pub async fn publish_my_bch_address(
    cashaddr: &str,
    legacy_interop_override: Option<bool>,
) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to publish your Bitcoin Cash address".to_string());
    }
    let pk_hex = init::active_pubkey_hex().ok_or("Not authenticated")?;
    let canonical = normalize_cashaddr(cashaddr).map_err(|e| e.to_string())?;
    let bare_payload = strip_cashaddr_prefix(&canonical).map_err(|e| e.to_string())?;
    let write_legacy = legacy_interop_override.unwrap_or_else(|| {
        if dioxus::core::Runtime::try_current().is_some() {
            BCH_WALLET.resolve().prefs().peek().legacy_interop_writes
        } else {
            true
        }
    });

    // 1. Canonical NIP-A3 kind:10133 safe read-modify-write + indexer broadcast.
    let my_pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
    init::ensure_bch_session_matches(session_gen, &pk_hex)?;
    nipa3::upsert_payment_target("bitcoincash", &canonical).await?;
    init::ensure_bch_session_matches(session_gen, &pk_hex)?;

    // 2. Legacy ecosystem writes (default ON, toggleable).
    let mut updated_kind0 = false;
    if write_legacy {
        let legacy_30078 = EventBuilder::new(Kind::ApplicationSpecificData, canonical.clone())
            .tags(build_legacy_bch_address_tags());
        init::ensure_bch_session_matches(session_gen, &pk_hex)?;
        if let Err(e) = publish_queue::enqueue_builder(legacy_30078, QueueEventType::Bch).await {
            log::warn!("Legacy kind:30078 BCH address publish skipped: {e}");
        }
        init::ensure_bch_session_matches(session_gen, &pk_hex)?;

        // Safe read-modify-write `kind:0`: ONLY update when a verified existing profile
        // is loaded (never overwrite an unverified/empty kind:0!).
        if let Ok(true) =
            merge_bch_address_into_existing_kind0_for_session(session_gen, &my_pk, Some(&bare_payload))
                .await
        {
            updated_kind0 = true;
        }
        init::ensure_bch_session_matches(session_gen, &pk_hex)?;
    }

    // Refresh local cache & prefs immediately.
    init::ensure_bch_session_matches(session_gen, &pk_hex)?;
    let now = crate::platform::timestamp::now_secs();
    invalidate_recipient_bch_cache(&pk_hex);
    cache_recipient_info(BchRecipientInfo {
        pubkey: pk_hex.clone(),
        addresses: vec![canonical.clone()],
        has_nip_a3: true,
        has_legacy_30078: write_legacy,
        has_kind0: updated_kind0,
        updated_at: now,
    });
    update_bch_prefs(|p| p.last_published_address = Some(canonical.clone()));

    Ok(canonical)
}

/// Safely merge (or clear) `bch_address` on an existing verified `kind:0` profile event using
/// native `nostr 0.45` `Metadata.custom` (`#[serde(flatten)]`) +
/// `nostr_client::publish_metadata_with_extra_tags` so existing `kind:0` tags (such as
/// `["clink_offer", ...]`) are preserved intact.
///
/// Aborts safely (`Ok(false)`) if no existing `kind:0` with identity fields can be loaded.
pub async fn merge_bch_address_into_existing_kind0(
    my_pk: &PublicKey,
    bare_cashaddr: Option<&str>,
) -> Result<bool, String> {
    let session_gen = auth_store::session_generation();
    merge_bch_address_into_existing_kind0_for_session(session_gen, my_pk, bare_cashaddr).await
}

async fn merge_bch_address_into_existing_kind0_for_session(
    session_gen: u64,
    my_pk: &PublicKey,
    bare_cashaddr: Option<&str>,
) -> Result<bool, String> {
    let my_pk_hex = my_pk.to_hex();
    init::ensure_bch_session_matches(session_gen, &my_pk_hex)?;

    let filter = Filter::new().author(*my_pk).kind(Kind::Metadata).limit(5);
    let mut candidates = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter.clone()).await {
            candidates.extend(local);
        }
        init::ensure_bch_session_matches(session_gen, &my_pk_hex)?;
        if let Ok(idx) =
            relay::nip65::fetch_events_from_indexers(&client, filter.clone(), Duration::from_secs(4))
                .await
        {
            candidates.extend(idx);
        }
        init::ensure_bch_session_matches(session_gen, &my_pk_hex)?;
    }
    if let Ok(remote) = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery).await {
        candidates.extend(remote);
    }
    init::ensure_bch_session_matches(session_gen, &my_pk_hex)?;

    let Some(newest) = candidates
        .into_iter()
        .filter(|e| e.kind == Kind::Metadata && e.pubkey == *my_pk && e.verify().is_ok())
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    else {
        log::info!("Skipping kind:0 bch_address merge: no verified existing kind:0 profile found");
        return Ok(false);
    };

    let Ok(mut metadata) = Metadata::from_json(&newest.content) else {
        log::warn!("Skipping kind:0 bch_address merge: existing kind:0 JSON failed to parse");
        return Ok(false);
    };

    // Guard against clobbering a profile whose existing identity fields weren't populated.
    let has_identity = metadata.name.as_deref().is_some_and(|s| !s.trim().is_empty())
        || metadata
            .display_name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || metadata.about.as_deref().is_some_and(|s| !s.trim().is_empty())
        || metadata.picture.is_some();
    if !has_identity {
        log::info!("Skipping kind:0 bch_address merge: existing kind:0 lacks identity fields");
        return Ok(false);
    }

    let current = metadata
        .custom
        .get("bch_address")
        .and_then(|v| v.as_str())
        .map(str::trim);
    match bare_cashaddr.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bare) => {
            if current == Some(bare) {
                return Ok(true);
            }
            metadata.custom.insert(
                "bch_address".to_string(),
                serde_json::Value::String(bare.to_string()),
            );
        }
        None => {
            if current.is_none() {
                return Ok(false);
            }
            metadata.custom.remove("bch_address");
        }
    }

    init::ensure_bch_session_matches(session_gen, &my_pk_hex)?;
    let extra_tags: Vec<nostr::event::Tag> = newest.tags.iter().cloned().collect();
    nostr_client::publish_metadata_with_extra_tags(metadata, extra_tags).await?;
    Ok(true)
}

/// Request payload for sending a social Bitcoin Cash tip from `ZapModal`.
#[derive(Clone, Debug)]
pub struct SendBchTipRequest {
    pub recipient_pubkey: String,
    pub recipient_address: String,
    pub amount_sats: u64,
    pub comment: String,
    pub target_event_id: Option<String>,
    pub target_relay_hint: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub anonymous: bool,
    pub is_superchat: bool,
}

/// Outcome of sending a social Bitcoin Cash tip.
#[derive(Clone, Debug)]
pub struct SendBchTipOutcome {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub receipt_event_id: Option<String>,
}

/// Broadcast an on-chain Bitcoin Cash tip (with optional `"NBT1"` `OP_RETURN` context binding),
/// publish canonical NBIP-05 `kind:9323`, and optionally dual-publish a silent best-effort
/// legacy `kind:9735` `#bch-tip` receipt.
pub async fn send_bch_tip(req: SendBchTipRequest) -> Result<SendBchTipOutcome, String> {
    let session_gen = auth_store::session_generation();
    let sender_pk_opt = init::active_pubkey_hex();
    let decoded_addr = parse_cashaddr_mainnet(&req.recipient_address).map_err(|e| e.to_string())?;
    let dust_floor = decoded_addr.dust_floor_sats();
    if req.amount_sats < dust_floor {
        return Err(format!(
            "Minimum Bitcoin Cash tip is {dust_floor} sats"
        ));
    }
    let recipient_pk_hex = req.recipient_pubkey.trim().to_ascii_lowercase();
    if let Some(ref my_pk) = sender_pk_opt
        && my_pk.trim().eq_ignore_ascii_case(&recipient_pk_hex)
    {
        return Err("You cannot tip yourself.".to_string());
    }
    let canonical_addr = decoded_addr.encode();

    let lock_key = format!(
        "{}:{}",
        recipient_pk_hex,
        req.target_event_id.as_deref().unwrap_or("profile")
    );
    let _in_flight = InFlightTargetGuard::try_acquire(lock_key)?;

    let (use_op_return, write_legacy) = if dioxus::core::Runtime::try_current().is_some() {
        let prefs = BCH_WALLET.resolve().prefs().peek().clone();
        (prefs.include_op_return_binding, prefs.legacy_interop_writes)
    } else {
        (true, true)
    };

    let op_return_bytes = if use_op_return {
        Some(compute_bch_tip_op_return(
            &recipient_pk_hex,
            req.target_event_id.as_deref(),
            req.target_coordinate.as_deref(),
        )?)
    } else {
        None
    };

    let local_memo = if req.comment.trim().is_empty() {
        Some(format!("BCH tip to {}", nostrblue_protocol::truncate_pubkey(&recipient_pk_hex)))
    } else {
        Some(format!("Tip: {}", req.comment.trim()))
    };

    // 1. Broadcast on-chain BCH transaction FIRST (0% platform fee!).
    let sent = init::send_bch(
        &canonical_addr,
        req.amount_sats,
        op_return_bytes.as_ref().map(|b| b.as_slice()),
        local_memo,
        None,
    )
    .await
    .map_err(|e| e.to_string())?;

    // 2. Build & publish canonical NBIP-05 kind:9323 receipt (with stranded-receipt safety).
    let amount_usd = crate::services::payments::btc_price::bch_sats_to_fiat(req.amount_sats, "USD");
    let receipt_params = BchTipReceiptParams {
        txid: &sent.txid,
        vout: sent.recipient_vout,
        amount_sats: sent.amount_sats,
        amount_usd,
        recipient_pubkey: &recipient_pk_hex,
        recipient_address: &canonical_addr,
        target_event_id: req.target_event_id.as_deref(),
        target_relay_hint: req.target_relay_hint.as_deref(),
        target_coordinate: req.target_coordinate.as_deref(),
        target_kind: req.target_kind,
        is_superchat: req.is_superchat,
    };

    let recipient_relays = resolve_recipient_read_relays(&recipient_pk_hex).await;
    let session_still_valid = match sender_pk_opt.as_deref() {
        Some(pk) => init::ensure_bch_session_matches(session_gen, pk).is_ok(),
        None => auth_store::session_current(session_gen),
    };
    if !session_still_valid {
        log::warn!(
            "BCH tip tx {} broadcast on-chain, but active session changed before Nostr receipt publish; skipping cross-account signing",
            sent.txid
        );
        return Ok(SendBchTipOutcome {
            txid: sent.txid,
            vout: sent.recipient_vout,
            amount_sats: sent.amount_sats,
            fee_sats: sent.fee_sats,
            receipt_event_id: None,
        });
    }

    let receipt_result = publish_canonical_9323_receipt(
        &receipt_params,
        &req.comment,
        req.anonymous,
        &recipient_relays,
    )
    .await;

    let session_still_valid = match sender_pk_opt.as_deref() {
        Some(pk) => init::ensure_bch_session_matches(session_gen, pk).is_ok(),
        None => auth_store::session_current(session_gen),
    };

    let receipt_event_id = match receipt_result {
        Ok(ev_id) => Some(ev_id),
        Err(err) => {
            log::warn!(
                "BCH tx {} broadcast on-chain, but kind:9323 receipt publish failed ({err}); saving stranded receipt",
                sent.txid
            );
            if session_still_valid {
                record_stranded_receipt(StrandedTipReceipt {
                    txid: sent.txid.clone(),
                    vout: sent.recipient_vout,
                    amount_sats: sent.amount_sats,
                    recipient_pubkey: recipient_pk_hex.clone(),
                    recipient_address: canonical_addr.clone(),
                    target_event_id: req.target_event_id.clone(),
                    target_coordinate: req.target_coordinate.clone(),
                    target_kind: req.target_kind,
                    comment: req.comment.clone(),
                    created_at_secs: crate::platform::timestamp::now_secs(),
                    anonymous: req.anonymous,
                    is_superchat: req.is_superchat,
                    target_relay_hint: req.target_relay_hint.clone(),
                })
                .await;
            }
            None
        }
    };

    // 3. Best-effort silent legacy kind:9735 #bch-tip dual-write (when legacy_interop_writes ON).
    let session_still_valid = match sender_pk_opt.as_deref() {
        Some(pk) => init::ensure_bch_session_matches(session_gen, pk).is_ok(),
        None => auth_store::session_current(session_gen),
    };
    if write_legacy && session_still_valid {
        let _ = publish_legacy_9735_receipt_silent(
            &receipt_params,
            req.anonymous,
            &recipient_relays,
        )
        .await;
    }

    // 4. Immediately credit our own verified tip in local feed verifier + INTERACTION_REGISTRY,
    //    preserving the actual `NBT1` OP_RETURN commitment bytes so `op_return_bound` is exact!
    if auth_store::session_current(session_gen) {
        super::verifier::record_locally_sent_verified_tip_with_op_return(
            &sent.txid,
            sent.recipient_vout,
            sent.amount_sats,
            &recipient_pk_hex,
            req.target_event_id.as_deref(),
            req.target_coordinate.as_deref(),
            op_return_bytes.map(|b| b.to_vec()),
            !req.anonymous,
        );
    }

    Ok(SendBchTipOutcome {
        txid: sent.txid,
        vout: sent.recipient_vout,
        amount_sats: sent.amount_sats,
        fee_sats: sent.fee_sats,
        receipt_event_id,
    })
}

/// Retry publishing a stranded canonical `kind:9323` tip receipt without re-spending BCH,
/// strictly preserving original `anonymous` & `is_superchat` settings and optional legacy dual-write.
pub async fn retry_stranded_tip_receipt(receipt: &StrandedTipReceipt) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = init::active_pubkey_hex();
    let params = BchTipReceiptParams {
        txid: &receipt.txid,
        vout: receipt.vout,
        amount_sats: receipt.amount_sats,
        amount_usd: crate::services::payments::btc_price::bch_sats_to_fiat(receipt.amount_sats, "USD"),
        recipient_pubkey: &receipt.recipient_pubkey,
        recipient_address: &receipt.recipient_address,
        target_event_id: receipt.target_event_id.as_deref(),
        target_relay_hint: receipt.target_relay_hint.as_deref(),
        target_coordinate: receipt.target_coordinate.as_deref(),
        target_kind: receipt.target_kind,
        is_superchat: receipt.is_superchat,
    };
    let recipient_relays = resolve_recipient_read_relays(&receipt.recipient_pubkey).await;
    if let Some(ref pk) = expected_pk {
        init::ensure_bch_session_matches(session_gen, pk)?;
    } else if !auth_store::session_current(session_gen) {
        return Err("Session changed; aborting BCH tip receipt retry.".to_string());
    }
    let ev_id = publish_canonical_9323_receipt(
        &params,
        &receipt.comment,
        receipt.anonymous,
        &recipient_relays,
    )
    .await?;
    if let Some(ref pk) = expected_pk {
        init::ensure_bch_session_matches(session_gen, pk)?;
    } else if !auth_store::session_current(session_gen) {
        return Ok(ev_id);
    }
    let write_legacy = if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().prefs().peek().legacy_interop_writes
    } else {
        true
    };
    if write_legacy {
        let _ = publish_legacy_9735_receipt_silent(
            &params,
            receipt.anonymous,
            &recipient_relays,
        )
        .await;
    }
    if auth_store::session_current(session_gen) {
        clear_stranded_receipt(&receipt.txid).await;
    }
    Ok(ev_id)
}

async fn publish_canonical_9323_receipt(
    params: &BchTipReceiptParams<'_>,
    comment: &str,
    anonymous: bool,
    recipient_relays: &[String],
) -> Result<String, String> {
    let tags = build_bch_tip_tags(params)?;
    let builder = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), comment.trim()).tags(tags);
    if anonymous {
        let ephem = Keys::generate();
        let signed = builder
            .finalize(&ephem)
            .map_err(|e| format!("Failed to sign anonymous kind:9323 tip: {e}"))?;
        let ev_id = signed.id.to_hex();
        publish_queue::enqueue_to_relays_and_outbox(signed, QueueEventType::Bch, recipient_relays)
            .await;
        Ok(ev_id)
    } else {
        let ev = publish_queue::enqueue_builder_to_relays_and_outbox(
            builder,
            QueueEventType::Bch,
            recipient_relays,
        )
        .await?;
        Ok(ev.id.to_hex())
    }
}

async fn publish_legacy_9735_receipt_silent(
    params: &BchTipReceiptParams<'_>,
    anonymous: bool,
    recipient_relays: &[String],
) -> Result<String, String> {
    let (content, tags) = build_legacy_bch_tip_event_parts(params)?;
    let builder = EventBuilder::new(Kind::ZapReceipt, content).tags(tags);
    if anonymous {
        let ephem = Keys::generate();
        let signed = builder
            .finalize(&ephem)
            .map_err(|e| format!("Failed to sign anonymous legacy kind:9735 tip: {e}"))?;
        let ev_id = signed.id.to_hex();
        publish_queue::enqueue_best_effort_silent_to_relays_and_outbox(
            signed,
            QueueEventType::Bch,
            recipient_relays,
        )
        .await;
        Ok(ev_id)
    } else {
        let ev = publish_queue::enqueue_builder_best_effort_silent_to_relays_and_outbox(
            builder,
            QueueEventType::Bch,
            recipient_relays,
        )
        .await?;
        Ok(ev.id.to_hex())
    }
}

async fn resolve_recipient_read_relays(recipient_pubkey_hex: &str) -> Vec<String> {
    let Ok(pk) = PublicKey::parse(recipient_pubkey_hex) else {
        return Vec::new();
    };
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let filter = Filter::new().author(pk).kind(Kind::RelayList).limit(5);
    let mut candidates = Vec::new();
    if let Ok(events) = client.database().query(filter.clone()).await {
        candidates.extend(events);
    }
    // DISCOVERY-only indexers hold kind:10002 when absent from local DB.
    if candidates.is_empty()
        && let Ok(idx_events) =
            relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(3)).await
    {
        candidates.extend(idx_events);
    }
    let mut urls = Vec::new();
    if let Some(ev) = candidates
        .into_iter()
        .filter(|e| e.kind == Kind::RelayList && e.pubkey == pk && e.verify().is_ok())
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        for r in relay::nip65::parse_relay_list_event(&ev) {
            if r.read {
                let u = r.url.trim().trim_end_matches('/').to_string();
                if (u.starts_with("wss://") || u.starts_with("ws://")) && !urls.contains(&u) {
                    urls.push(u);
                }
            }
        }
    }
    urls.truncate(6);
    urls
}

/// Start live incoming BCH tip subscription (`kind:9323` OR legacy `kind:9735` `#bch-tip`)
/// strictly via `SubTarget::AutoMulti` (two separate NIP-01 filters!), gated on
/// `HAS_SIGNER` and `USER_RELAYS_APPLIED` (`relay::wait_for_user_relays`).
pub fn start_live_bch_tip_subscription() {
    if dioxus::core::Runtime::try_current().is_none() || !*nostr_client::HAS_SIGNER.peek() {
        return;
    }
    let Some(pk_hex) = init::active_pubkey_hex() else {
        return;
    };
    let Ok(my_pk) = PublicKey::parse(&pk_hex) else {
        return;
    };
    let session_gen = auth_store::session_generation();
    let sub_gen = LIVE_TIP_SUB_GEN.fetch_add(1, Ordering::SeqCst) + 1;

    crate::platform::spawn::spawn_forever_catch_unwind("bch_incoming_tips_sub", async move {
        if !*relay::USER_RELAYS_APPLIED.peek() {
            let _ = relay::wait_for_user_relays(Duration::from_secs(8), "bch_incoming_tips_sub")
                .await;
        }
        if !auth_store::session_current(session_gen)
            || LIVE_TIP_SUB_GEN.load(Ordering::SeqCst) != sub_gen
            || !*nostr_client::HAS_SIGNER.peek()
            || !*relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let Some(client) = nostr_client::get_client() else {
            return;
        };
        let since = Timestamp::from(crate::platform::timestamp::now_secs().saturating_sub(300));
        let filter_9323_p = Filter::new()
            .kind(Kind::Custom(KIND_BCH_TIP))
            .pubkey(my_pk)
            .since(since);
        let filter_9735_p_bch = Filter::new()
            .kind(Kind::ZapReceipt)
            .pubkey(my_pk)
            .hashtag(LEGACY_BCH_TIP_TAG)
            .since(since);

        let is_stale = subscription_manager::stale_check(move || {
            !auth_store::session_current(session_gen)
                || LIVE_TIP_SUB_GEN.load(Ordering::SeqCst) != sub_gen
        });
        let on_event = subscription_manager::on_event(move |event: &nostr::event::Event| {
            if !auth_store::session_current(session_gen)
                || LIVE_TIP_SUB_GEN.load(Ordering::SeqCst) != sub_gen
            {
                return;
            }
            if let Ok(parsed) = parse_bch_tip_event(event)
                && parsed.recipient_pubkey.eq_ignore_ascii_case(&pk_hex)
            {
                let own_addrs = super::init::all_own_receive_addresses();
                if !own_addrs.is_empty() {
                    super::verifier::enqueue_bch_tip_verification(&[(
                        event.clone(),
                        own_addrs,
                    )]);
                }
            }
        });

        match subscription_manager::spawn_subscription_forever(
            client,
            SubTarget::AutoMulti(vec![filter_9323_p, filter_9735_p_bch]),
            None,
            is_stale,
            on_event,
        )
        .await
        {
            Ok(handle) => {
                if !auth_store::session_current(session_gen)
                    || LIVE_TIP_SUB_GEN.load(Ordering::SeqCst) != sub_gen
                {
                    handle.shutdown().await;
                    return;
                }
                let prev = LIVE_TIP_SUBSCRIPTION
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .replace(handle);
                if let Some(old) = prev {
                    old.shutdown().await;
                }
            }
            Err(e) => {
                log::debug!("BCH incoming tip subscription error: {e}");
            }
        }
    });
}

/// Stop the live incoming BCH tip subscription cleanly.
pub fn stop_live_bch_tip_subscription() {
    LIVE_TIP_SUB_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(old) = LIVE_TIP_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        crate::platform::spawn::spawn_cleanup_catch_unwind("bch_stop_tip_sub", async move {
            old.shutdown().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_verified_recipient_events_rejects_forged_newer_events_and_checks_identifier() {
        let alice = Keys::generate();
        let alice_hex = alice.public_key().to_hex();
        let valid_addr = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";

        let valid_10133 = EventBuilder::new(Kind::Custom(KIND_PAYMENT_TARGETS), "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tag(nostr::event::Tag::custom(
                "payto",
                vec!["bitcoincash".to_string(), valid_addr.to_string()],
            ))
            .finalize(&alice)
            .unwrap();
        let mut forged_10133 = EventBuilder::new(Kind::Custom(KIND_PAYMENT_TARGETS), "")
            .custom_created_at(Timestamp::from(1_700_000_500))
            .tag(nostr::event::Tag::custom(
                "payto",
                vec!["bitcoincash".to_string(), "bitcoincash:invalid".to_string()],
            ))
            .finalize(&alice)
            .unwrap();
        // Tamper with created_at after signing so `verify()` MUST fail.
        forged_10133.created_at = Timestamp::from(1_700_000_999);

        let valid_30078 = EventBuilder::new(Kind::ApplicationSpecificData, valid_addr)
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags(build_legacy_bch_address_tags())
            .finalize(&alice)
            .unwrap();
        let wrong_d_30078 = EventBuilder::new(Kind::ApplicationSpecificData, "")
            .custom_created_at(Timestamp::from(1_700_000_500))
            .tag(nostr::event::Tag::identifier("other/app-data"))
            .finalize(&alice)
            .unwrap();

        let valid_0 = EventBuilder::new(
            Kind::Metadata,
            r#"{"name":"Alice","bch_address":"qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"}"#,
        )
        .custom_created_at(Timestamp::from(1_700_000_000))
        .finalize(&alice)
        .unwrap();
        let mut forged_0 = valid_0.clone();
        forged_0.content = r#"{"name":"Mallory"}"#.to_string();
        forged_0.created_at = Timestamp::from(1_700_000_800);

        let (m10133, m30078, m0) = reduce_verified_recipient_events([
            forged_10133,
            valid_10133.clone(),
            wrong_d_30078,
            valid_30078.clone(),
            forged_0,
            valid_0.clone(),
        ]);

        assert_eq!(m10133.get(&alice_hex).map(|e| e.id), Some(valid_10133.id));
        assert_eq!(m30078.get(&alice_hex).map(|e| e.id), Some(valid_30078.id));
        assert_eq!(m0.get(&alice_hex).map(|e| e.id), Some(valid_0.id));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn merge_bch_address_into_kind0_aborts_when_session_generation_stale() {
        let keys = Keys::generate();
        let stale_gen = auth_store::session_generation().wrapping_add(1);
        let res = merge_bch_address_into_existing_kind0_for_session(
            stale_gen,
            &keys.public_key(),
            Some("qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"),
        )
        .await;
        assert!(
            res.is_err(),
            "stale session generation must abort kind:0 bch_address merge before any fetch or publish"
        );
    }
}
