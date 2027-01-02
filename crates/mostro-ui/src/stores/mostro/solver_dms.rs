//! Solver workbench persistence & Serbero handoff inbox (`mostro` v0.20.5).
//!
//! Persists two encrypted per-account caches so refreshing or switching routes
//! mid-dispute never loses context:
//! 1. `SOLVER_DISPUTE_INFO_MAP`: `dispute_id` → `SolverDisputeInfo` (buyer/seller
//!    pubkeys, order details, trade metadata from `AdminTookDispute`).
//! 2. `SOLVER_DMS`: Serbero / trusted dispute assistant handoff DMs addressed
//!    to the solver key (`Action::SendDm` kind 14).

use nostrblue_protocol::CompactSortExt;
use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use mostro_core::prelude::{Action as MostroAction, Payload as MostroPayload, SolverDisputeInfo};
use nostr::prelude::*;
use nostrblue_mostro::solver_dm::{parse_solver_dm, solver_dm_filter, SolverDm};
use std::collections::HashMap;

const SOLVER_DMS_CACHE_PREFIX: &str = "mostro_solver_dms_v2_";
const SOLVER_INFO_CACHE_PREFIX: &str = "mostro_solver_dispute_info_v2_";
const LEGACY_SOLVER_DMS_CACHE_PREFIX: &str = "mostro_solver_dms_v1_";
const LEGACY_SOLVER_INFO_CACHE_PREFIX: &str = "mostro_solver_dispute_info_v1_";
const SOLVER_CACHE_INDEX_PREFIX: &str = "mostro_solver_cache_index_v1_";
const MAX_SOLVER_DMS: usize = 200;
const MAX_SOLVER_DISPUTE_INFOS: usize = 200;
const HISTORY_WINDOW_SECS: u64 = 7 * 24 * 3600;

/// Reactive inbox of Serbero / assistant handoff DMs (newest first).
pub static SOLVER_DMS: GlobalSignal<Vec<SolverDm>> = Signal::global(Vec::new);

/// Local `PartialEq` wrapper around upstream `mostro_core::dispute::SolverDisputeInfo`
/// so it can live in a `GlobalEntityStore<String, CachedSolverDisputeInfo>` with O(1)
/// per-dispute reactivity.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CachedSolverDisputeInfo(pub SolverDisputeInfo);

impl PartialEq for CachedSolverDisputeInfo {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_string(&self.0).ok() == serde_json::to_string(&other.0).ok()
    }
}

/// O(1) per-dispute reactive persisted map of `dispute_id` → `CachedSolverDisputeInfo`.
pub static SOLVER_DISPUTE_INFO_MAP: GlobalEntityStore<String, CachedSolverDisputeInfo> =
    Global::new(|| EntityMap::new(MAX_SOLVER_DISPUTE_INFOS));

fn normalized_account_pk(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        })
}

