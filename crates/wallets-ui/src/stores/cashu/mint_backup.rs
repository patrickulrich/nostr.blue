//! NUT-27 mint-list backup.
//!
//! Publishes the user's mint list as a NIP-78 addressable event (kind
//! 30078, `d`-tag `mint-list`) encrypted with NIP-44 to self under
//! deterministic keys derived per NUT-27 — matching the standard
//! `cashu::nuts::nut27` backup scheme.
//!
//! ## Key derivation
//! NUT-27 derives its keys from `SHA256(bip39_seed || "cashu-mint-backup")`
//! where `bip39_seed = mnemonic.to_seed("")`. nostr.blue mediates that
//! through BIP-39: the wallet seed is hashed into 32 bytes of entropy,
//! rendered as a 24-word mnemonic (`backup_mnemonic_words` reveals it), and
//! re-expanded with an empty passphrase. The interop claim therefore holds
//! *given the revealed phrase*: any NUT-27 client fed the same words
//! derives the same keys and can read the backup, independently of the
//! nostr identity key. Restores try the legacy direct-wallet-seed keys as
//! a fallback so backup events published before the BIP-39 mediation still
//! resolve.
//!
//! Ported from `cashu::nuts::nut27` (its event builder is typed against
//! cashu's nostr-sdk 0.44 — a different nostr instance than ours), so the
//! derivation, event construction, and parsing live here against nostr
//! 0.45 and the shared publish queue. The `d`-tag namespace (`mint-list`)
//! is disjoint from our NIP-78 preference blobs (`nostr.blue/*`), and both
//! our prefs subscriptions and fetches filter by `d` server-side, so the
//! two event families never interact.

use dioxus::prelude::ReadableExt;
use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind, Tag};
use nostr::key::Keys;
use nostr::nips::nip44;
use nostr_sdk::prelude::Filter;

use crate::stores::nostr_client;

/// NUT-27 `d`-tag identifier (distinct from `nostr.blue/prefs` etc.).
const MINT_LIST_IDENTIFIER: &str = "mint-list";
/// NUT-27 key-derivation domain separator.
const DOMAIN_SEPARATOR: &[u8] = b"cashu-mint-backup";
/// Domain separator for the BIP-39 entropy that feeds the NUT-27 mnemonic.
const NUT27_ENTROPY_DOMAIN: &[u8] = b"nut27-mnemonic-entropy";

/// NUT-27 backup payload (the NIP-44 plaintext).
///
/// Ported from `cashu::nuts::nut27::MintBackup` (identical serde shape)
/// because the upstream module is feature-gated behind cashu's nostr-sdk
/// 0.44 dependency — a different nostr instance than ours.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MintBackup {
    /// List of mint URLs.
    pub mints: Vec<String>,
    /// Unix timestamp of when the backup was created.
    pub timestamp: u64,
}

impl MintBackup {
    /// Create a new mint backup with the current timestamp.
    pub fn new(mints: Vec<String>) -> Self {
        // Platform clock: `std::time::SystemTime` panics under WASM.
        let timestamp = crate::platform::timestamp::now_secs();
        Self { mints, timestamp }
    }
}

/// Deterministically derive the NUT-27 backup keys from the BIP-39 seed:
/// `SHA256(seed || "cashu-mint-backup")` → nostr secret key (NUT-27).
pub fn derive_backup_keys(seed: &[u8; 64]) -> Result<Keys, String> {
    let mut combined = Vec::with_capacity(seed.len() + DOMAIN_SEPARATOR.len());
    combined.extend_from_slice(seed);
    combined.extend_from_slice(DOMAIN_SEPARATOR);
    let private_key_bytes = bitcoin_hashes::sha256::Hash::hash(&combined).to_byte_array();
    let secret_key =
        nostr::key::SecretKey::from_slice(&private_key_bytes).map_err(|e| e.to_string())?;
    Ok(Keys::new(secret_key))
}

/// BIP-39 entropy for the NUT-27 mnemonic:
/// `SHA256(wallet_seed || "nut27-mnemonic-entropy")` — 32 bytes → 24 words.
fn nut27_entropy(wallet_seed: &[u8; 64]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(wallet_seed);
    hasher.update(NUT27_ENTROPY_DOMAIN);
    hasher.finalize().into()
}

