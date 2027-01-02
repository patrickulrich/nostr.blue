//! Portable reputation export, import, and rebind authorization (`mostro-core 0.18.0`).
//!
//! Manages kind-38388 `ReputationAttestation` issuance/verification and
//! encrypted per-account storage of saved attestations.

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use dioxus::prelude::*;
use mostro_core::prelude::{Action as MostroAction, Payload as MostroPayload};
use mostro_core::reputation::{
    format_rating, ReputationAttestation, ReputationRebind, ATTESTATION_LIFETIME_SECS,
    REBIND_MAX_LIFETIME_SECS,
};
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const CACHE_KEY_PREFIX: &str = "mostro_rep_attestations_v1_";
const MAX_SAVED_ATTESTATIONS: usize = 25;

/// A locally stored, cryptographically verified kind-38388 reputation attestation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedAttestation {
    pub event_id: String,
    pub issuer_hex: String,
    pub destination_hex: String,
    pub subject: String,
    pub reviews: u32,
    pub rating_hundredths: u16,
    pub since: u64,
    pub created_at: u64,
    pub expiration: u64,
    pub event_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_daemon_label: Option<String>,
}

impl SavedAttestation {
    pub fn rating_text(&self) -> String {
        format_rating(self.rating_hundredths)
    }

    pub fn is_expired(&self, now_secs: u64) -> bool {
        now_secs > self.expiration
    }
}

pub static SAVED_ATTESTATIONS: GlobalSignal<Vec<SavedAttestation>> = Signal::global(Vec::new);

fn scoped_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        })
        .map(|pk| format!("{CACHE_KEY_PREFIX}{pk}"))
}

fn scoped_cache_key() -> Option<String> {
    scoped_cache_key_for(None)
}

fn read_cache() -> Vec<SavedAttestation> {
    let Some(key) = scoped_cache_key() else {
        return Vec::new();
    };
    let Ok(ct) = storage::get::<String>(&key) else {
        return Vec::new();
    };
    crate::stores::private_app_data::decrypt_json_from_self::<Vec<SavedAttestation>>(&ct)
        .unwrap_or_default()
}

fn write_cache(list: &[SavedAttestation]) {
    let Some(key) = scoped_cache_key() else {
        return;
    };
    if let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(list) {
        let _ = storage::set(&key, &ct);
    }
}

pub fn init_from_cache() {
    if SAVED_ATTESTATIONS.peek().is_empty() {
        let cached = read_cache();
        if !cached.is_empty() {
            *SAVED_ATTESTATIONS.write() = cached;
        }
    }
}

pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        SAVED_ATTESTATIONS.write().clear();
    }
}

pub fn reset_for_account(account_pubkey: Option<&str>) {
    if let Some(key) = scoped_cache_key_for(account_pubkey) {
        let _ = storage::delete(&key);
    }
    clear_memory();
}

fn store_attestation(att: SavedAttestation) {
    let mut list = SAVED_ATTESTATIONS.write();
    list.retain(|existing| existing.event_id != att.event_id);
    list.insert(0, att);
    list.truncate(MAX_SAVED_ATTESTATIONS);
    let snapshot = list.clone();
    drop(list);
    write_cache(&snapshot);
}

/// Parse & cryptographically verify a kind-38388 attestation JSON string for UI preview.
pub fn preview_attestation(json: &str) -> Result<ReputationAttestation, String> {
    let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
    ReputationAttestation::parse_json(json.trim(), now, ATTESTATION_LIFETIME_SECS)
        .map(|(att, _)| att)
        .map_err(|e| format!("Invalid reputation attestation: {e:?}"))
}

