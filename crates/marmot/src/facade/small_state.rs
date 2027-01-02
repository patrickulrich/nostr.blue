//! Device-group small-state & shared invitation decision synchronization
//! (`kind 475` updates & `kind 476` broadcast requests), aligned with MDK
//! `marmot-app/src/small_state.rs` and `client/small_state.rs`.
//!
//! Wire formats:
//! - `kind 475` (`KIND_SMALL_STATE_UPDATE`, max `32,768 B`):
//!   `{"v":1,"items":[...]}`
//!   - Read/Pin/Archive/Mute item:
//!     `{"chat":"<hex>","item":"read"|"pin"|"archive"|"mute","version":<u64>,"change_id":"<hex>","value":...}`
//!   - Shared invitation decision item:
//!     `{"chat":"<hex>","item":"invite","generation":"<64 hex>","version":<u64>,"change_id":"<hex>","decision":"accept"|"decline"}`
//! - `kind 476` (`KIND_SMALL_STATE_BROADCAST_REQUEST`):
//!   `{"v":1}`
//!
//! Deterministic merge rules (`SmallStateMergeRule`):
//! - `read`: monotonic max on `(at, id)`
//! - `pin` / `archive` / `mute`: max on `(version, change_id, encoded_value)`
//! - `invite`: max on `(version, change_id, decision)` per `(chat, generation)`

use super::*;
use crate::mdk_storage::partitions::{
    StoredSmallStateInviteDecision, StoredSmallStateItem, StoredSmallStateSchedule,
};
use nostrblue_protocol::marmot_types::{
    KIND_SMALL_STATE_BROADCAST_REQUEST, KIND_SMALL_STATE_UPDATE, MarmotSmallStateEvent,
    MarmotSmallStateLocalChange,
};

pub const MAX_SMALL_STATE_CONTENT_BYTES: usize = 32_768;
pub const SMALL_STATE_BROADCAST_PERIOD_SECS: u64 = 86_400;
pub const SMALL_STATE_ANSWER_INTERVAL_SECS: u64 = 3_600;
pub const SMALL_STATE_BROADCAST_REQUEST_JSON: &str = r#"{"v":1}"#;
const SMALL_STATE_EPOCH_WINDOW_LIMIT: u64 = 32;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct WireReadValue {
    at: u64,
    id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedSmallStateEntry {
    Item(StoredSmallStateItem),
    Invite(StoredSmallStateInviteDecision),
}

fn new_change_id_hex() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    hex::encode(bytes)
}

fn is_lower_hex(s: &str, exact_len: Option<usize>) -> bool {
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return false;
    }
    if let Some(len) = exact_len
        && s.len() != len
    {
        return false;
    }
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_read_value(encoded: &str) -> Option<(u64, String)> {
    let v: WireReadValue = serde_json::from_str(encoded).ok()?;
    Some((v.at, v.id))
}

/// Deterministic CRDT winner check matching MDK `SmallStateMergeRule`.
/// Returns `true` when `incoming` strictly beats `current`.
pub fn small_state_item_wins(
    current: &StoredSmallStateItem,
    incoming: &StoredSmallStateItem,
) -> bool {
    if current.item == "read" && incoming.item == "read" {
        let cur_pos = parse_read_value(&current.encoded_value).unwrap_or((0, String::new()));
        let inc_pos = parse_read_value(&incoming.encoded_value).unwrap_or((0, String::new()));
        return inc_pos > cur_pos;
    }
    (
        incoming.version,
        incoming.change_id.as_str(),
        incoming.encoded_value.as_str(),
    ) > (
        current.version,
        current.change_id.as_str(),
        current.encoded_value.as_str(),
    )
}

/// Deterministic CRDT winner check for shared invitation decisions (`item == "invite"`).
pub fn invite_decision_wins(
    current: &StoredSmallStateInviteDecision,
    incoming: &StoredSmallStateInviteDecision,
) -> bool {
    let cur_dec = if current.accepted { "accept" } else { "decline" };
    let inc_dec = if incoming.accepted { "accept" } else { "decline" };
    (incoming.version, incoming.change_id.as_str(), inc_dec)
        > (current.version, current.change_id.as_str(), cur_dec)
}

