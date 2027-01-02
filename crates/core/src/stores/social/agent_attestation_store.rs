//! NIP-OA Held Owner-to-Agent Relay Auth Attestation Store
//!
//! Security invariant:
//! - [`store_held_attestation`] and [`restore_held_attestation_for_account`] share a single
//!   cryptographic gate verifying `att.verify(active_account_pubkey)` via BIP-340 Schnorr.
//!   A tampered or wrong-account credential is NEVER stored in memory or presented on NIP-42 AUTH.
//! - [`current_valid_auth_tag_for_signer`] additionally checks temporal/kind conditions at signing time
//!   and is called by `BlueSigner::sign_event` for `Kind::Authentication` (`22242`).

use crate::platform::storage;
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr::event::Tag;
use nostrblue_protocol::owner_attestation::OwnerAttestation;
use std::sync::{LazyLock, RwLock};

const STORAGE_PREFIX: &str = "nostrblue_nip_oa_att_v1:";

/// Reactive mirror of the currently held NIP-OA credential for `/attestations` UI (cleared at logout).
pub static HELD_AGENT_ATTESTATION: GlobalSignal<Option<OwnerAttestation>> =
    GlobalSignal::new(|| None);

/// Thread-safe mirror readable from non-UI `BlueSigner` threads without touching Dioxus Runtime.
static HELD_ATTESTATION_SYNC: LazyLock<RwLock<Option<(String, OwnerAttestation)>>> =
    LazyLock::new(|| RwLock::new(None));

/// Clear held NIP-OA credential from memory on logout / account switch.
pub fn clear_agent_attestation_state() {
    *HELD_ATTESTATION_SYNC
        .write()
        .unwrap_or_else(|e| e.into_inner()) = None;
    if dioxus::core::Runtime::try_current().is_some() {
        *HELD_AGENT_ATTESTATION.write() = None;
    }
}

/// Single verified entry gate: validates BIP-340 Schnorr proof against `account_pubkey_hex`
/// before persisting to memory and per-account storage.
pub fn store_held_attestation(
    account_pubkey_hex: &str,
    attestation: OwnerAttestation,
) -> Result<(), String> {
    let normalized = attestation.normalized()?;
    normalized.verify(account_pubkey_hex)?;
    let pk_norm = account_pubkey_hex.trim().to_ascii_lowercase();
    if let Ok(json) = serde_json::to_string(&normalized) {
        let _ = storage::set(&format!("{STORAGE_PREFIX}{pk_norm}"), &json);
    }
    *HELD_ATTESTATION_SYNC
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some((pk_norm, normalized.clone()));
    if dioxus::core::Runtime::try_current().is_some() {
        *HELD_AGENT_ATTESTATION.write() = Some(normalized);
    }
    Ok(())
}

/// Remove the held credential for the active account from memory and storage.
pub fn remove_held_attestation(account_pubkey_hex: &str) {
    let pk_norm = account_pubkey_hex.trim().to_ascii_lowercase();
    let _ = storage::delete(&format!("{STORAGE_PREFIX}{pk_norm}"));
    clear_agent_attestation_state();
}

/// Restore and cryptographically re-verify any saved credential for `account_pubkey_hex`.
pub fn restore_held_attestation_for_account(account_pubkey_hex: &str) -> Option<OwnerAttestation> {
    let pk_norm = account_pubkey_hex.trim().to_ascii_lowercase();
    clear_agent_attestation_state();
    let json: String = storage::get(&format!("{STORAGE_PREFIX}{pk_norm}")).ok()?;
    let raw: OwnerAttestation = serde_json::from_str(&json).ok()?;
    let att = match raw.normalized() {
        Ok(n) if n.verify(&pk_norm).is_ok() => n,
        _ => {
            let _ = storage::delete(&format!("{STORAGE_PREFIX}{pk_norm}"));
            return None;
        }
    };
    *HELD_ATTESTATION_SYNC
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some((pk_norm, att.clone()));
    if dioxus::core::Runtime::try_current().is_some() {
        *HELD_AGENT_ATTESTATION.write() = Some(att.clone());
    }
    Some(att)
}

/// Return the NIP-OA `["auth", owner_hex, conditions, sig_hex]` tag to inject onto a NIP-42 AUTH event
/// if and only if a verified, temporally valid credential is held for `signer_pubkey_hex`.
pub fn current_valid_auth_tag_for_signer(
    signer_pubkey_hex: &str,
    now_secs: u64,
    event_kind: u16,
) -> Option<Tag> {
    let guard = HELD_ATTESTATION_SYNC
        .read()
        .unwrap_or_else(|e| e.into_inner());
    let (bound_pk, att) = guard.as_ref()?;
    if !bound_pk.eq_ignore_ascii_case(signer_pubkey_hex) {
        return None;
    }
    if att.verify(signer_pubkey_hex).is_err() {
        return None;
    }
    if !att.is_valid_at(now_secs, Some(event_kind)) {
        return None;
    }
    Some(att.to_auth_tag())
}

/// Convenience helper restoring the active account's credential if logged in
/// (also re-syncing if the in-memory cache belongs to a previous account).
pub fn ensure_restored_for_current_account() {
    let Some(pk) = auth_store::get_pubkey() else {
        clear_agent_attestation_state();
        return;
    };
    let needs_restore = {
        let guard = HELD_ATTESTATION_SYNC
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some((bound_pk, _)) => !bound_pk.eq_ignore_ascii_case(&pk),
            None => true,
        }
    };
    if needs_restore {
        let _ = restore_held_attestation_for_account(&pk);
    }
}