/// Parse & cryptographically verify a kind-38388 attestation for import,
/// allowing expired attestations so users can still run receipt recovery on
/// the daemon (`mostro/src/app/reputation/import.rs:52-95`), while still
/// verifying Schnorr signature, tags, and lifetime bounds at `created_at`.
pub fn parse_attestation_for_import(json: &str) -> Result<(ReputationAttestation, bool), String> {
    let now_secs = crate::platform::timestamp::now_secs();
    let now = Timestamp::from_secs(now_secs);
    match ReputationAttestation::parse_json(json.trim(), now, ATTESTATION_LIFETIME_SECS) {
        Ok((att, _)) => Ok((att, false)),
        Err(mostro_core::reputation::AttestationError::Expired) => {
            let ev = nostr::event::Event::from_json(json.trim())
                .map_err(|e| format!("Invalid attestation JSON: {e}"))?;
            let (att, _) = ReputationAttestation::parse_json(
                json.trim(),
                ev.created_at,
                ATTESTATION_LIFETIME_SECS,
            )
            .map_err(|e| format!("Invalid reputation attestation: {e:?}"))?;
            let expired = now_secs > att.expiration;
            Ok((att, expired))
        }
        Err(e) => Err(format!("Invalid reputation attestation: {e:?}")),
    }
}

/// Sign a kind-38388 `ReputationRebind` authorization using the user's current
/// Mostro identity key, consenting to move an existing export binding at `issuer`
/// to `new_destination`.
pub fn sign_rebind_authorization(
    issuer_input: &str,
    new_destination_input: &str,
) -> Result<String, String> {
    let keys = super::keys::try_get().ok_or("Mostro keys not initialized")?;
    let issuer = PublicKey::parse(issuer_input.trim())
        .map_err(|_| "Invalid issuer public key (expected hex or npub)".to_string())?;
    let new_dest = PublicKey::parse(new_destination_input.trim())
        .map_err(|_| "Invalid new destination public key (expected hex or npub)".to_string())?;
    let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
    let event = ReputationRebind::build(
        &keys.identity_keys,
        &issuer,
        &new_dest,
        now,
        REBIND_MAX_LIFETIME_SECS,
    )
    .map_err(|e| format!("Failed to sign rebind authorization: {e:?}"))?;
    Ok(event.as_json())
}

