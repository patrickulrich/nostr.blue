//! Optional NIP-78 (`kind:30078`) NIP-44 self-encrypted Spark mnemonic backup,
//! multi-slot `spark-wallet-backup*` restore, tombstone handling, and scoped deletion.
//!
//! Security & interoperability contract:
//! - Publishes to our privacy-preserving pubkey-scoped slot
//!   (`d = "spark-wallet-backup:<SHA256(lowercase_pubkey_hex)[..16]>"`) — never hashes
//!   the recovery phrase into a public relay tag.
//! - Discovers both `"spark-wallet-backup"` (legacy unscoped slot) and
//!   `"spark-wallet-backup:<16hex>"` slots via NIP-78 `kind:30078` fetch (`limit(100)` +
//!   `FetchProfile::Discovery`), strictly verifying `kind`, `pubkey`, BIP-340 signature,
//!   and `is_spark_backup_d_tag` BEFORE NIP-01 per-`d`-tag deduplication.
//! - Accepts both structured JSON v1 (`{"mnemonic":...}` / `{"seed":...}`) and raw
//!   BIP-39 NIP-44 ciphertexts; strictly refuses unencrypted/plaintext payloads.
//! - Honors empty-content and `["deleted", "true"]` tombstones, and restricts
//!   `delete_encrypted_backup` exclusively to verified `spark-wallet-backup*` `d` tags.
//! - Uses only sanctioned `nostr_client::fetch` and `publish_queue::enqueue_builder`.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::Duration;