fn active_daemon_scope() -> String {
    if dioxus::core::Runtime::try_current().is_none() {
        return "default".to_string();
    }
    super::node_config::try_get()
        .map(|c| c.pubkey.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

fn cache_index_key_for(account_pubkey: Option<&str>) -> Option<String> {
    normalized_account_pk(account_pubkey).map(|pk| format!("{SOLVER_CACHE_INDEX_PREFIX}{pk}"))
}

fn record_solver_cache_key(key: &str) {
    let Some(idx_key) = cache_index_key_for(None) else {
        return;
    };
    let mut keys: Vec<String> = storage::get::<String>(&idx_key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    if !keys.iter().any(|k| k == key) {
        keys.push(key.to_string());
        if let Ok(json) = serde_json::to_string(&keys) {
            let _ = storage::set(&idx_key, &json);
        }
    }
}

fn dms_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    let acct = normalized_account_pk(account_pubkey)?;
    let daemon = active_daemon_scope();
    Some(format!("{SOLVER_DMS_CACHE_PREFIX}{acct}_{daemon}"))
}

fn info_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    let acct = normalized_account_pk(account_pubkey)?;
    let daemon = active_daemon_scope();
    Some(format!("{SOLVER_INFO_CACHE_PREFIX}{acct}_{daemon}"))
}

fn dms_cache_key() -> Option<String> {
    dms_cache_key_for(None)
}

fn info_cache_key() -> Option<String> {
    info_cache_key_for(None)
}

/// Encrypt solver cache JSON to self: prefers `MOSTRO_KEYS.storage_keys`,
/// falling back to loaded `ADMIN_KEYS` so solver-only operators without a
/// trading Funding Key still retain encrypted local solver caches (`L4`).
fn encrypt_solver_json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, String> {
    if let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(value) {
        return Ok(ct);
    }
    let admin = super::admin_keys::try_peek()
        .ok_or_else(|| "Neither Mostro keys nor Admin keys loaded".to_string())?;
    let json = serde_json::to_string(value).map_err(|e| format!("serialize: {e}"))?;
    let pk = admin.keys.public_key();
    crate::stores::private_app_data::encrypt_with_keys(&json, admin.keys.secret_key(), &pk)
}

/// Decrypt solver cache JSON from self: tries `MOSTRO_KEYS.storage_keys` first,
/// then falls back to `ADMIN_KEYS` (`L4`).
fn decrypt_solver_json<T: serde::de::DeserializeOwned>(ct: &str) -> Result<T, String> {
    if let Ok(val) = crate::stores::private_app_data::decrypt_json_from_self::<T>(ct) {
        return Ok(val);
    }
    let admin = super::admin_keys::try_peek()
        .ok_or_else(|| "Neither Mostro keys nor Admin keys loaded".to_string())?;
    let pk = admin.keys.public_key();
    let plaintext = nostr::nips::nip44::decrypt(admin.keys.secret_key(), &pk, ct)
        .map_err(|e| format!("admin NIP-44 decrypt: {e}"))?;
    serde_json::from_str(&plaintext).map_err(|e| format!("decrypted JSON parse: {e}"))
}

fn read_dms_cache() -> Vec<SolverDm> {
    let Some(key) = dms_cache_key() else {
        return Vec::new();
    };
    let Ok(ct) = storage::get::<String>(&key) else {
        return Vec::new();
    };
    decrypt_solver_json::<Vec<SolverDm>>(&ct).unwrap_or_default()
}

fn write_dms_cache(list: &[SolverDm]) {
    let Some(key) = dms_cache_key() else {
        return;
    };
    if let Ok(ct) = encrypt_solver_json(list) {
        let _ = storage::set(&key, &ct);
        record_solver_cache_key(&key);
    }
}

fn read_info_cache() -> HashMap<String, SolverDisputeInfo> {
    let Some(key) = info_cache_key() else {
        return HashMap::new();
    };
    let Ok(ct) = storage::get::<String>(&key) else {
        return HashMap::new();
    };
    decrypt_solver_json::<HashMap<String, SolverDisputeInfo>>(&ct).unwrap_or_default()
}

fn write_info_cache(map: &HashMap<String, SolverDisputeInfo>) {
    let Some(key) = info_cache_key() else {
        return;
    };
    if let Ok(ct) = encrypt_solver_json(map) {
        let _ = storage::set(&key, &ct);
        record_solver_cache_key(&key);
    }
}

pub fn init_from_cache() {
    if SOLVER_DMS.peek().is_empty() {
        let cached = read_dms_cache();
        if !cached.is_empty() {
            *SOLVER_DMS.write() = cached;
        }
    }
    let info_store = SOLVER_DISPUTE_INFO_MAP.resolve();
    if info_store.snapshot_entries().is_empty() {
        let cached = read_info_cache();
        for (k, v) in cached {
            info_store.insert_entry(k, CachedSolverDisputeInfo(v));
        }
    }
}

pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        SOLVER_DMS.write().clear();
        SOLVER_DISPUTE_INFO_MAP.resolve().clear_entries();
    }
}

pub fn reset_for_account(account_pubkey: Option<&str>) {
    if let Some(idx_key) = cache_index_key_for(account_pubkey) {
        if let Ok(json) = storage::get::<String>(&idx_key)
            && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
        {
            for key in keys {
                let _ = storage::delete(&key);
            }
        }
        let _ = storage::delete(&idx_key);
    }
    if let Some(key) = dms_cache_key_for(account_pubkey) {
        let _ = storage::delete(&key);
    }
    if let Some(key) = info_cache_key_for(account_pubkey) {
        let _ = storage::delete(&key);
    }
    if let Some(acct) = normalized_account_pk(account_pubkey) {
        let _ = storage::delete(&format!("{LEGACY_SOLVER_DMS_CACHE_PREFIX}{acct}"));
        let _ = storage::delete(&format!("{LEGACY_SOLVER_INFO_CACHE_PREFIX}{acct}"));
    }
    clear_memory();
}