/// Request a signed kind-38388 portable reputation attestation from the active daemon.
pub async fn export_reputation_from_active_daemon(
    destination_input: &str,
    rebind_json: Option<String>,
) -> Result<SavedAttestation, String> {
    let session = auth_store::session_generation();
    let mostro_keys = super::keys::try_get().ok_or("Mostro keys not initialized")?;
    if mostro_keys.privacy_mode {
        return Err(
            "Portable reputation export requires Identity (Reputation) mode. Disable Full Privacy Mode in Settings first."
                .to_string(),
        );
    }
    let node = super::node_config::try_get().ok_or("Mostro daemon not configured")?;
    if node.reputation_issuer.is_none() {
        return Err(
            "The active daemon does not advertise reputation export (`reputation_issuer`)."
                .to_string(),
        );
    }
    let daemon_pk = super::helpers::parse_node_pubkey(&node.pubkey)?;
    let destination_pk = if destination_input.trim().is_empty() {
        mostro_keys.identity_keys.public_key()
    } else {
        PublicKey::parse(destination_input.trim())
            .map_err(|_| "Invalid destination pubkey (expected npub or 64-char hex)".to_string())?
    };

    let expected_issuer_pk = node
        .reputation_issuer
        .as_deref()
        .and_then(|s| PublicKey::parse(s.trim()).ok());
    let rebind_clean = rebind_json
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref raw) = rebind_clean {
        let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
        let rebind = ReputationRebind::parse_json(raw, now)
            .map_err(|e| format!("Invalid rebind authorization JSON: {e:?}"))?;
        if let Some(expected_issuer) = expected_issuer_pk
            && rebind.issuer != expected_issuer
        {
            return Err(format!(
                "Rebind authorization issuer ({}) does not match this daemon's reputation issuer ({}).",
                rebind.issuer.to_hex(),
                expected_issuer.to_hex()
            ));
        }
        if rebind.new_identity != destination_pk {
            return Err(format!(
                "Rebind authorization destination ({}) does not match requested destination ({}).",
                rebind.new_identity.to_hex(),
                destination_pk.to_hex()
            ));
        }
    }

    let client = nostr_client::get_client().ok_or("Nostr client not ready")?;
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }
    super::client::ensure_node_relays_connected().await;
    if !auth_store::session_current(session) {
        return Err("Session changed while preparing reputation export.".to_string());
    }

    let message = super::flow::export_reputation(destination_pk.to_hex(), rebind_clean);
    let sent_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        daemon_pk,
        &MostroAction::ExportReputation,
    )
    .await;
    if !auth_store::session_current(session) {
        return Err("Session changed while preparing reputation export.".to_string());
    }

    // Fresh ephemeral outer key so `event.identity != event.sender` (required by export.rs:77).
    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<_> = urls
        .iter()
        .map(|u| (u.clone(), vec![reply_filter.clone()]))
        .collect();
    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro export_reputation",
    )
    .await?;

    if let Err(e) = super::client::send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }

    let watch_keys = ephemeral_keys.clone();
    let (reply, _) = reply_watch
        .wait(Duration::from_secs(20), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != Kind::PrivateDirectMessage && event.kind != Kind::GiftWrap {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    super::client::unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk)
                        .await
                        .ok()??;
                let inner = unwrapped.message.get_inner_message_kind();
                if sent_req_id.is_some()
                    && inner.request_id.is_some()
                    && inner.request_id != sent_req_id
                {
                    return None;
                }
                Some(unwrapped)
            }
        })
        .await;
    reply_watch.close().await;

    if !auth_store::session_current(session) {
        return Err("Session changed while exporting reputation.".to_string());
    }

    let Some(unwrapped) = reply else {
        return Err("Daemon did not reply to reputation export within 20s.".to_string());
    };
    let inner = unwrapped.message.get_inner_message_kind();
    match &inner.action {
        MostroAction::ReputationExported => {
            let Some(MostroPayload::ReputationAttestation(json)) = &inner.payload else {
                return Err("Daemon returned ReputationExported without attestation payload.".to_string());
            };
            let att = preview_attestation(json)?;
            if att.destination != destination_pk {
                return Err(format!(
                    "Exported attestation destination ({}) does not match requested destination ({}).",
                    att.destination.to_hex(),
                    destination_pk.to_hex()
                ));
            }
            if let Some(expected_issuer) = expected_issuer_pk
                && att.issuer != expected_issuer
            {
                return Err(format!(
                    "Exported attestation issuer ({}) does not match daemon's advertised reputation_issuer ({}).",
                    att.issuer.to_hex(),
                    expected_issuer.to_hex()
                ));
            }
            let saved = SavedAttestation {
                event_id: att.id.to_hex(),
                issuer_hex: att.issuer.to_hex(),
                destination_hex: att.destination.to_hex(),
                subject: att.subject,
                reviews: att.reviews,
                rating_hundredths: att.rating_hundredths,
                since: att.since,
                created_at: att.created_at,
                expiration: att.expiration,
                event_json: json.clone(),
                source_daemon_label: node.label.clone(),
            };
            store_attestation(saved.clone());
            Ok(saved)
        }
        MostroAction::CantDo => {
            let reason = match &inner.payload {
                Some(MostroPayload::CantDo(Some(r))) => super::helpers::cant_do_message(r),
                _ => "Daemon refused reputation export.".to_string(),
            };
            Err(reason)
        }
        other => Err(format!("Unexpected daemon response: {other:?}")),
    }
}