use dioxus::prelude::ReadableExt;
use nostr::event::{Event, EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::CompactSortExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::{auth_store, onboarding, relay, signer};
use crate::utils::zeroize_string::ZeroizeString;

/// Legacy unscoped NIP-78 Spark backup `d` tag.
pub const LEGACY_BACKUP_D_TAG: &str = "spark-wallet-backup";
/// Prefix for scoped 16-hex-char NIP-78 Spark backup `d` tags.
pub const BACKUP_D_TAG_PREFIX: &str = "spark-wallet-backup:";
/// Query bound for scanning the active user's `kind:30078` slots without `.limit(1)` shadowing
/// or forbidden `.limit(0)`.
const BACKUP_SCAN_LIMIT: usize = 100;

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct SparkNip78BackupPayload {
    #[zeroize(skip)]
    version: u32,
    mnemonic: String,
    #[zeroize(skip)]
    updated_at: u64,
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct SparkNip78RestoreJson {
    #[serde(default)]
    mnemonic: Option<String>,
    #[serde(default)]
    seed: Option<String>,
}

/// Summary of an active (non-tombstoned) NIP-78 encrypted Spark backup slot found on relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SparkBackupSlotInfo {
    pub d_tag: String,
    pub created_at: u64,
    pub is_primary_slot: bool,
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
    format!("{BACKUP_D_TAG_PREFIX}{suffix}")
}

/// Strict allowlist for NIP-78 `d` tags belonging to Spark wallet backups:
/// - `"spark-wallet-backup"` (legacy unscoped slot)
/// - `"spark-wallet-backup:<16 hex chars>"` (scoped hex slot)
///
/// Rejects every other `kind:30078` identifier (such as `nostr.blue/prefs`) so restore
/// discovery and tombstone deletion can never touch unrelated application data.
pub fn is_spark_backup_d_tag(d_tag: &str) -> bool {
    if d_tag == LEGACY_BACKUP_D_TAG {
        return true;
    }
    if let Some(suffix) = d_tag.strip_prefix(BACKUP_D_TAG_PREFIX) {
        return suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Returns `true` when a `kind:30078` backup event is a tombstone (empty/whitespace content
/// or carrying a `["deleted", "true"]` tag).
pub fn is_backup_tombstone(event: &Event) -> bool {
    if event.content.trim().is_empty() {
        return true;
    }
    event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        slice.len() >= 2
            && slice[0].eq_ignore_ascii_case("deleted")
            && slice[1].eq_ignore_ascii_case("true")
    })
}

/// Filter, verify, deduplicate per `d` tag (NIP-01 tie-break `(created_at, Reverse(id))`),
/// and drop tombstoned slots from raw relay `kind:30078` events.
///
/// Returns active `(d_tag, newest_event)` pairs ordered newest-first.
pub fn select_active_spark_backups(
    events: Vec<Event>,
    expected_author: PublicKey,
) -> Vec<(String, Event)> {
    let mut winners_by_d: HashMap<String, Event> = HashMap::new();
    for event in events {
        if event.kind != Kind::ApplicationSpecificData
            || event.pubkey != expected_author
            || event.verify().is_err()
        {
            continue;
        }
        let Some(d_tag) = event.tags.identifier() else {
            continue;
        };
        if !is_spark_backup_d_tag(&d_tag) {
            continue;
        }
        match winners_by_d.get(&d_tag) {
            Some(existing)
                if (existing.created_at, Reverse(existing.id))
                    >= (event.created_at, Reverse(event.id)) => {}
            _ => {
                winners_by_d.insert(d_tag, event);
            }
        }
    }

    let mut active: Vec<(String, Event)> = winners_by_d
        .into_iter()
        .filter(|(_, ev)| !is_backup_tombstone(ev))
        .collect();
    active.sort_compact_by(|a, b| {
        b.1.created_at
            .cmp(&a.1.created_at)
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    active
}

fn extract_mnemonic_from_decrypted(
    plaintext: &Zeroizing<String>,
) -> Result<Zeroizing<String>, String> {
    let trimmed = plaintext.trim();
    if trimmed.starts_with('{') {
        let parsed: SparkNip78RestoreJson = serde_json::from_str(trimmed)
            .map_err(|_| "Decrypted Spark backup JSON is malformed".to_string())?;
        let candidate = parsed
            .mnemonic
            .as_deref()
            .or(parsed.seed.as_deref())
            .map(|s| Zeroizing::new(s.to_string()))
            .ok_or_else(|| "Decrypted backup JSON did not contain a mnemonic field".to_string())?;
        return Ok(candidate);
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

fn build_backup_tombstone_builder(d_tag: &str) -> Result<EventBuilder, String> {
    if !is_spark_backup_d_tag(d_tag) {
        return Err(format!(
            "Refusing to delete non-Spark NIP-78 slot '{d_tag}'"
        ));
    }
    Ok(EventBuilder::new(Kind::ApplicationSpecificData, "")
        .tag(Tag::identifier(d_tag))
        .tag(Tag::custom("deleted", ["true"])))
}

async fn resolve_active_signer_and_pubkey(
    session_gen: u64,
    expected_pk_hex: Option<&str>,
    err_no_signer: &str,
) -> Result<(std::sync::Arc<dyn signer::BlueSigner>, PublicKey), String> {
    if let Some(expected) = expected_pk_hex {
        super::init::ensure_spark_session(session_gen, expected)?;
    } else if !auth_store::session_current(session_gen) {
        return Err("Session changed; aborting Spark backup operation".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() && !*nostr_client::HAS_SIGNER.peek() {
        return Err(err_no_signer.to_string());
    }
    let active_signer = signer::get_signer()
        .ok_or_else(|| err_no_signer.to_string())?
        .as_nostr_signer();
    let pk = active_signer
        .get_public_key()
        .await
        .map_err(|e| format!("Failed resolving active signer public key: {e}"))?;
    let pk_hex = pk.to_hex();
    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    if let Some(expected) = expected_pk_hex
        && !pk_hex.eq_ignore_ascii_case(expected)
    {
        return Err("Active account changed; aborting Spark backup operation".to_string());
    }
    Ok((active_signer, pk))
}

async fn fetch_active_backup_events(
    session_gen: u64,
    pk: PublicKey,
    context: &str,
) -> Result<Vec<(String, Event)>, String> {
    let pk_hex = pk.to_hex();
    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    let _ = relay::wait_for_user_relays(Duration::from_secs(8), context).await;
    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .limit(BACKUP_SCAN_LIMIT);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed fetching encrypted Spark backups: {e}"))?;
    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    Ok(select_active_spark_backups(events, pk))
}

pub(crate) async fn probe_backup_exists_for_session(
    session_gen: u64,
    expected_pk_hex: &str,
) -> Result<bool, String> {
    super::init::ensure_spark_session(session_gen, expected_pk_hex)?;
    let has_signer =
        dioxus::core::Runtime::try_current().is_some() && *nostr_client::HAS_SIGNER.peek();
    let pk = if has_signer
        && let Some(active) = signer::get_signer()
        && let Ok(signer_pk) = active.as_nostr_signer().get_public_key().await
    {
        super::init::ensure_spark_session(session_gen, expected_pk_hex)?;
        if !signer_pk.to_hex().eq_ignore_ascii_case(expected_pk_hex) {
            return Err("Active account changed; aborting Spark backup probe".to_string());
        }
        signer_pk
    } else {
        PublicKey::parse(expected_pk_hex).map_err(|e| e.to_string())?
    };

    let active = fetch_active_backup_events(session_gen, pk, "spark_probe_nip78_backup").await?;
    Ok(!active.is_empty())
}

/// Non-intrusive relay probe checking whether any active NIP-78 encrypted Spark backup
/// slot exists for the active user (NEVER auto-decrypts; only sets a UI hint).
pub async fn probe_backup_exists() -> Result<bool, String> {
    let session_gen = auth_store::session_generation();
    let pk_hex = super::init::active_pubkey_hex().ok_or("Not authenticated")?;
    probe_backup_exists_for_session(session_gen, &pk_hex).await
}

pub(crate) async fn list_backup_slots_for_session(
    session_gen: u64,
    expected_pk_hex: Option<&str>,
) -> Result<Vec<SparkBackupSlotInfo>, String> {
    let (_, pk) = resolve_active_signer_and_pubkey(
        session_gen,
        expected_pk_hex,
        "Sign in with a signer to scan encrypted Spark backups",
    )
    .await?;
    let primary = backup_d_tag(&pk.to_hex());
    let active = fetch_active_backup_events(session_gen, pk, "spark_list_nip78_backups").await?;
    Ok(active
        .into_iter()
        .map(|(d_tag, ev)| SparkBackupSlotInfo {
            is_primary_slot: d_tag == primary,
            d_tag,
            created_at: ev.created_at.as_secs(),
        })
        .collect())
}

/// List all active (non-tombstoned) NIP-78 Spark backup slots (`spark-wallet-backup*`)
/// authored by the active signer, newest first (without decrypting any payloads).
pub async fn list_backup_slots() -> Result<Vec<SparkBackupSlotInfo>, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = super::init::active_pubkey_hex();
    list_backup_slots_for_session(session_gen, expected_pk.as_deref()).await
}

pub(crate) async fn publish_encrypted_backup_for_session(
    session_gen: u64,
    expected_pk_hex: Option<&str>,
    mnemonic: &str,
) -> Result<(), String> {
    let (active_signer, pk) = resolve_active_signer_and_pubkey(
        session_gen,
        expected_pk_hex,
        "Sign in with a signer to publish an encrypted backup",
    )
    .await?;
    let pk_hex = pk.to_hex();
    let valid = onboarding::validate_funds_mnemonic(mnemonic)?;
    let _ = relay::wait_for_user_relays(Duration::from_secs(8), "spark_publish_nip78_backup").await;
    super::init::ensure_spark_session(session_gen, &pk_hex)?;

    let payload = SparkNip78BackupPayload {
        version: 1,
        mnemonic: valid.0.clone(),
        updated_at: crate::platform::timestamp::now_secs(),
    };
    let plaintext = Zeroizing::new(
        serde_json::to_string(&payload)
            .map_err(|e| format!("Failed to serialize Spark backup payload: {e}"))?,
    );
    drop(payload);

    let ciphertext = active_signer
        .nip44_encrypt(&pk, plaintext.as_str())
        .await
        .map_err(|e| format!("NIP-44 encryption failed: {e}"))?;
    drop(plaintext);
    super::init::ensure_spark_session(session_gen, &pk_hex)?;

    let d_tag = backup_d_tag(&pk_hex);
    let builder =
        EventBuilder::new(Kind::ApplicationSpecificData, ciphertext).tag(Tag::identifier(d_tag));
    publish_queue::enqueue_builder(builder, QueueEventType::Other("spark_backup".to_string()))
        .await
        .map_err(|e| format!("Failed to publish encrypted Spark backup: {e}"))?;
    Ok(())
}

/// Publish the given BIP-39 mnemonic as a strictly NIP-44 self-encrypted NIP-78
/// `kind:30078` backup event (`d = "spark-wallet-backup:<sha256_16hex>"`).
pub async fn publish_encrypted_backup(mnemonic: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = super::init::active_pubkey_hex();
    publish_encrypted_backup_for_session(session_gen, expected_pk.as_deref(), mnemonic).await
}

pub(crate) async fn restore_encrypted_backup_for_slot_session(
    session_gen: u64,
    expected_pk_hex: Option<&str>,
    slot_d_tag: Option<&str>,
) -> Result<ZeroizeString, String> {
    if let Some(tag) = slot_d_tag
        && !is_spark_backup_d_tag(tag)
    {
        return Err(format!("Invalid Spark backup slot identifier '{tag}'"));
    }

    let (active_signer, pk) = resolve_active_signer_and_pubkey(
        session_gen,
        expected_pk_hex,
        "Sign in with a signer to decrypt your Spark backup",
    )
    .await?;
    let pk_hex = pk.to_hex();
    let active = fetch_active_backup_events(session_gen, pk, "spark_restore_nip78_backup").await?;

    let (_, chosen) = match slot_d_tag {
        Some(target) => active
            .into_iter()
            .find(|(d, _)| d == target)
            .ok_or_else(|| format!("No active encrypted Spark backup found in slot '{target}'"))?,
        None => active
            .into_iter()
            .next()
            .ok_or_else(|| "No active encrypted Spark backup found on your relays".to_string())?,
    };

    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    let content = chosen.content.trim();
    let plaintext = Zeroizing::new(
        active_signer
            .nip44_decrypt(&pk, content)
            .await
            .map_err(|e| format!("NIP-44 decryption failed (refusing plaintext): {e}"))?,
    );
    super::init::ensure_spark_session(session_gen, &pk_hex)?;
    let candidate = extract_mnemonic_from_decrypted(&plaintext)?;
    drop(plaintext);

    onboarding::validate_funds_mnemonic(candidate.as_str())
}

/// Fetch and NIP-44-decrypt a NIP-78 encrypted Spark mnemonic backup from either a
/// specific verified `spark-wallet-backup*` slot (`Some(d_tag)`) or the newest active
/// slot (`None`). Strictly refuses unencrypted/plaintext payloads and skips tombstones.
pub async fn restore_encrypted_backup_for_slot(
    slot_d_tag: Option<&str>,
) -> Result<ZeroizeString, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = super::init::active_pubkey_hex();
    restore_encrypted_backup_for_slot_session(session_gen, expected_pk.as_deref(), slot_d_tag).await
}

/// Fetch and NIP-44-decrypt the newest active NIP-78 encrypted Spark mnemonic backup
/// across all `spark-wallet-backup*` slots.
pub async fn restore_encrypted_backup() -> Result<ZeroizeString, String> {
    restore_encrypted_backup_for_slot(None).await
}

pub(crate) async fn delete_encrypted_backup_for_session(
    session_gen: u64,
    expected_pk_hex: Option<&str>,
    d_tag: &str,
) -> Result<(), String> {
    let builder = build_backup_tombstone_builder(d_tag)?;
    let (_, pk) = resolve_active_signer_and_pubkey(
        session_gen,
        expected_pk_hex,
        "Sign in with a signer to delete an encrypted backup",
    )
    .await?;
    let pk_hex = pk.to_hex();
    let _ = relay::wait_for_user_relays(Duration::from_secs(8), "spark_delete_nip78_backup").await;
    super::init::ensure_spark_session(session_gen, &pk_hex)?;

    publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("spark_backup_delete".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to delete encrypted Spark backup: {e}"))?;
    Ok(())
}

/// Publish an explicit tombstone (`content = ""`, `["deleted", "true"]`) for a single
/// verified `spark-wallet-backup*` NIP-78 slot.
///
/// Strictly rejects any `d_tag` outside `is_spark_backup_d_tag` so unrelated `kind:30078`
/// events (such as `nostr.blue/prefs`) can never be overwritten.
pub async fn delete_encrypted_backup(d_tag: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = super::init::active_pubkey_hex();
    delete_encrypted_backup_for_session(session_gen, expected_pk.as_deref(), d_tag).await
}

#[cfg(test)]
mod tests {
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    use super::*;

    fn signed_app_data(
        keys: &Keys,
        d_tag: &str,
        content: &str,
        ts: u64,
        deleted: bool,
    ) -> Event {
        let mut builder = EventBuilder::new(Kind::ApplicationSpecificData, content)
            .tag(Tag::identifier(d_tag))
            .custom_created_at(Timestamp::from(ts));
        if deleted {
            builder = builder.tag(Tag::custom("deleted", ["true"]));
        }
        builder.finalize(keys).unwrap()
    }

    #[test]
    fn backup_d_tag_is_deterministic_case_insensitive_and_allowlisted() {
        let pk_lower = "ab".repeat(32);
        let pk_upper = "AB".repeat(32);
        let tag_a = backup_d_tag(&pk_lower);
        let tag_b = backup_d_tag(&pk_upper);
        assert_eq!(tag_a, tag_b);
        assert!(tag_a.starts_with(BACKUP_D_TAG_PREFIX));
        assert_eq!(tag_a.len(), BACKUP_D_TAG_PREFIX.len() + 16);

        assert!(is_spark_backup_d_tag(LEGACY_BACKUP_D_TAG));
        assert!(is_spark_backup_d_tag(&tag_a));
        assert!(is_spark_backup_d_tag("spark-wallet-backup:0123456789abcdef"));

        // Strictly reject unrelated or malformed d-tags.
        assert!(!is_spark_backup_d_tag("nostr.blue/prefs"));
        assert!(!is_spark_backup_d_tag("spark-wallet-backup:"));
        assert!(!is_spark_backup_d_tag("spark-wallet-backup:1234"));
        assert!(!is_spark_backup_d_tag("spark-wallet-backup:0123456789abcdeg"));
        assert!(!is_spark_backup_d_tag("spark-wallet-backup-extra"));
        assert!(!is_spark_backup_d_tag(""));
    }

    #[test]
    fn selects_multi_slot_backups_filters_forged_and_honors_tombstones() {
        let owner = Keys::generate();
        let attacker = Keys::generate();
        let primary_d = backup_d_tag(&owner.public_key().to_hex());
        let other_slot_d = "spark-wallet-backup:fedcba9876543210";

        let valid_primary = signed_app_data(&owner, &primary_d, "ciphertext-primary-v2", 200, false);
        let older_primary = signed_app_data(&owner, &primary_d, "ciphertext-primary-v1", 100, false);
        let valid_legacy = signed_app_data(&owner, LEGACY_BACKUP_D_TAG, "ciphertext-legacy", 150, false);
        let deleted_slot_old = signed_app_data(&owner, other_slot_d, "ciphertext-old-slot", 120, false);
        // Newer tombstone with non-empty content + ["deleted", "true"] MUST suppress deleted_slot_old.
        let deleted_slot_tombstone =
            signed_app_data(&owner, other_slot_d, "stale-body-marked-deleted", 180, true);
        // Unrelated app prefs event with newer timestamp MUST be ignored.
        let unrelated_prefs = signed_app_data(&owner, "nostr.blue/prefs", "prefs-blob", 999, false);
        // Attacker-signed event targeting the same d-tag MUST be ignored.
        let forged_author = signed_app_data(&attacker, &primary_d, "attacker-seed", 500, false);
        // Tampered signature event with newer timestamp MUST be rejected before dedup.
        let mut tampered_sig = signed_app_data(&owner, &primary_d, "tampered", 600, false);
        tampered_sig.content = "mutated-after-signing".to_string();

        let active = select_active_spark_backups(
            vec![
                older_primary,
                valid_legacy.clone(),
                valid_primary.clone(),
                deleted_slot_old,
                deleted_slot_tombstone,
                unrelated_prefs,
                forged_author,
                tampered_sig,
            ],
            owner.public_key(),
        );

        assert_eq!(active.len(), 2);
        assert_eq!(active[0].0, primary_d);
        assert_eq!(active[0].1.id, valid_primary.id);
        assert_eq!(active[1].0, LEGACY_BACKUP_D_TAG);
        assert_eq!(active[1].1.id, valid_legacy.id);
    }

    #[test]
    fn empty_tombstone_suppresses_older_backup_and_nip01_tie_break_prefers_lowest_id() {
        let owner = Keys::generate();
        let d_tag = backup_d_tag(&owner.public_key().to_hex());

        // Equal created_at tie-break: lowest event ID must win per NIP-01.
        let ev_a = signed_app_data(&owner, &d_tag, "cipher-a", 300, false);
        let ev_b = signed_app_data(&owner, &d_tag, "cipher-b", 300, false);
        let expected_winner = if ev_a.id < ev_b.id {
            ev_a.id
        } else {
            ev_b.id
        };
        let active = select_active_spark_backups(vec![ev_a.clone(), ev_b.clone()], owner.public_key());
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].1.id, expected_winner);

        // Newer empty-content tombstone removes the slot completely.
        let empty_tombstone = signed_app_data(&owner, &d_tag, "   ", 301, false);
        let active_after_delete =
            select_active_spark_backups(vec![ev_a, ev_b, empty_tombstone], owner.public_key());
        assert!(active_after_delete.is_empty());
    }

    #[test]
    fn delete_tombstone_builder_guards_d_tag_and_emits_deleted_tag() {
        assert!(build_backup_tombstone_builder("nostr.blue/prefs").is_err());
        assert!(build_backup_tombstone_builder("spark-wallet-backup:bad").is_err());

        let owner = Keys::generate();
        let d_tag = backup_d_tag(&owner.public_key().to_hex());
        let ev = build_backup_tombstone_builder(&d_tag)
            .unwrap()
            .custom_created_at(Timestamp::from(1_750_000_000))
            .finalize(&owner)
            .unwrap();
        assert_eq!(ev.kind, Kind::ApplicationSpecificData);
        assert!(ev.content.is_empty());
        assert_eq!(ev.tags.identifier().as_deref(), Some(d_tag.as_str()));
        assert!(is_backup_tombstone(&ev));
    }

    #[test]
    fn extracts_json_and_raw_bip39_backup_payloads() {
        let json_mnemonic = Zeroizing::new(
            r#"{"version":1,"mnemonic":"abandon abandon abandon about","updated_at":1}"#.to_string(),
        );
        assert_eq!(
            extract_mnemonic_from_decrypted(&json_mnemonic).unwrap().as_str(),
            "abandon abandon abandon about"
        );

        let json_seed = Zeroizing::new(r#"{"seed":"abandon abandon about"}"#.to_string());
        assert_eq!(
            extract_mnemonic_from_decrypted(&json_seed).unwrap().as_str(),
            "abandon abandon about"
        );

        let raw = Zeroizing::new("  abandon abandon about \n".to_string());
        assert_eq!(
            extract_mnemonic_from_decrypted(&raw).unwrap().as_str(),
            "abandon abandon about"
        );

        let missing = Zeroizing::new(r#"{"version":1}"#.to_string());
        assert!(extract_mnemonic_from_decrypted(&missing).is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn nip78_backup_ops_fail_closed_on_stale_session_generation() {
        let pk_hex = "aa".repeat(32);
        let stale_gen = auth_store::session_generation().wrapping_add(1);

        assert!(
            publish_encrypted_backup_for_session(
                stale_gen,
                Some(&pk_hex),
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            )
            .await
            .is_err()
        );
        assert!(
            restore_encrypted_backup_for_slot_session(stale_gen, Some(&pk_hex), None)
                .await
                .is_err()
        );
        assert!(
            delete_encrypted_backup_for_session(stale_gen, Some(&pk_hex), LEGACY_BACKUP_D_TAG)
                .await
                .is_err()
        );
        assert!(
            list_backup_slots_for_session(stale_gen, Some(&pk_hex))
                .await
                .is_err()
        );
    }
}
