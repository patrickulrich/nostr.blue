//! Optional NIP-78 (`kind:30078`) NIP-44 self-encrypted Spark mnemonic backup &
//! cross-app restore (`d = "spark-wallet-backup:<sha256_16hex>"`).
//!
//! Security contract:
//! - Strictly NIP-44 encrypted to self via the user's active Nostr signer — NEVER
//!   writes or accepts plaintext backup payloads.
//! - Uses only sanctioned `nostr_client::fetch` and `publish_queue::enqueue_builder`.

use dioxus::prelude::ReadableExt;
use nostr::event::{EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::{auth_store, onboarding, signer};
use crate::utils::zeroize_string::ZeroizeString;

#[derive(Serialize, Deserialize)]
struct SparkNip78BackupPayload {
    version: u32,
    mnemonic: String,
    #[serde(default)]
    updated_at: u64,
}

/// Compute the deterministic pubkey-scoped NIP-78 `d` tag:
/// `spark-wallet-backup:<first 16 hex chars of SHA256(lowercase_pubkey_hex)>`.
pub fn backup_d_tag(pubkey_hex: &str) -> String {
    let lower = pubkey_hex.trim().to_ascii_lowercase();
    let digest = Sha256::digest(lower.as_bytes());
    let mut suffix = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut suffix, "{b:02x}");
    }
    format!("spark-wallet-backup:{suffix}")
}

/// Non-intrusive relay probe checking whether a NIP-78 encrypted Spark backup event
/// exists for the active user (NEVER auto-decrypts; only sets a UI hint).
pub async fn probe_backup_exists() -> Result<bool, String> {
    let pk_hex = auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or("Not authenticated")?;
    let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
    let d_tag = backup_d_tag(&pk_hex);
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(d_tag)
        .limit(1);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Fast)
        .await
        .map_err(|e| format!("Failed checking encrypted Spark backup: {e}"))?;
    let has_content = events
        .into_iter()
        .max_by_key(|e| e.created_at)
        .is_some_and(|e| !e.content.trim().is_empty());
    Ok(has_content)
}

/// Publish the given BIP-39 mnemonic as a strictly NIP-44 self-encrypted NIP-78
/// `kind:30078` backup event (`d = "spark-wallet-backup:<sha256_16hex>"`).
pub async fn publish_encrypted_backup(mnemonic: &str) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to publish an encrypted backup".to_string());
    }
    let valid = onboarding::validate_funds_mnemonic(mnemonic)?;
    let pk_hex = auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or("Not authenticated")?;
    let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
    let active_signer = signer::get_signer()
        .ok_or("No active signer available for NIP-44 encryption")?
        .as_nostr_signer();

    let payload = SparkNip78BackupPayload {
        version: 1,
        mnemonic: valid.0.clone(),
        updated_at: crate::platform::timestamp::now_secs(),
    };
    let plaintext = ZeroizeString(
        serde_json::to_string(&payload)
            .map_err(|e| format!("Failed to serialize Spark backup payload: {e}"))?,
    );
    let ciphertext = active_signer
        .nip44_encrypt(&pk, &plaintext)
        .await
        .map_err(|e| format!("NIP-44 encryption failed: {e}"))?;
    drop(plaintext);

    let builder = EventBuilder::new(Kind::ApplicationSpecificData, ciphertext)
        .tag(Tag::identifier(backup_d_tag(&pk_hex)));
    publish_queue::enqueue_builder(builder, QueueEventType::Other("spark_backup".to_string()))
        .await
        .map_err(|e| format!("Failed to publish encrypted Spark backup: {e}"))?;
    Ok(())
}

/// Fetch and NIP-44-decrypt the user's NIP-78 encrypted Spark mnemonic backup.
/// Strictly refuses unencrypted/plaintext payloads.
pub async fn restore_encrypted_backup() -> Result<ZeroizeString, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to decrypt your Spark backup".to_string());
    }
    let pk_hex = auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or("Not authenticated")?;
    let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
    let d_tag = backup_d_tag(&pk_hex);
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(d_tag)
        .limit(1);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed fetching encrypted Spark backup: {e}"))?;
    let newest = events
        .into_iter()
        .filter(|e| e.verify().is_ok())
        .max_by_key(|e| e.created_at)
        .ok_or("No encrypted Spark backup found on your relays")?;
    let content = newest.content.trim();
    if content.is_empty() {
        return Err("Encrypted Spark backup event is empty".to_string());
    }

    let active_signer = signer::get_signer()
        .ok_or("No active signer available for NIP-44 decryption")?
        .as_nostr_signer();
    let plaintext = ZeroizeString(
        active_signer
            .nip44_decrypt(&pk, content)
            .await
            .map_err(|e| format!("NIP-44 decryption failed (refusing plaintext): {e}"))?,
    );

    // Accept structured JSON (`{"mnemonic": "..."}` / `{"seed": "..."}`) or direct mnemonic string.
    let candidate = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&plaintext) {
        v.get("mnemonic")
            .or_else(|| v.get("seed"))
            .and_then(|s| s.as_str())
            .map(ToString::to_string)
            .ok_or("Decrypted backup JSON did not contain a mnemonic field")?
    } else {
        plaintext.0.clone()
    };

    onboarding::validate_funds_mnemonic(&candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_d_tag_is_deterministic_and_case_insensitive() {
        let pk_lower = "ab".repeat(32);
        let pk_upper = "AB".repeat(32);
        let tag_a = backup_d_tag(&pk_lower);
        let tag_b = backup_d_tag(&pk_upper);
        assert_eq!(tag_a, tag_b);
        assert!(tag_a.starts_with("spark-wallet-backup:"));
        assert_eq!(tag_a.len(), "spark-wallet-backup:".len() + 16);
    }
}