/// Submit a verified kind-38388 portable reputation attestation to the active daemon.
pub async fn import_reputation_to_active_daemon(attestation_json: &str) -> Result<(), String> {
    let session = auth_store::session_generation();
    let mostro_keys = super::keys::try_get().ok_or("Mostro keys not initialized")?;
    if mostro_keys.privacy_mode {
        return Err(
            "Portable reputation import requires Identity (Reputation) mode.".to_string(),
        );
    }
    let node = super::node_config::try_get().ok_or("Mostro daemon not configured")?;
    if !node.reputation_import_enabled {
        return Err("The active daemon does not have reputation import enabled.".to_string());
    }
    let daemon_pk = super::helpers::parse_node_pubkey(&node.pubkey)?;

    // Local cryptographic + policy pre-flight verification before spending PoW.
    // Allows expired attestations so receipt recovery (`mostro/src/app/reputation/import.rs:52-95`)
    // remains possible, while blocking self-issued or untrusted-issuer attestations.
    let (att, _is_expired) = parse_attestation_for_import(attestation_json)?;
    let my_identity_pk = mostro_keys.identity_keys.public_key();
    if att.destination != my_identity_pk {
        return Err(format!(
            "This attestation is bound to {}, which does not match your current Mostro identity ({}).",
            att.destination.to_hex(),
            my_identity_pk.to_hex()
        ));
    }
    let issuer_hex = att.issuer.to_hex();
    if let Some(ref own_issuer) = node.reputation_issuer
        && let Ok(own_issuer_pk) = PublicKey::parse(own_issuer.trim())
        && att.issuer == own_issuer_pk
    {
        return Err(
            "Cannot import an attestation issued by this same daemon (self-import is rejected by Mostro)."
                .to_string(),
        );
    }
    if !node
        .reputation_import_issuers
        .iter()
        .any(|trusted| trusted.eq_ignore_ascii_case(&issuer_hex))
    {
        return Err(format!(
            "Issuer {} is not in this daemon's trusted `reputation_import_issuers` list.",
            issuer_hex
        ));
    }

    let client = nostr_client::get_client().ok_or("Nostr client not ready")?;
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }
    super::client::ensure_node_relays_connected().await;
    if !auth_store::session_current(session) {
        return Err("Session changed while preparing reputation import.".to_string());
    }

    let message = super::flow::import_reputation(attestation_json.trim().to_string());
    let sent_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        daemon_pk,
        &MostroAction::ImportReputation,
    )
    .await;
    if !auth_store::session_current(session) {
        return Err("Session changed while preparing reputation import.".to_string());
    }

    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<_> = urls
        .iter()
        .map(|u| (u.clone(), vec![reply_filter.clone()]))
        .collect();
    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro import_reputation",
    )
    .await?;

    if let Err(e) = super::client::send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }

    let watch_keys = ephemeral_keys.clone();
    let (reply, _) = reply_watch
        .wait(Duration::from_secs(20), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != Kind::PrivateDirectMessage && event.kind != Kind::GiftWrap {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    super::client::unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk)
                        .await
                        .ok()??;
                let inner = unwrapped.message.get_inner_message_kind();
                if sent_req_id.is_some()
                    && inner.request_id.is_some()
                    && inner.request_id != sent_req_id
                {
                    return None;
                }
                Some(unwrapped)
            }
        })
        .await;
    reply_watch.close().await;

    if !auth_store::session_current(session) {
        return Err("Session changed while importing reputation.".to_string());
    }

    let Some(unwrapped) = reply else {
        return Err("Daemon did not reply to reputation import within 20s.".to_string());
    };
    let inner = unwrapped.message.get_inner_message_kind();
    match &inner.action {
        MostroAction::ReputationImported => {
            let _ = super::restore::fetch_own_user_info().await;
            Ok(())
        }
        MostroAction::CantDo => {
            let reason = match &inner.payload {
                Some(MostroPayload::CantDo(Some(r))) => super::helpers::cant_do_message(r),
                _ => "Daemon refused reputation import.".to_string(),
            };
            Err(reason)
        }
        other => Err(format!("Unexpected daemon response: {other:?}")),
    }
}

/// Build an `lnp2pBot` Telegram deep link for exporting portable reputation to
/// `pubkey` (32-byte x-only Nostr pubkey encoded as 43-char `URL_SAFE_NO_PAD`
/// base64: `https://t.me/lnp2pbot?start=rep_<b64url>`).
pub fn build_lnp2pbot_reputation_url(pubkey_input: &str) -> Option<String> {
    use base64::Engine as _;
    let pk = PublicKey::parse(pubkey_input.trim()).ok()?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pk.to_bytes());
    Some(format!("https://t.me/lnp2pbot?start=rep_{encoded}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_lnp2pbot_reputation_url_encodes_43_char_base64url() {
        let keys = Keys::generate();
        let hex = keys.public_key().to_hex();
        let npub = keys.public_key().to_bech32().unwrap();
        let url_from_hex = build_lnp2pbot_reputation_url(&hex).expect("valid hex");
        let url_from_npub = build_lnp2pbot_reputation_url(&npub).expect("valid npub");
        assert_eq!(url_from_hex, url_from_npub);
        let payload = url_from_hex
            .strip_prefix("https://t.me/lnp2pbot?start=rep_")
            .expect("prefix");
        assert_eq!(payload.len(), 43);
        assert!(!payload.contains('='));
        assert!(!payload.contains('+'));
        assert!(!payload.contains('/'));
        assert!(build_lnp2pbot_reputation_url("not-a-key").is_none());
    }
}