/// Insert a parsed `SolverDm` into the inbox. Returns `true` if it was newly added.
pub fn upsert_solver_dm(dm: SolverDm, fire_alert: bool) -> bool {
    let mut list = SOLVER_DMS.write();
    if list.iter().any(|existing| existing.event_id == dm.event_id) {
        return false;
    }
    let needs_action = dm.needs_action();
    let dispute_id = dm.dispute_id.clone();
    let reason = dm.reason();
    let created_at = dm.created_at;
    let event_id = dm.event_id.clone();
    list.push(dm);
    list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    list.truncate(MAX_SOLVER_DMS);
    let snapshot = list.clone();
    drop(list);
    write_dms_cache(&snapshot);

    if fire_alert && needs_action {
        let daemon_pk = super::node_config::try_get()
            .map(|c| c.pubkey)
            .unwrap_or_default();
        let title = "Serbero dispute handoff".to_string();
        let body = format!("Dispute needs human solver: {reason}");
        super::notification_store::push(super::notification_store::MostroNotification {
            id: format!("serbero-handoff-{event_id}"),
            order_id: None,
            dispute_id,
            daemon_pubkey: daemon_pk,
            action_str: "serbero-handoff".to_string(),
            title: title.clone(),
            body: body.clone(),
            created_at,
            read_at: None,
        });
        super::notifications::show_notification(&title, &body);
    }
    true
}

/// Mark a handoff DM dismissed so it clears from the active handoff banner.
pub fn dismiss_handoff(event_id: &str) {
    let mut list = SOLVER_DMS.write();
    let mut changed = false;
    for dm in list.iter_mut() {
        if dm.event_id == event_id && !dm.dismissed {
            dm.dismissed = true;
            changed = true;
        }
    }
    if changed {
        let snapshot = list.clone();
        drop(list);
        write_dms_cache(&snapshot);
    }
}

/// Unacknowledged Serbero handoffs requiring human solver takeover (newest first).
pub fn unacknowledged_handoffs() -> Vec<SolverDm> {
    SOLVER_DMS
        .read()
        .iter()
        .filter(|dm| dm.needs_action() && !dm.dismissed)
        .cloned()
        .collect()
}

/// All Serbero / assistant DMs linked to a specific `dispute_id` (chronological).
pub fn dms_for_dispute(dispute_id: &str) -> Vec<SolverDm> {
    let mut list: Vec<SolverDm> = SOLVER_DMS
        .read()
        .iter()
        .filter(|dm| dm.dispute_id.as_deref() == Some(dispute_id))
        .cloned()
        .collect();
    list.sort_compact_by_key(|dm| dm.created_at);
    list
}

/// Persist a `SolverDisputeInfo` snapshot for `dispute_id` so page reloads retain it.
/// Bounded to [`MAX_SOLVER_DISPUTE_INFOS`] entries (evicting oldest by `created_at`).
pub fn save_solver_dispute_info(dispute_id: String, info: SolverDisputeInfo) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = SOLVER_DISPUTE_INFO_MAP.resolve();
    store.insert_entry(dispute_id, CachedSolverDisputeInfo(info));
    let mut snapshot = store.snapshot_entries();
    if snapshot.len() > MAX_SOLVER_DISPUTE_INFOS {
        let mut by_age: Vec<(String, i64)> = snapshot
            .iter()
            .map(|(k, v)| (k.clone(), v.0.created_at))
            .collect();
        by_age.sort_compact_by_key(|(_, ts)| *ts);
        let to_drop = snapshot.len() - MAX_SOLVER_DISPUTE_INFOS;
        for (k, _) in by_age.into_iter().take(to_drop) {
            store.remove_entry(&k);
            snapshot.remove(&k);
        }
    }
    let raw_map: HashMap<String, SolverDisputeInfo> =
        snapshot.into_iter().map(|(k, v)| (k, v.0)).collect();
    write_info_cache(&raw_map);
}

/// O(1) reactively read a persisted `SolverDisputeInfo` for `dispute_id`.
pub fn get_solver_dispute_info(dispute_id: &str) -> Option<SolverDisputeInfo> {
    dioxus::core::Runtime::try_current()?;
    SOLVER_DISPUTE_INFO_MAP
        .resolve()
        .get_tracked(dispute_id)
        .map(|w| w.0)
}

/// Resolve trusted assistant pubkeys from the active daemon config (`serbero` tag).
pub fn trusted_assistant_pubkeys() -> Vec<PublicKey> {
    let mut out = Vec::new();
    let serbero_str = super::node_config::MOSTRO_NODE_INFO
        .peek()
        .as_ref()
        .and_then(|i| i.serbero.clone())
        .or_else(|| super::node_config::try_get().and_then(|c| c.serbero));
    if let Some(raw) = serbero_str
        && let Ok(pk) = PublicKey::parse(raw.trim())
    {
        out.push(pk);
    }
    out
}

