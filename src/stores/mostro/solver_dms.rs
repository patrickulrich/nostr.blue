//! Solver workbench persistence & Serbero handoff inbox (`mostro` v0.20.5).
//!
//! Persists two encrypted per-account caches so refreshing or switching routes
//! mid-dispute never loses context:
//! 1. `SOLVER_DISPUTE_INFO_MAP`: `dispute_id` → `SolverDisputeInfo` (buyer/seller
//!    pubkeys, order details, trade metadata from `AdminTookDispute`).
//! 2. `SOLVER_DMS`: Serbero / trusted dispute assistant handoff DMs addressed
//!    to the solver key (`Action::SendDm` kind 14).

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use mostro_core::prelude::{Action as MostroAction, Payload as MostroPayload, SolverDisputeInfo};
use nostr::prelude::*;
use nostrblue_mostro::solver_dm::{parse_solver_dm, solver_dm_filter, SolverDm};
use std::collections::HashMap;

const SOLVER_DMS_CACHE_PREFIX: &str = "mostro_solver_dms_v1_";
const SOLVER_INFO_CACHE_PREFIX: &str = "mostro_solver_dispute_info_v1_";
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

fn dms_cache_key() -> Option<String> {
    auth_store::get_pubkey().map(|pk| format!("{SOLVER_DMS_CACHE_PREFIX}{pk}"))
}

fn info_cache_key() -> Option<String> {
    auth_store::get_pubkey().map(|pk| format!("{SOLVER_INFO_CACHE_PREFIX}{pk}"))
}

fn read_dms_cache() -> Vec<SolverDm> {
    let Some(key) = dms_cache_key() else {
        return Vec::new();
    };
    let Ok(ct) = storage::get::<String>(&key) else {
        return Vec::new();
    };
    crate::stores::private_app_data::decrypt_json_from_self::<Vec<SolverDm>>(&ct)
        .unwrap_or_default()
}

fn write_dms_cache(list: &[SolverDm]) {
    let Some(key) = dms_cache_key() else {
        return;
    };
    if let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(list) {
        let _ = storage::set(&key, &ct);
    }
}

fn read_info_cache() -> HashMap<String, SolverDisputeInfo> {
    let Some(key) = info_cache_key() else {
        return HashMap::new();
    };
    let Ok(ct) = storage::get::<String>(&key) else {
        return HashMap::new();
    };
    crate::stores::private_app_data::decrypt_json_from_self::<HashMap<String, SolverDisputeInfo>>(
        &ct,
    )
    .unwrap_or_default()
}

fn write_info_cache(map: &HashMap<String, SolverDisputeInfo>) {
    let Some(key) = info_cache_key() else {
        return;
    };
    if let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(map) {
        let _ = storage::set(&key, &ct);
    }
}

pub fn init_from_cache() {
    if SOLVER_DMS.read().is_empty() {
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
    if dioxus_core::Runtime::try_current().is_some() {
        SOLVER_DMS.write().clear();
        SOLVER_DISPUTE_INFO_MAP.resolve().clear_entries();
    }
}

pub fn reset() {
    if let Some(key) = dms_cache_key() {
        let _ = storage::delete(&key);
    }
    if let Some(key) = info_cache_key() {
        let _ = storage::delete(&key);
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
    list.sort_by_key(|b| std::cmp::Reverse(b.created_at));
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
    list.sort_by_key(|dm| dm.created_at);
    list
}

/// Persist a `SolverDisputeInfo` snapshot for `dispute_id` so page reloads retain it.
/// Bounded to [`MAX_SOLVER_DISPUTE_INFOS`] entries (evicting oldest by `created_at`).
pub fn save_solver_dispute_info(dispute_id: String, info: SolverDisputeInfo) {
    if dioxus_core::Runtime::try_current().is_none() {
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
        by_age.sort_by_key(|(_, ts)| *ts);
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
    dioxus_core::Runtime::try_current()?;
    SOLVER_DISPUTE_INFO_MAP
        .resolve()
        .get_tracked(dispute_id)
        .map(|w| w.0)
}

/// Resolve trusted assistant pubkeys from the active daemon config (`serbero` tag).
pub fn trusted_assistant_pubkeys() -> Vec<PublicKey> {
    let mut out = Vec::new();
    let serbero_str = super::node_config::MOSTRO_NODE_INFO
        .read()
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
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let session = auth_store::session_generation();
    super::client::ensure_node_relays_connected().await;
    if !auth_store::session_current(session) {
        return;
    }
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

    let targets: Vec<_> = relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|u| (u, filters.clone()))
        .collect();
    let target = if targets.is_empty() {
        nostr_client::FetchTarget::Auto(filters)
    } else {
        nostr_client::FetchTarget::Targeted(targets)
    };

    let Ok(events) = nostr_client::fetch_with_client(
        &client,
        target,
        nostr_client::FetchProfile::Slow,
    )
    .await
    else {
        return;
    };
    if !auth_store::session_current(session) {
        return;
    }

    let mut ordered: Vec<nostr::event::Event> = events.into_iter().collect();
    ordered.sort_by_key(|e| (e.created_at, e.id));

    for event in ordered {
        if !auth_store::session_current(session) {
            return;
        }
        if event.pubkey == daemon_pk {
            if let Ok(Some(unwrapped)) =
                super::client::unwrap_mostro_response_from(&event, admin_keys, &daemon_pk).await
            {
                let inner = unwrapped.message.get_inner_message_kind();
                if inner.action == MostroAction::AdminTookDispute
                    && let Some(MostroPayload::Dispute(dispute_id, Some(info))) = &inner.payload
                {
                    save_solver_dispute_info(dispute_id.to_string(), info.clone());
                }
            }
        } else if !trusted.is_empty()
            && let Some(dm) = parse_solver_dm(&event, admin_keys, &trusted, now_secs as i64)
        {
            upsert_solver_dm(dm, false);
        }
    }
}