/// The NUT-27 mnemonic deterministically derived from the wallet seed
/// (empty passphrase when expanded). Published backups are only portable
/// to other NUT-27 clients if this phrase is revealed to the user.
fn nut27_mnemonic(wallet_seed: &[u8; 64]) -> Result<bip39::Mnemonic, String> {
    bip39::Mnemonic::from_entropy(&nut27_entropy(wallet_seed)).map_err(|e| e.to_string())
}

/// BIP-39 seed the NUT-27 backup keys are derived from:
/// `nut27_mnemonic(wallet_seed).to_seed("")`.
fn nut27_seed(wallet_seed: &[u8; 64]) -> Result<[u8; 64], String> {
    Ok(nut27_mnemonic(wallet_seed)?.to_seed(""))
}

/// NUT-27 backup keys under the current (BIP-39-mediated) scheme.
fn nut27_backup_keys(wallet_seed: &[u8; 64]) -> Result<Keys, String> {
    derive_backup_keys(&nut27_seed(wallet_seed)?)
}

/// Revealed NUT-27 backup phrase paired with whether it is the account's
/// master BIP-39 Funding Key (which controls funds across all built-in wallets)
/// rather than a legacy mint-list-only phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPhraseInfo {
    pub words: Vec<String>,
    pub is_master_funding_key: bool,
}

fn seed_matches_unified_funding_key(
    schema: u32,
    active_seed: Option<&[u8; 64]>,
    unified_seed: Option<&[u8; 64]>,
) -> bool {
    if schema < crate::stores::onboarding::FUNDS_SCHEMA_V2 {
        return false;
    }
    match (active_seed, unified_seed) {
        (Some(active), Some(unified)) => active == unified,
        _ => false,
    }
}

/// Returns `true` only when the account is on schema >= v2 AND a unified
/// Funding Key mnemonic exists AND the active Cashu wallet seed actually
/// matches that unified Funding Key (preventing mixed legacy-v1 Cashu + v3
/// multi-wallet accounts from deriving or displaying the wrong phrase).
pub fn cashu_uses_unified_funding_key() -> bool {
    let schema = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek();
    if schema < crate::stores::onboarding::FUNDS_SCHEMA_V2 {
        return false;
    }
    let Some(funds_mnemonic) = crate::stores::onboarding::load_funds_mnemonic() else {
        return false;
    };
    let active_seed = super::internal::cached_wallet_seed();
    let unified_seed = crate::stores::onboarding::derive_cashu_nut13_seed(&funds_mnemonic).ok();
    seed_matches_unified_funding_key(schema, active_seed.as_deref(), unified_seed.as_ref())
}

/// Return the BIP-39 words behind the NUT-27 mint-list backup keys along with
/// whether the revealed words are the master BIP-39 Funding Key:
/// - For unified v2/v3 wallets whose active Cashu seed matches the unified
///   Funding Key: returns the master Funds Recovery Phrase directly.
/// - For legacy v1 wallets (including mixed accounts with an unconverted v1
///   Cashu wallet): returns the 24-word BIP-39-mediated mint-list phrase.
pub async fn backup_mnemonic_info() -> Result<BackupPhraseInfo, String> {
    // Resolve the active wallet seed FIRST so `cached_wallet_seed()` is
    // populated before checking `cashu_uses_unified_funding_key()` (critical
    // on mixed legacy-v1 Cashu + v3 accounts before wallet init).
    let wallet_seed = super::internal::derive_wallet_seed().await?;
    if cashu_uses_unified_funding_key()
        && let Some(funds_mnemonic) = crate::stores::onboarding::load_funds_mnemonic()
    {
        return Ok(BackupPhraseInfo {
            words: funds_mnemonic
                .split_whitespace()
                .map(str::to_string)
                .collect(),
            is_master_funding_key: true,
        });
    }
    Ok(BackupPhraseInfo {
        words: nut27_mnemonic(&wallet_seed)?
            .words()
            .map(str::to_string)
            .collect(),
        is_master_funding_key: false,
    })
}