/// Decode a canonical `kind 475` `{"v":1,"items":[...]}` payload into typed
/// small-state items and shared invitation decisions.
pub fn decode_small_state_update(content: &str) -> Result<Vec<DecodedSmallStateEntry>, String> {
    if content.len() > MAX_SMALL_STATE_CONTENT_BYTES {
        return Err("kind 475 content exceeds 32 KiB bound".to_string());
    }
    let root: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("invalid kind 475 JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "kind 475 root must be an object".to_string())?;
    if obj.get("v").and_then(|v| v.as_u64()) != Some(1) {
        return Err("unsupported kind 475 version".to_string());
    }
    let items = obj
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "kind 475 missing items array".to_string())?;

    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let Some(chat) = map.get("chat").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(item) = map.get("item").and_then(|v| v.as_str()) else {
            continue;
        };
        if !is_lower_hex(chat, None) {
            continue;
        }
        let version = map.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
        let change_id = map
            .get("change_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        match item {
            "invite" => {
                let Some(gen_hex) = map.get("generation").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !is_lower_hex(gen_hex, Some(64)) {
                    continue;
                }
                let accepted = match map.get("decision").and_then(|v| v.as_str()) {
                    Some("accept") => true,
                    Some("decline") => false,
                    _ => continue,
                };
                out.push(DecodedSmallStateEntry::Invite(
                    StoredSmallStateInviteDecision {
                        chat: chat.to_string(),
                        generation_hex: gen_hex.to_string(),
                        version,
                        change_id,
                        accepted,
                        owed: false,
                    },
                ));
            }
            "read" => {
                let Some(val) = map.get("value") else {
                    continue;
                };
                let Ok(rv) = serde_json::from_value::<WireReadValue>(val.clone()) else {
                    continue;
                };
                if !rv.id.is_empty() && !is_lower_hex(&rv.id, Some(64)) {
                    continue;
                }
                let Ok(encoded_value) = serde_json::to_string(&rv) else {
                    continue;
                };
                out.push(DecodedSmallStateEntry::Item(StoredSmallStateItem {
                    chat: chat.to_string(),
                    item: "read".to_string(),
                    version: version.max(1),
                    change_id,
                    encoded_value,
                    owed: false,
                }));
            }
            "pin" | "archive" | "mute" => {
                let Some(flag) = map.get("value").and_then(|v| v.as_bool()) else {
                    continue;
                };
                out.push(DecodedSmallStateEntry::Item(StoredSmallStateItem {
                    chat: chat.to_string(),
                    item: item.to_string(),
                    version,
                    change_id,
                    encoded_value: if flag { "true" } else { "false" }.to_string(),
                    owed: false,
                }));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Validate a `kind 476` broadcast request payload (`{"v":1}`).
pub fn decode_small_state_broadcast_request(content: &str) -> Result<(), String> {
    if content.len() > 256 {
        return Err("kind 476 payload too large".to_string());
    }
    let root: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("invalid kind 476 JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "kind 476 root must be an object".to_string())?;
    if obj.len() != 1 || obj.get("v").and_then(|v| v.as_u64()) != Some(1) {
        return Err("kind 476 must be exactly {\"v\":1}".to_string());
    }
    Ok(())
}

fn serialize_item_to_json(item: &StoredSmallStateItem) -> Option<serde_json::Value> {
    let val = if item.item == "read" {
        serde_json::from_str::<serde_json::Value>(&item.encoded_value).ok()?
    } else {
        serde_json::Value::Bool(item.encoded_value == "true")
    };
    Some(serde_json::json!({
        "chat": item.chat,
        "item": item.item,
        "version": item.version,
        "change_id": item.change_id,
        "value": val,
    }))
}

fn serialize_invite_to_json(inv: &StoredSmallStateInviteDecision) -> serde_json::Value {
    serde_json::json!({
        "chat": inv.chat,
        "item": "invite",
        "generation": inv.generation_hex,
        "version": inv.version,
        "change_id": inv.change_id,
        "decision": if inv.accepted { "accept" } else { "decline" },
    })
}

/// Pack wire JSON entries into `<= 32 KiB` `{"v":1,"items":[...]}` pages.
pub fn pack_small_state_pages(entries: &[serde_json::Value]) -> Vec<(String, usize)> {
    let mut pages = Vec::new();
    let mut cur: Vec<serde_json::Value> = Vec::new();
    for entry in entries {
        cur.push(entry.clone());
        let candidate = serde_json::json!({ "v": 1, "items": &cur }).to_string();
        if candidate.len() <= MAX_SMALL_STATE_CONTENT_BYTES {
            continue;
        }
        let popped = cur.pop().unwrap();
        if !cur.is_empty() {
            let page = serde_json::json!({ "v": 1, "items": &cur }).to_string();
            pages.push((page, cur.len()));
            cur.clear();
        }
        cur.push(popped);
        let single = serde_json::json!({ "v": 1, "items": &cur }).to_string();
        if single.len() > MAX_SMALL_STATE_CONTENT_BYTES {
            cur.clear();
        }
    }
    if !cur.is_empty() {
        let page = serde_json::json!({ "v": 1, "items": &cur }).to_string();
        pages.push((page, cur.len()));
    }
    pages
}

fn item_to_host_event(item: &StoredSmallStateItem) -> Option<MarmotSmallStateEvent> {
    match item.item.as_str() {
        "read" => {
            let (read_at, read_message_id_hex) = parse_read_value(&item.encoded_value)?;
            Some(MarmotSmallStateEvent::Read {
                mls_group_id_hex: item.chat.clone(),
                read_at,
                read_message_id_hex,
            })
        }
        "pin" => Some(MarmotSmallStateEvent::Pin {
            mls_group_id_hex: item.chat.clone(),
            pinned: item.encoded_value == "true",
            version: item.version,
        }),
        "archive" => Some(MarmotSmallStateEvent::Archive {
            mls_group_id_hex: item.chat.clone(),
            archived: item.encoded_value == "true",
            version: item.version,
        }),
        "mute" => Some(MarmotSmallStateEvent::Mute {
            mls_group_id_hex: item.chat.clone(),
            muted: item.encoded_value == "true",
            version: item.version,
        }),
        _ => None,
    }
}

fn broadcast_due(
    schedule: &StoredSmallStateSchedule,
    now_secs: u64,
    tip_epoch: u64,
    roster_slots: &[String],
) -> bool {
    if !schedule.started {
        return false;
    }
    let Some(last_at) = schedule.last_broadcast_at else {
        return true;
    };
    if now_secs >= last_at.saturating_add(SMALL_STATE_BROADCAST_PERIOD_SECS) {
        return true;
    }
    if schedule.answer_owed && now_secs >= last_at.saturating_add(SMALL_STATE_ANSWER_INTERVAL_SECS)
    {
        return true;
    }
    if let Some(last_tip) = schedule.last_broadcast_tip
        && tip_epoch.saturating_sub(last_tip) >= SMALL_STATE_EPOCH_WINDOW_LIMIT
    {
        return true;
    }
    roster_slots
        .iter()
        .any(|slot| !schedule.last_broadcast_devices.contains(slot))
}

impl MdkAccountSession {
    /// Verify `sender_leaf_index` in `device_group_id` at `epoch` is tagged to
    /// an active listed sibling in `roster` (never untagged, never removed, never self).
    fn verify_any_sibling_sender(
        &self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
    ) -> bool {
        let Some(leaf_idx) = sender_leaf_index else {
            return false;
        };
        let claim = self.engine().ok().and_then(|e| {
            e.member_device_tag_claim_at(device_group_id, epoch, leaf_idx, roster)
                .ok()
                .flatten()
        });
        matches!(
            claim,
            Some(DeviceTagClaim::Device(slot))
                if slot != self.primary_kp_slot && roster.devices.contains_key(&slot)
        )
    }

    /// Record a local small-state mutation (`read`, `pin`, `archive`, `mute`, or
    /// shared `invite` decision) and immediately queue encrypted `kind 475`
    /// updates in `effects.auto_app_messages` if a trusted device group is live.
    pub fn record_local_small_state_change(
        &mut self,
        change: MarmotSmallStateLocalChange,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let change_id = new_change_id_hex();
        self.storage
            .with_small_state_mut(|items, invites, schedule| {
                schedule.started = true;
                match change {
                    MarmotSmallStateLocalChange::Read {
                        mls_group_id_hex,
                        read_at,
                        read_message_id_hex,
                    } => {
                        let chat = mls_group_id_hex.trim().to_ascii_lowercase();
                        if !is_lower_hex(&chat, None) {
                            return;
                        }
                        let encoded_value = serde_json::to_string(&WireReadValue {
                            at: read_at,
                            id: read_message_id_hex.trim().to_ascii_lowercase(),
                        })
                        .unwrap_or_default();
                        let candidate = StoredSmallStateItem {
                            chat: chat.clone(),
                            item: "read".to_string(),
                            version: 1,
                            change_id,
                            encoded_value,
                            owed: true,
                        };
                        let key = (chat, "read".to_string());
                        let replace = items
                            .get(&key)
                            .is_none_or(|cur| small_state_item_wins(cur, &candidate));
                        if replace {
                            items.insert(key, candidate);
                        }
                    }
                    MarmotSmallStateLocalChange::Pin {
                        mls_group_id_hex,
                        pinned,
                    } => {
                        let chat = mls_group_id_hex.trim().to_ascii_lowercase();
                        if !is_lower_hex(&chat, None) {
                            return;
                        }
                        let key = (chat.clone(), "pin".to_string());
                        let next_ver = items.get(&key).map_or(1, |c| c.version.saturating_add(1));
                        items.insert(
                            key,
                            StoredSmallStateItem {
                                chat,
                                item: "pin".to_string(),
                                version: next_ver,
                                change_id,
                                encoded_value: if pinned { "true" } else { "false" }.to_string(),
                                owed: true,
                            },
                        );
                    }
                    MarmotSmallStateLocalChange::Archive {
                        mls_group_id_hex,
                        archived,
                    } => {
                        let chat = mls_group_id_hex.trim().to_ascii_lowercase();
                        if !is_lower_hex(&chat, None) {
                            return;
                        }
                        let key = (chat.clone(), "archive".to_string());
                        let next_ver = items.get(&key).map_or(1, |c| c.version.saturating_add(1));
                        items.insert(
                            key,
                            StoredSmallStateItem {
                                chat,
                                item: "archive".to_string(),
                                version: next_ver,
                                change_id,
                                encoded_value: if archived { "true" } else { "false" }.to_string(),
                                owed: true,
                            },
                        );
                    }
                    MarmotSmallStateLocalChange::Mute {
                        mls_group_id_hex,
                        muted,
                    } => {
                        let chat = mls_group_id_hex.trim().to_ascii_lowercase();
                        if !is_lower_hex(&chat, None) {
                            return;
                        }
                        let key = (chat.clone(), "mute".to_string());
                        let next_ver = items.get(&key).map_or(1, |c| c.version.saturating_add(1));
                        items.insert(
                            key,
                            StoredSmallStateItem {
                                chat,
                                item: "mute".to_string(),
                                version: next_ver,
                                change_id,
                                encoded_value: if muted { "true" } else { "false" }.to_string(),
                                owed: true,
                            },
                        );
                    }
                    MarmotSmallStateLocalChange::InviteDecision {
                        mls_group_id_hex,
                        generation_hex,
                        accepted,
                    } => {
                        let chat = mls_group_id_hex.trim().to_ascii_lowercase();
                        let gen_lower = generation_hex.trim().to_ascii_lowercase();
                        if !is_lower_hex(&chat, None) || !is_lower_hex(&gen_lower, Some(64)) {
                            return;
                        }
                        let key = (chat.clone(), gen_lower.clone());
                        let next_ver = invites.get(&key).map_or(1, |c| c.version.saturating_add(1));
                        invites.insert(
                            key,
                            StoredSmallStateInviteDecision {
                                chat,
                                generation_hex: gen_lower,
                                version: next_ver,
                                change_id,
                                accepted,
                                owed: true,
                            },
                        );
                    }
                }
            })
            .map_err(|e| format!("failed recording local small-state change: {e}"))?;

        let mut effects = self.drain_effects(now)?;
        self.flush_owed_small_state(now, &mut effects);
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: None,
            pending_welcomes: None,
            partition_ops,
            effects,
        })
    }

    /// Record a shared invitation accept/decline decision automatically inside
    /// `accept_pending_group_invitation` / `decline_pending_group_invitation`
    /// when a group's `InvitationAdmission::generation` is known.
    pub(super) fn note_local_invitation_decision_for_small_state(
        &mut self,
        gid: &GroupId,
        accepted: bool,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(Some(adm)) = self.storage.invitation_admission(gid) else {
            return;
        };
        let chat = hex::encode(gid.as_slice());
        let gen_hex = hex::encode(adm.generation);
        let change_id = new_change_id_hex();
        let _ = self.storage.with_small_state_mut(|_, invites, schedule| {
            schedule.started = true;
            let key = (chat.clone(), gen_hex.clone());
            let next_ver = invites.get(&key).map_or(1, |c| c.version.saturating_add(1));
            invites.insert(
                key,
                StoredSmallStateInviteDecision {
                    chat,
                    generation_hex: gen_hex,
                    version: next_ver,
                    change_id,
                    accepted,
                    owed: true,
                },
            );
        });
        self.flush_owed_small_state(now_secs, effects);
    }

    /// Handle an incoming inner `kind 475` small-state update from a tagged
    /// sibling inside our trusted `0x800e` Device Group.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_incoming_small_state_update(
        &mut self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        app_ev: &MarmotAppEvent,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        if !self.verify_any_sibling_sender(device_group_id, roster, epoch, sender_leaf_index) {
            return true;
        }
        let Ok(entries) = decode_small_state_update(&app_ev.content) else {
            return true;
        };
        let mut winning_events = Vec::new();
        let mut winning_invites: Vec<(String, [u8; 32], bool)> = Vec::new();
        let _ = self.storage.with_small_state_mut(|items, invites, schedule| {
            schedule.started = true;
            let older_than_broadcast = schedule
                .last_broadcast_tip
                .is_some_and(|tip| epoch.0 < tip);
            for entry in entries {
                match entry {
                    DecodedSmallStateEntry::Item(inc) => {
                        let key = (inc.chat.clone(), inc.item.clone());
                        let wins = items
                            .get(&key)
                            .is_none_or(|cur| small_state_item_wins(cur, &inc));
                        if wins {
                            if let Some(ev) = item_to_host_event(&inc) {
                                winning_events.push(ev);
                            }
                            items.insert(key, inc);
                        }
                    }
                    DecodedSmallStateEntry::Invite(mut inc) => {
                        let key = (inc.chat.clone(), inc.generation_hex.clone());
                        let wins = invites
                            .get(&key)
                            .is_none_or(|cur| invite_decision_wins(cur, &inc));
                        if wins {
                            if older_than_broadcast {
                                inc.owed = true;
                            }
                            if let Ok(gen_bytes) = parse_hex_32("generation", &inc.generation_hex) {
                                winning_invites.push((inc.chat.clone(), gen_bytes, inc.accepted));
                            }
                            winning_events.push(MarmotSmallStateEvent::InviteDecision {
                                mls_group_id_hex: inc.chat.clone(),
                                generation_hex: inc.generation_hex.clone(),
                                accepted: inc.accepted,
                                version: inc.version,
                            });
                            invites.insert(key, inc);
                        }
                    }
                }
            }
        });

        // Persist shared invitation generation decisions in MDK storage so
        // sibling/ReInit joins honor the winning decision immediately.
        for (_chat_hex, gen_bytes, accepted) in winning_invites {
            let _ = self
                .storage
                .set_invitation_generation_decision(gen_bytes, accepted);
        }
        effects.applied_small_state_updates.extend(winning_events);
        true
    }

    /// Handle an incoming inner `kind 476` small-state broadcast request.
    pub(super) fn handle_incoming_small_state_broadcast_request(
        &mut self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        app_ev: &MarmotAppEvent,
    ) -> bool {
        if !self.verify_any_sibling_sender(device_group_id, roster, epoch, sender_leaf_index) {
            return true;
        }
        if decode_small_state_broadcast_request(&app_ev.content).is_err() {
            return true;
        }
        let _ = self.storage.with_small_state_mut(|_, _, schedule| {
            schedule.started = true;
            schedule.answer_owed = true;
        });
        true
    }

    /// Maintenance pass: start small-state on a newly trusted device group,
    /// trigger periodic/new-device/answer broadcasts when due, and flush all
    /// owed `kind 475` updates (invitations first) and `kind 476` requests.
    pub(super) fn run_small_state_maintenance(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id() else {
            return;
        };
        let Ok(roster) = self.engine().and_then(|e| {
            let bytes = e
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "missing device roster".to_string())?;
            decode_device_roster_v1(&bytes)
        }) else {
            return;
        };
        let tip_epoch = self
            .storage
            .get_group(&dg_gid)
            .map(|g| g.epoch.0)
            .unwrap_or(0);
        let roster_slots: Vec<String> = roster.devices.keys().map(hex::encode).collect();
        let _ = self.storage.with_small_state_mut(|items, invites, schedule| {
            if !schedule.started {
                schedule.started = true;
                schedule.request_owed = true;
            }
            if broadcast_due(schedule, now_secs, tip_epoch, &roster_slots) {
                for item in items.values_mut() {
                    item.owed = true;
                }
                for inv in invites.values_mut() {
                    inv.owed = true;
                }
                schedule.answer_owed = false;
                schedule.last_broadcast_at = Some(now_secs);
                schedule.last_broadcast_tip = Some(tip_epoch);
                schedule.last_broadcast_devices = roster_slots;
            }
        });
        self.flush_owed_small_state(now_secs, effects);
    }

    /// Encrypt and emit all currently owed `kind 475` pages (invitation
    /// decisions first so sibling Adds are never delayed behind read cursors)
    /// and any owed `kind 476` broadcast request into `effects.auto_app_messages`.
    pub(super) fn flush_owed_small_state(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id() else {
            return;
        };
        let Ok(roster) = self.engine().and_then(|e| {
            let bytes = e
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "missing device roster".to_string())?;
            decode_device_roster_v1(&bytes)
        }) else {
            return;
        };
        if !roster.devices.contains_key(&self.primary_kp_slot) {
            return;
        }
        // Only send once this device's own leaf carries a valid `0x800f` tag;
        // siblings refuse small-state messages from untagged leaves.
        let own_tagged = self
            .engine()
            .ok()
            .and_then(|e| {
                let own_leaf = e.own_leaf_index(&dg_gid).ok()?;
                let epoch = self.storage.get_group(&dg_gid).ok()?.epoch;
                e.member_device_tag_claim_at(&dg_gid, epoch, own_leaf, &roster)
                    .ok()
                    .flatten()
            })
            .is_some_and(|c| matches!(c, DeviceTagClaim::Device(s) if s == self.primary_kp_slot));
        if !own_tagged {
            return;
        }

        let (owed_invites, owed_items, request_owed) = match self.storage.with_small_state_mut(
            |items, invites, schedule| {
                let invs: Vec<_> = invites.values().filter(|i| i.owed).cloned().collect();
                let its: Vec<_> = items.values().filter(|i| i.owed).cloned().collect();
                (invs, its, schedule.request_owed)
            },
        ) {
            Ok(tuple) => tuple,
            Err(_) => return,
        };
        if owed_invites.is_empty() && owed_items.is_empty() && !request_owed {
            return;
        }

        let group_relays = self
            .extract_group_summary(&dg_gid)
            .map(|g| g.relays)
            .unwrap_or_default();

        // 1. Invitation decisions first.
        let invite_json: Vec<serde_json::Value> =
            owed_invites.iter().map(serialize_invite_to_json).collect();
        let mut sent_invite_count = 0usize;
        for (page, count) in pack_small_state_pages(&invite_json) {
            if self.encrypt_and_push_small_state_event(
                &dg_gid,
                &group_relays,
                KIND_SMALL_STATE_UPDATE,
                page,
                now_secs,
                effects,
            ) {
                sent_invite_count += count;
            } else {
                break;
            }
        }
        if sent_invite_count > 0 {
            let sent_keys: Vec<(String, String)> = owed_invites
                .iter()
                .take(sent_invite_count)
                .map(|i| (i.chat.clone(), i.generation_hex.clone()))
                .collect();
            let _ = self.storage.with_small_state_mut(|_, invites, _| {
                for key in sent_keys {
                    if let Some(cur) = invites.get_mut(&key) {
                        cur.owed = false;
                    }
                }
            });
        }

        // 2. Read / Pin / Archive / Mute items.
        let item_json: Vec<serde_json::Value> = owed_items
            .iter()
            .filter_map(serialize_item_to_json)
            .collect();
        let mut sent_item_count = 0usize;
        for (page, count) in pack_small_state_pages(&item_json) {
            if self.encrypt_and_push_small_state_event(
                &dg_gid,
                &group_relays,
                KIND_SMALL_STATE_UPDATE,
                page,
                now_secs,
                effects,
            ) {
                sent_item_count += count;
            } else {
                break;
            }
        }
        if sent_item_count > 0 {
            let sent_keys: Vec<(String, String)> = owed_items
                .iter()
                .take(sent_item_count)
                .map(|i| (i.chat.clone(), i.item.clone()))
                .collect();
            let _ = self.storage.with_small_state_mut(|items, _, _| {
                for key in sent_keys {
                    if let Some(cur) = items.get_mut(&key) {
                        cur.owed = false;
                    }
                }
            });
        }

        // 3. Broadcast request (`kind 476`) if owed.
        if request_owed
            && self.encrypt_and_push_small_state_event(
                &dg_gid,
                &group_relays,
                KIND_SMALL_STATE_BROADCAST_REQUEST,
                SMALL_STATE_BROADCAST_REQUEST_JSON.to_string(),
                now_secs,
                effects,
            )
        {
            let _ = self.storage.with_small_state_mut(|_, _, schedule| {
                schedule.request_owed = false;
            });
        }
    }

    fn encrypt_and_push_small_state_event(
        &mut self,
        dg_gid: &GroupId,
        group_relays: &[String],
        kind: u16,
        content: String,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        let inner_ev = MarmotAppEvent::new(
            self.pubkey_hex.clone(),
            now_secs,
            u64::from(kind),
            Vec::new(),
            content,
        );
        let Ok(payload) = inner_ev.encode() else {
            return false;
        };
        if let Ok(SendResult::ApplicationMessage { msg, .. }) = self.engine_mut().and_then(|e| {
            e.send(SendIntent::AppMessage {
                group_id: dg_gid.clone(),
                payload,
                expected_epoch: None,
                only_to_members: None,
            })
            .map_err(|err| err.to_string())
        }) && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
        {
            effects
                .auto_app_messages
                .push((outer_ev, group_relays.to_vec()));
            true
        } else {
            false
        }
    }
}