/// Backfill the last 7 days of:
/// 1. Admin protocol DMs (`AdminTookDispute`) from the daemon → restores `SOLVER_DISPUTE_INFO_MAP`
/// 2. Serbero handoff DMs (`Action::SendDm`) from trusted assistants → populates `SOLVER_DMS`
pub async fn backfill_solver_inbox(
    admin_keys: &Keys,
    daemon_pk: PublicKey,
    relays: &[String],
) {
    let session = auth_store::session_generation();
    let now_secs = crate::platform::timestamp::now_secs();
    let since = Timestamp::from_secs(now_secs.saturating_sub(HISTORY_WINDOW_SECS));

    let trusted = trusted_assistant_pubkeys();
    let mut filters = vec![Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(admin_keys.public_key())
        .since(since)
        .limit(300)];
    if !trusted.is_empty() {
        filters.push(
            solver_dm_filter(&trusted, admin_keys.public_key())
                .since(since)
                .limit(300),
        );
    }

    let Ok(events) = super::client::fetch_from_daemon_relays(
        relays,
        filters,
        nostr_client::FetchProfile::Slow,
    )
    .await
    else {
        return;
    };
    let daemon_hex = daemon_pk.to_hex();
    let is_still_active_daemon = || {
        auth_store::session_current(session)
            && super::node_config::try_get()
                .is_some_and(|cfg| cfg.pubkey.eq_ignore_ascii_case(&daemon_hex))
    };
    if !is_still_active_daemon() {
        return;
    }

    let mut ordered: Vec<nostr::event::Event> = events;
    ordered.sort_compact_by_key(|e| (e.created_at, e.id));

    for event in ordered {
        if !is_still_active_daemon() {
            return;
        }
        if event.pubkey == daemon_pk {
            if let Ok(Some(unwrapped)) =
                super::client::unwrap_mostro_response_from(&event, admin_keys, &daemon_pk).await
            {
                // Skip our own signed outbound requests when admin == daemon.
                if daemon_pk == admin_keys.public_key() && unwrapped.signature.is_some() {
                    continue;
                }
                let inner = unwrapped.message.get_inner_message_kind();
                match inner.action {
                    MostroAction::AdminTookDispute => {
                        if let Some(MostroPayload::Dispute(dispute_id, Some(info))) =
                            &inner.payload
                        {
                            save_solver_dispute_info(dispute_id.to_string(), info.clone());
                        }
                    }
                    MostroAction::Released => {
                        if let Some(did) = resolve_dispute_id_from_dm(inner) {
                            super::dispute_store::mark_auto_closed_by_release(&did);
                        }
                    }
                    MostroAction::CooperativeCancelAccepted => {
                        if let Some(did) = resolve_dispute_id_from_dm(inner) {
                            super::dispute_store::mark_auto_closed_by_cancel(&did);
                        }
                    }
                    MostroAction::AdminSettled => {
                        if let Some(did) = resolve_dispute_id_from_dm(inner) {
                            super::dispute_store::mark_admin_settled(&did);
                        }
                    }
                    MostroAction::AdminCanceled => {
                        if let Some(did) = resolve_dispute_id_from_dm(inner) {
                            super::dispute_store::mark_admin_canceled(&did);
                        }
                    }
                    _ => {}
                }
            }
        } else if !trusted.is_empty()
            && let Some(dm) = parse_solver_dm(&event, admin_keys, &trusted, now_secs as i64)
        {
            upsert_solver_dm(dm, false);
        }
    }
}

/// Resolve a dispute ID from either `Payload::Dispute(did, _)` or `inner.id`
/// (matching either a stored dispute ID directly or an order UUID in `SOLVER_DISPUTE_INFO_MAP`).
fn resolve_dispute_id_from_dm(inner: &mostro_core::message::MessageKind) -> Option<String> {
    if let Some(MostroPayload::Dispute(did, _)) = &inner.payload {
        return Some(did.to_string());
    }
    let id = inner.id?;
    let id_str = id.to_string();
    if super::dispute_store::find_by_id(&id_str).is_some() {
        return Some(id_str);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        for (did, cached) in SOLVER_DISPUTE_INFO_MAP.resolve().snapshot_entries() {
            if cached.0.id == id {
                return Some(did);
            }
        }
    }
    None
}