/// Return the BIP-39 words behind the NUT-27 mint-list backup keys.
#[allow(dead_code)]
pub async fn backup_mnemonic_words() -> Result<Vec<String>, String> {
    Ok(backup_mnemonic_info().await?.words)
}

/// Build the signed kind-30078 mint-list backup event (NIP-44
/// self-encrypted under the seed-derived keys).
pub fn build_backup_event(seed: &[u8; 64], mints: Vec<String>) -> Result<Event, String> {
    let keys = derive_backup_keys(seed)?;
    let backup = MintBackup::new(mints);
    let plaintext = serde_json::to_string(&backup).map_err(|e| e.to_string())?;
    let content = nip44::encrypt(
        keys.secret_key(),
        &keys.public_key(),
        plaintext,
        nip44::Version::V2,
    )
    .map_err(|e| e.to_string())?;
    EventBuilder::new(Kind::ApplicationSpecificData, content)
        .custom_created_at(nostr::types::Timestamp::from(backup.timestamp))
        .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
        .tag(Tag::custom("client", ["nostr.blue"]))
        .finalize(&keys)
        .map_err(|e| e.to_string())
}

fn is_valid_backup_event(event: &Event, expected_pubkey: nostr::key::PublicKey) -> bool {
    event.kind == Kind::ApplicationSpecificData
        && event.pubkey == expected_pubkey
        && event.tags.identifier().as_deref() == Some(MINT_LIST_IDENTIFIER)
        && event.verify().is_ok()
}

/// Filter fetched NUT-27 candidates to verified events matching kind, author,
/// and `d`-tag before picking newest per NIP-01 tie-break (`created_at` desc,
/// `id` asc).
fn select_newest_backup_event(
    events: impl IntoIterator<Item = Event>,
    expected_pubkey: nostr::key::PublicKey,
) -> Option<Event> {
    events
        .into_iter()
        .filter(|e| is_valid_backup_event(e, expected_pubkey))
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
}

/// Verify kind/author/`d`-tag/signature, then decrypt and parse a mint backup event.
fn parse_backup_event(event: &Event, keys: &Keys) -> Result<MintBackup, String> {
    if event.kind != Kind::ApplicationSpecificData {
        return Err(format!(
            "NUT-27 unexpected event kind: {} (expected {})",
            event.kind.as_u16(),
            Kind::ApplicationSpecificData.as_u16()
        ));
    }
    if event.pubkey != keys.public_key() {
        return Err(format!(
            "NUT-27 unexpected author pubkey: {} (expected {})",
            event.pubkey.to_hex(),
            keys.public_key().to_hex()
        ));
    }
    if event.tags.identifier().as_deref() != Some(MINT_LIST_IDENTIFIER) {
        return Err(format!(
            "NUT-27 missing or unexpected d-tag (expected '{MINT_LIST_IDENTIFIER}')"
        ));
    }
    event
        .verify()
        .map_err(|e| format!("NUT-27 invalid event signature: {e}"))?;
    let plaintext = nip44::decrypt(
        keys.secret_key(),
        &keys.public_key(),
        event.content.as_str(),
    )
    .map_err(|e| format!("NUT-27 decrypt failed: {e}"))?;
    serde_json::from_str(&plaintext).map_err(|e| format!("NUT-27 parse failed: {e}"))
}

/// Publish the current mint list as a NUT-27 backup event through the
/// shared publish queue (pre-signed: the seed-derived keys, not the
/// identity, sign the event).
pub async fn publish_mint_backup() -> Result<String, String> {
    let mints: Vec<String> = super::mint_mgmt::get_mints()
        .into_iter()
        .filter(|url| url::Url::parse(url).is_ok())
        .collect();
    if mints.is_empty() {
        return Err("No mints to back up".to_string());
    }
    // Unified v2/v3 wallets whose active Cashu seed matches the unified Funding
    // Key use direct BIP-39 `funds_mnemonic.to_seed("")` per standard NUT-27;
    // legacy v1 Cashu wallets retain BIP-39 mediation for backward compatibility.
    let wallet_seed = super::internal::derive_wallet_seed().await?;
    let use_direct_v2 = cashu_uses_unified_funding_key();
    let seed = if use_direct_v2 {
        wallet_seed
    } else {
        nut27_seed(&wallet_seed)?
    };
    let event = build_backup_event(&seed, mints)?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("nut27_mint_backup".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await;
    Ok(event_id)
}

/// Fetch the latest verified NUT-27 backup event published under `keys`.
async fn fetch_backup_event(keys: &Keys) -> Result<Option<Event>, String> {
    let filter = Filter::new()
        .author(keys.public_key())
        .kind(Kind::ApplicationSpecificData)
        .identifier(MINT_LIST_IDENTIFIER)
        .limit(10);
    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Discovery).await?;
    Ok(select_newest_backup_event(events, keys.public_key()))
}

/// Fetch and decrypt the latest NUT-27 mint backup for this wallet's seed.
/// Returns `Ok(None)` when no backup event exists.
///
/// Tries:
/// 1. Direct v2 BIP-39 seed keys (when on unified Funds Phrase)
/// 2. BIP-39-mediated keys for the current wallet seed
/// 3. Legacy direct keys for the current wallet seed
/// 4. Archived legacy Cashu seeds (both mediated and direct) so pre-conversion
///    backups remain restorable forever.
pub async fn restore_mint_backup() -> Result<Option<Vec<String>>, String> {
    let wallet_seed = super::internal::derive_wallet_seed().await?;
    let mut candidate_keys: Vec<Keys> = Vec::new();
    let mut push_unique = |k: Keys| {
        if !candidate_keys.iter().any(|existing| existing.public_key() == k.public_key()) {
            candidate_keys.push(k);
        }
    };
    let is_v2 = cashu_uses_unified_funding_key();
    if is_v2
        && let Ok(k) = derive_backup_keys(&wallet_seed) {
            push_unique(k);
        }
    if let Ok(k) = nut27_backup_keys(&wallet_seed) {
        push_unique(k);
    }
    if let Ok(k) = derive_backup_keys(&wallet_seed) {
        push_unique(k);
    }
    for legacy_seed in crate::stores::onboarding::load_legacy_cashu_seeds() {
        if let Ok(k) = nut27_backup_keys(&legacy_seed) {
            push_unique(k);
        }
        if let Ok(k) = derive_backup_keys(&legacy_seed) {
            push_unique(k);
        }
    }
    for keys in candidate_keys {
        let Some(event) = fetch_backup_event(&keys).await? else {
            continue;
        };
        if let Ok(backup) = parse_backup_event(&event, &keys) {
            return Ok(Some(
                backup.mints.iter().map(|m| m.to_string()).collect(),
            ));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mints() -> Vec<String> {
        vec![
            "https://mint.example.com".to_string(),
            "https://other.example.com".to_string(),
        ]
    }

    #[test]
    fn derivation_is_deterministic_and_seed_scoped() {
        let seed_a = [7u8; 64];
        let seed_b = [8u8; 64];
        let keys_a1 = derive_backup_keys(&seed_a).unwrap();
        let keys_a2 = derive_backup_keys(&seed_a).unwrap();
        let keys_b = derive_backup_keys(&seed_b).unwrap();
        assert_eq!(keys_a1.public_key(), keys_a2.public_key());
        assert_ne!(keys_a1.public_key(), keys_b.public_key());
    }

    #[test]
    fn backup_event_round_trips() {
        let seed = [42u8; 64];
        let event = build_backup_event(&seed, test_mints()).unwrap();
        assert_eq!(event.kind, Kind::ApplicationSpecificData);
        assert_eq!(
            event.tags.identifier().as_deref(),
            Some(MINT_LIST_IDENTIFIER)
        );
        // Decrypt with the same seed's keys and recover the mint list.
        let keys = derive_backup_keys(&seed).unwrap();
        let backup = parse_backup_event(&event, &keys).unwrap();
        assert_eq!(
            backup.mints.iter().map(|m| m.to_string()).collect::<Vec<_>>(),
            vec![
                "https://mint.example.com".to_string(),
                "https://other.example.com".to_string(),
            ]
        );
    }

    #[test]
    fn wrong_seed_cannot_decrypt() {
        let seed = [42u8; 64];
        let event = build_backup_event(&seed, test_mints()).unwrap();
        let wrong_keys = derive_backup_keys(&[43u8; 64]).unwrap();
        assert!(parse_backup_event(&event, &wrong_keys).is_err());
    }

    #[test]
    fn nut27_derivation_is_deterministic() {
        let seed_a = [7u8; 64];
        let seed_b = [8u8; 64];
        // Same wallet seed → same words → same BIP-39 seed → same keys.
        let words_a1: Vec<String> = nut27_mnemonic(&seed_a)
            .unwrap()
            .words()
            .map(str::to_string)
            .collect();
        let words_a2: Vec<String> = nut27_mnemonic(&seed_a)
            .unwrap()
            .words()
            .map(str::to_string)
            .collect();
        assert_eq!(words_a1, words_a2);
        assert_eq!(words_a1.len(), 24);
        assert_eq!(nut27_seed(&seed_a).unwrap(), nut27_seed(&seed_a).unwrap());
        assert_eq!(
            nut27_backup_keys(&seed_a).unwrap().public_key(),
            nut27_backup_keys(&seed_a).unwrap().public_key()
        );
        // Different wallet seed → different words and keys.
        let words_b: Vec<String> = nut27_mnemonic(&seed_b)
            .unwrap()
            .words()
            .map(str::to_string)
            .collect();
        assert_ne!(words_a1, words_b);
        assert_ne!(
            nut27_backup_keys(&seed_a).unwrap().public_key(),
            nut27_backup_keys(&seed_b).unwrap().public_key()
        );
    }

    #[test]
    fn nut27_entropy_differs_from_raw_wallet_seed() {
        let seed = [42u8; 64];
        // The BIP-39 mediation must not be the identity function: entropy,
        // mnemonic seed, and the legacy direct-wallet-seed keys all differ.
        let entropy = nut27_entropy(&seed);
        assert_ne!(&entropy[..], &seed[..32]);
        assert_ne!(nut27_seed(&seed).unwrap(), seed);
        assert_ne!(
            nut27_backup_keys(&seed).unwrap().public_key(),
            derive_backup_keys(&seed).unwrap().public_key()
        );
    }

    #[test]
    fn backup_event_round_trips_under_nut27_scheme() {
        // A backup published with the current scheme decrypts with the
        // BIP-39-mediated keys (what restore tries first).
        let wallet_seed = [99u8; 64];
        let event = build_backup_event(&nut27_seed(&wallet_seed).unwrap(), test_mints()).unwrap();
        let keys = nut27_backup_keys(&wallet_seed).unwrap();
        let backup = parse_backup_event(&event, &keys).unwrap();
        assert_eq!(
            backup.mints.iter().map(|m| m.to_string()).collect::<Vec<_>>(),
            vec![
                "https://mint.example.com".to_string(),
                "https://other.example.com".to_string(),
            ]
        );
        // Legacy keys cannot read it (and vice versa) — restore must try
        // both derivations.
        let legacy_keys = derive_backup_keys(&wallet_seed).unwrap();
        assert!(parse_backup_event(&event, &legacy_keys).is_err());
    }

    #[test]
    fn parse_backup_event_rejects_wrong_kind_d_tag_author_and_tampered_sig() {
        let seed = [42u8; 64];
        let keys = derive_backup_keys(&seed).unwrap();
        let other_keys = derive_backup_keys(&[43u8; 64]).unwrap();
        let backup = MintBackup::new(test_mints());
        let plaintext = serde_json::to_string(&backup).unwrap();
        let content = nip44::encrypt(
            keys.secret_key(),
            &keys.public_key(),
            plaintext,
            nip44::Version::V2,
        )
        .unwrap();

        // 1. Wrong kind
        let wrong_kind = EventBuilder::new(Kind::TextNote, content.clone())
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .finalize(&keys)
            .unwrap();
        assert!(parse_backup_event(&wrong_kind, &keys).is_err());

        // 2. Missing d-tag
        let missing_d = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .finalize(&keys)
            .unwrap();
        assert!(parse_backup_event(&missing_d, &keys).is_err());

        // 3. Wrong d-tag
        let wrong_d = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .tag(Tag::identifier("nostr.blue/prefs"))
            .finalize(&keys)
            .unwrap();
        assert!(parse_backup_event(&wrong_d, &keys).is_err());

        // 4. Wrong author (signed by other_keys even if content is encrypted to keys)
        let wrong_author = EventBuilder::new(Kind::ApplicationSpecificData, content)
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .finalize(&other_keys)
            .unwrap();
        assert!(parse_backup_event(&wrong_author, &keys).is_err());

        // 5. Tampered signature
        let mut tampered = build_backup_event(&seed, test_mints()).unwrap();
        tampered.created_at = nostr::types::Timestamp::from(tampered.created_at.as_secs() + 1);
        assert!(parse_backup_event(&tampered, &keys).is_err());
    }

    #[test]
    fn select_newest_backup_event_ignores_unverified_and_tie_breaks_by_id() {
        let seed = [55u8; 64];
        let keys = derive_backup_keys(&seed).unwrap();
        let attacker = Keys::generate();
        let content = nip44::encrypt(
            keys.secret_key(),
            &keys.public_key(),
            serde_json::to_string(&MintBackup::new(test_mints())).unwrap(),
            nip44::Version::V2,
        )
        .unwrap();

        let valid_older = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .custom_created_at(nostr::types::Timestamp::from(1_000))
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .finalize(&keys)
            .unwrap();

        let mut tampered_newer = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .custom_created_at(nostr::types::Timestamp::from(2_000))
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .finalize(&keys)
            .unwrap();
        tampered_newer.content.push('x');

        let wrong_d_newer = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .custom_created_at(nostr::types::Timestamp::from(3_000))
            .tag(Tag::identifier("other-d"))
            .finalize(&keys)
            .unwrap();

        let wrong_author_newer = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .custom_created_at(nostr::types::Timestamp::from(4_000))
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .finalize(&attacker)
            .unwrap();

        let selected = select_newest_backup_event(
            vec![
                tampered_newer,
                wrong_d_newer,
                wrong_author_newer,
                valid_older.clone(),
            ],
            keys.public_key(),
        )
        .expect("must select valid_older");
        assert_eq!(selected.id, valid_older.id);

        // NIP-01 tie-break: same `created_at` picks lowest event `id`.
        let tie_a = EventBuilder::new(Kind::ApplicationSpecificData, content.clone())
            .custom_created_at(nostr::types::Timestamp::from(5_000))
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .tag(Tag::custom("client", ["a"]))
            .finalize(&keys)
            .unwrap();
        let tie_b = EventBuilder::new(Kind::ApplicationSpecificData, content)
            .custom_created_at(nostr::types::Timestamp::from(5_000))
            .tag(Tag::identifier(MINT_LIST_IDENTIFIER))
            .tag(Tag::custom("client", ["b"]))
            .finalize(&keys)
            .unwrap();
        let expected = tie_a.id.min(tie_b.id);
        let chosen = select_newest_backup_event(vec![tie_a, tie_b], keys.public_key()).unwrap();
        assert_eq!(chosen.id, expected);
    }

    #[test]
    fn seed_matches_unified_funding_key_fails_closed_on_unknown_or_mismatched_seed() {
        let seed_a = [1u8; 64];
        let seed_b = [2u8; 64];
        let v1 = crate::stores::onboarding::FUNDS_SCHEMA_V2.saturating_sub(1);
        let v2 = crate::stores::onboarding::FUNDS_SCHEMA_V2;

        // Schema < v2 always false.
        assert!(!seed_matches_unified_funding_key(v1, Some(&seed_a), Some(&seed_a)));
        // Unknown active or unified seed must fail closed (`false`), never `true`.
        assert!(!seed_matches_unified_funding_key(v2, None, Some(&seed_a)));
        assert!(!seed_matches_unified_funding_key(v2, Some(&seed_a), None));
        assert!(!seed_matches_unified_funding_key(v2, None, None));
        // Mismatched seeds (mixed legacy-v1 Cashu + v3 Funding Key) must be `false`.
        assert!(!seed_matches_unified_funding_key(v2, Some(&seed_a), Some(&seed_b)));
        // Matching seeds on schema >= v2 returns `true`.
        assert!(seed_matches_unified_funding_key(v2, Some(&seed_a), Some(&seed_a)));
    }
}
