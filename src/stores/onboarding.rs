//! Unified Welcome, App-Wide Terms, BIP-39 Funds Key & Legacy Wallet Migration State
//!
//! Centralizes:
//! 1. **App-wide Terms acceptance** (`app_terms_accepted` in `UserPrefsBlob` +
//!    per-account local storage), satisfying both Cashu wallet and Mostro P2P
//!    terms when `>= CURRENT_APP_TERMS_VERSION`.
//! 2. **Unified 12/24-word BIP-39 Funds Recovery Phrase** (`funds_mnemonic_{pk}`
//!    in per-account `secure_storage`, NEVER plaintext cache) deriving:
//!    - Cashu NUT-13 deterministic wallet seed (`[u8; 64]` = `mnemonic.to_seed("")`)
//!    - Cashu NIP-60/61 P2PK receiving key (`m/44'/1237'/17375'/0/0`)
//!    - Mostro P2P identity & trade keys (`m/44'/1237'/38383'/0/{i}`)
//! 3. **Archived legacy Cashu keys** (`legacy_cashu_p2pk_privkeys` and
//!    `legacy_cashu_seeds`) stored per-account in `secure_storage` and synced via
//!    NIP-44 encrypted `UserPrefsBlob`, so late-arriving NIP-61 nutzaps and
//!    pre-conversion NUT-27/NUT-13 restores keep working forever.
//! 4. **Resumable conversion checkpoint** (`ConversionStage`) and unswept legacy
//!    proof-secret ledger for zero-fee roll-on-spend carryover on fee-charging mints.
//! 5. **Curated Follow Pack registry** + silent returning-user discovery helper.

use std::collections::HashSet;
use std::time::Duration;

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform::{secure_storage, storage};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nips::nip06;
use crate::utils::zeroize_string::ZeroizeString;

/// Current unified app-wide terms version. Bump to prompt re-acceptance.
pub const CURRENT_APP_TERMS_VERSION: u32 = 1;

/// Dedicated NIP-06 account branch (`17375` = NIP-60 wallet kind) for deriving
/// the deterministic Cashu P2PK receiving key (`m/44'/1237'/17375'/0/0`).
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub const CASHU_P2PK_ACCOUNT: u32 = 17375;

/// Funds schema version:
/// - `1`: legacy (separate random Cashu seed/privkey + optional separate Mostro mnemonic)
/// - `2`: unified 12-word BIP-39 `funds_mnemonic` + seed-scoped Cashu DB
/// - `3`: unified 24-word post-quantum BIP-39 `funds_mnemonic` (Cashu + Mostro + Scruple L1/eCash)
pub const FUNDS_SCHEMA_V2: u32 = 2;
pub const FUNDS_SCHEMA_V3: u32 = 3;

const KEY_APP_TERMS_PREFIX: &str = "app_terms_accepted";
const KEY_FUNDS_MNEMONIC: &str = "funds_mnemonic";
const KEY_SCRUPLE_MNEMONIC: &str = "scruple_mnemonic";
const KEY_LEGACY_P2PK_PRIVKEYS: &str = "legacy_cashu_p2pk_privkeys";
const KEY_LEGACY_SEEDS: &str = "legacy_cashu_seeds";
const KEY_FUNDS_SCHEMA_VERSION: &str = "funds_schema_version";
const KEY_CONVERSION_STAGE: &str = "cashu_conversion_stage";
const KEY_UNSWEPT_LEGACY_SECRETS: &str = "cashu_unswept_legacy_secrets";

/// Resumable stage of a legacy-to-unified Cashu wallet conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConversionStage {
    #[default]
    None,
    /// Legacy P2PK privkey & seed archived in secure_storage + encrypted UserPrefsBlob.
    Archived,
    /// Fresh seed-scoped DB opened, proofs migrated / zero-fee mints swapped, balance verified.
    LocalMigrated,
    /// NIP-60 kind 17375, optional NIP-61 kind 10019, and NUT-27 kind 30078 republished.
    NostrUpdated,
    /// Conversion fully verified and finalized.
    Completed,
}

/// Curated starter pack category descriptor for cold-start onboarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CuratedPackCategory {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
}

/// Interest categories shown in Step 4 (Follow Packs) for instant filtering
/// across curated and live-discovered NIP-51 kind-39089 starter packs.
pub const CURATED_PACK_CATEGORIES: &[CuratedPackCategory] = &[
    CuratedPackCategory {
        id: "nostr",
        label: "Nostr & Open Source",
        description: "Protocol builders, client authors, and open-source contributors.",
        keywords: &["nostr", "dev", "developer", "open source", "rust", "protocol", "code"],
    },
    CuratedPackCategory {
        id: "bitcoin",
        label: "Bitcoin & Lightning",
        description: "Bitcoiners, Lightning builders, Cashu & P2P sovereignty educators.",
        keywords: &["bitcoin", "btc", "lightning", "cashu", "ecash", "sat", "freedom"],
    },
    CuratedPackCategory {
        id: "news",
        label: "News & Journalism",
        description: "Independent reporters, writers, and long-form commentators.",
        keywords: &["news", "journal", "media", "writing", "article", "press"],
    },
    CuratedPackCategory {
        id: "art",
        label: "Art & Photography",
        description: "Photographers, illustrators, designers, and visual creators.",
        keywords: &["art", "photo", "design", "visual", "creative", "film"],
    },
    CuratedPackCategory {
        id: "music",
        label: "Music & Podcasts",
        description: "Value-for-value musicians, podcasters, and audio creators.",
        keywords: &["music", "podcast", "audio", "radio", "v4v", "song"],
    },
    CuratedPackCategory {
        id: "privacy",
        label: "Privacy & Security",
        description: "Cryptography researchers, self-hosters, and privacy advocates.",
        keywords: &["privacy", "security", "tor", "crypto", "linux", "selfhost"],
    },
    CuratedPackCategory {
        id: "gaming",
        label: "Gaming & Builders",
        description: "Nostr game developers, arcade players, chess clubs, and napplet makers.",
        keywords: &["game", "games", "gaming", "gamestr", "chess", "arcade", "nsite", "napplet"],
    },
    CuratedPackCategory {
        id: "faith",
        label: "Faith & Scripture",
        description: "Scripture readers, theologians, Christian & Quranic study communities.",
        keywords: &["faith", "bible", "christian", "christ", "jesus", "church", "quran", "islam", "scripture", "prayer"],
    },
];

/// Curated hardwired starter pack `naddr1...` coordinates fetched in one batch
/// alongside live kind-39089 discovery. Empty or unavailable coordinates gracefully
/// fall back to live relay discovery so onboarding never blocks.
pub const CURATED_STARTER_PACK_NADDRS: &[&str] = &[];

// ── Global reactive signals (all registered in `stores/account_reset.rs`) ──

/// Accepted unified app-wide terms version (`Some(v)` when accepted).
pub static APP_TERMS_ACCEPTED: GlobalSignal<Option<u32>> = Signal::global(|| None);

/// Whether a unified BIP-39 Funds Recovery Phrase is stored for the active account.
pub static FUNDS_KEY_READY: GlobalSignal<bool> = Signal::global(|| false);

/// Active account's funds schema version (`1` = legacy, `2` = unified BIP-39).
pub static FUNDS_SCHEMA_VERSION: GlobalSignal<u32> = Signal::global(|| 1);

/// Current resumable conversion stage for legacy-wallet migration.
pub static CONVERSION_STAGE: GlobalSignal<ConversionStage> =
    Signal::global(ConversionStage::default);

/// Opens the compact on-demand Funds Key setup modal (e.g., when an external-signer
/// account visits `/cashuwallet` before setting up its 12-word Funds Phrase).
pub static FUNDS_KEY_MODAL_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// Proof secrets carried over from a legacy Cashu seed on fee-charging mints
/// (zero-fee roll-on-spend). Automatically pruned as proofs are spent or swept.
pub static UNSWEPT_LEGACY_SECRETS: GlobalSignal<HashSet<String>> =
    Signal::global(HashSet::new);

/// Dismisses the non-blocking legacy-wallet upgrade banner for the current session.
pub static UPGRADE_BANNER_DISMISSED: GlobalSignal<bool> = Signal::global(|| false);

// ── Account scoping helpers ────────────────────────────────────────────────

fn active_pubkey_scope() -> Option<String> {
    dioxus_core::Runtime::try_current()?;
    auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok().or(Some(pk)))
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
}

fn scoped_key(base: &str, pubkey_hex: Option<&str>) -> String {
    match pubkey_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pk) => format!("{base}_{}", pk.to_ascii_lowercase()),
        None => base.to_string(),
    }
}

pub fn app_terms_storage_key(pubkey_hex: Option<&str>) -> String {
    match pubkey_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pk) => format!("{KEY_APP_TERMS_PREFIX}/{}", pk.to_ascii_lowercase()),
        None => format!("{KEY_APP_TERMS_PREFIX}/guest"),
    }
}

// ── App-Wide Terms API ─────────────────────────────────────────────────────

/// Returns `true` if the active account (or pre-auth guest session) has accepted
/// the current unified app-wide Terms of Use.
pub fn has_accepted_app_terms() -> bool {
    if APP_TERMS_ACCEPTED
        .peek()
        .is_some_and(|v| v >= CURRENT_APP_TERMS_VERSION)
    {
        return true;
    }
    let pk = active_pubkey_scope();
    storage::get::<u32>(&app_terms_storage_key(pk.as_deref()))
        .ok()
        .is_some_and(|v| v >= CURRENT_APP_TERMS_VERSION)
}

/// Record app-wide terms acceptance locally (and propagate to Cashu + P2P
/// signals so the user is never prompted twice).
pub fn accept_app_terms_local(pubkey_hex: Option<&str>) {
    let pk = pubkey_hex
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(active_pubkey_scope);
    *APP_TERMS_ACCEPTED.write() = Some(CURRENT_APP_TERMS_VERSION);
    let _ = storage::set(&app_terms_storage_key(pk.as_deref()), &CURRENT_APP_TERMS_VERSION);
    if pk.is_some() {
        let _ = storage::set(
            &app_terms_storage_key(None),
            &CURRENT_APP_TERMS_VERSION,
        );
    }
    #[cfg(feature = "cashu")]
    {
        *crate::stores::cashu::TERMS_ACCEPTED.write() = Some(true);
        if let Some(ref pk_str) = pk {
            let _ = storage::set(&format!("cashu_terms_accepted/{pk_str}"), &true);
        }
    }
    #[cfg(feature = "mostro")]
    {
        *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.write() = Some(true);
        *crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED.write() =
            Some(crate::stores::mostro::nip78::P2P_TERMS_VERSION);
    }
}

/// Record app-wide terms acceptance locally and immediately publish the
/// encrypted unified `UserPrefsBlob` when authenticated.
pub async fn accept_app_terms_and_sync() -> Result<(), String> {
    let pk = active_pubkey_scope();
    accept_app_terms_local(pk.as_deref());
    if auth_store::is_authenticated()
        && let Err(e) = crate::stores::user_prefs::sidecar::publish_main_now().await {
            log::warn!("accept_app_terms_and_sync: main blob publish deferred ({e})");
        }
    Ok(())
}

/// Hydrate per-account onboarding signals from local & secure storage on login
/// or account switch (synchronous, zero network).
pub fn init_for_active_account() {
    let pk = active_pubkey_scope();
    let Some(ref pk_hex) = pk else {
        reset();
        return;
    };

    // Carry forward guest pre-auth acceptance into the newly signed-in account.
    let account_terms = storage::get::<u32>(&app_terms_storage_key(Some(pk_hex))).ok();
    let guest_terms = storage::get::<u32>(&app_terms_storage_key(None)).ok();
    if let Some(v) = account_terms.or(guest_terms) {
        if v >= CURRENT_APP_TERMS_VERSION {
            accept_app_terms_local(Some(pk_hex));
        } else {
            *APP_TERMS_ACCEPTED.write() = Some(v);
        }
    }

    let loaded_funds = load_funds_mnemonic();
    let has_funds = loaded_funds.is_some();
    *FUNDS_KEY_READY.write() = has_funds;

    let inferred_schema = match loaded_funds.as_deref() {
        Some(m) if is_24_word_phrase(m) => FUNDS_SCHEMA_V3,
        Some(_) => FUNDS_SCHEMA_V2,
        None => 1,
    };
    let schema = storage::get::<u32>(&scoped_key(KEY_FUNDS_SCHEMA_VERSION, Some(pk_hex)))
        .ok()
        .map(|s| s.max(inferred_schema))
        .unwrap_or(inferred_schema);
    *FUNDS_SCHEMA_VERSION.write() = schema;

    let stage = storage::get::<ConversionStage>(&scoped_key(KEY_CONVERSION_STAGE, Some(pk_hex)))
        .ok()
        .unwrap_or(ConversionStage::None);
    *CONVERSION_STAGE.write() = stage;

    let unswept = storage::get::<Vec<String>>(&scoped_key(KEY_UNSWEPT_LEGACY_SECRETS, Some(pk_hex)))
        .ok()
        .unwrap_or_default()
        .into_iter()
        .collect::<HashSet<String>>();
    *UNSWEPT_LEGACY_SECRETS.write() = unswept;
    *UPGRADE_BANNER_DISMISSED.write() = false;
}

/// Clear only in-memory onboarding signals on logout or account switch.
/// Per-account secrets in `secure_storage` remain intact for returning offline logins.
pub fn reset() {
    *APP_TERMS_ACCEPTED.write() = None;
    *FUNDS_KEY_READY.write() = false;
    *FUNDS_SCHEMA_VERSION.write() = 1;
    *CONVERSION_STAGE.write() = ConversionStage::None;
    *FUNDS_KEY_MODAL_OPEN.write() = false;
    UNSWEPT_LEGACY_SECRETS.write().clear();
    *UPGRADE_BANNER_DISMISSED.write() = false;
}

/// Permanently purge an account's funds-key & conversion storage (called when
/// deleting an account from the local multi-account roster).
pub fn purge_account_funds_storage(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let _ = secure_storage::delete_secret(&scoped_key(KEY_FUNDS_MNEMONIC, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_SCRUPLE_MNEMONIC, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_P2PK_PRIVKEYS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_SEEDS, Some(&pk)));
    let _ = storage::delete(&app_terms_storage_key(Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_FUNDS_SCHEMA_VERSION, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_CONVERSION_STAGE, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_UNSWEPT_LEGACY_SECRETS, Some(&pk)));
}

// ── Unified BIP-39 Funds Key Derivation & Secure Storage ───────────────────

/// Generate a fresh 24-word post-quantum BIP-39 Funds Recovery Phrase (256-bit entropy).
pub fn generate_funds_mnemonic() -> Result<ZeroizeString, String> {
    let phrase = nip06::generate_mnemonic_24()?;
    Ok(ZeroizeString(phrase))
}

/// Returns `true` when `words` has exactly 24 whitespace-separated words.
pub fn is_24_word_phrase(words: &str) -> bool {
    words.split_whitespace().count() == 24
}

/// Return the word count (`12` or `24`) of the stored unified Funds Recovery Phrase, if any.
pub fn funds_mnemonic_word_count() -> Option<usize> {
    load_funds_mnemonic().map(|m| m.split_whitespace().count())
}

/// Target schema version (`FUNDS_SCHEMA_V3` for 24-word phrases, `FUNDS_SCHEMA_V2` for 12-word).
pub fn schema_version_for_phrase(words: &str) -> u32 {
    if is_24_word_phrase(words) {
        FUNDS_SCHEMA_V3
    } else {
        FUNDS_SCHEMA_V2
    }
}

/// Persist an optional standalone 24-word Scruple mnemonic when a user keeps a
/// legacy 12-word unified Funds Recovery Phrase rather than upgrading it.
#[allow(dead_code)]
pub fn store_standalone_scruple_mnemonic(words: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(words)?;
    if !is_24_word_phrase(&valid) {
        return Err("Scruple wallets require a 24-word post-quantum BIP-39 phrase".to_string());
    }
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    secure_storage::set_secret(&scoped_key(KEY_SCRUPLE_MNEMONIC, Some(&pk)), &valid)
        .map_err(|e| format!("Failed to persist standalone Scruple recovery phrase: {e}"))?;
    Ok(())
}

/// Load the optional standalone 24-word Scruple mnemonic for the active account.
#[allow(dead_code)]
pub fn load_standalone_scruple_mnemonic() -> Option<ZeroizeString> {
    let pk = active_pubkey_scope()?;
    secure_storage::get_secret(&scoped_key(KEY_SCRUPLE_MNEMONIC, Some(&pk)))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(ZeroizeString)
}

/// Validate and normalize a 12- or 24-word BIP-39 phrase (verifying checksum).
pub fn validate_funds_mnemonic(words: &str) -> Result<ZeroizeString, String> {
    let normalized = words
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let count = normalized.split_whitespace().count();
    if count != 12 && count != 24 {
        return Err(format!("Expected 12 or 24 recovery words, got {count}"));
    }
    let parsed = bip39::Mnemonic::parse_normalized(&normalized)
        .map_err(|e| format!("Invalid BIP-39 recovery phrase: {e}"))?;
    Ok(ZeroizeString(parsed.to_string()))
}

/// Derive the standard Cashu NUT-13 64-byte wallet seed from a BIP-39 phrase:
/// `mnemonic.to_seed("")` — directly compatible with CDK and external NUT-13 wallets.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn derive_cashu_nut13_seed(mnemonic: &str) -> Result<[u8; 64], String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    let parsed = bip39::Mnemonic::parse_normalized(&valid)
        .map_err(|e| format!("Invalid BIP-39 mnemonic: {e}"))?;
    Ok(parsed.to_seed(""))
}

/// Derive the deterministic Cashu NIP-60/61 P2PK private key hex from the
/// unified BIP-39 phrase (`m/44'/1237'/17375'/0/0`).
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn derive_cashu_p2pk_privkey_hex(mnemonic: &str) -> Result<String, String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    let keys = nip06::derive_at(&valid, None, CASHU_P2PK_ACCOUNT, 0, 0)?;
    Ok(keys.secret_key().to_secret_hex())
}

/// Compute the 8-character lowercase hex fingerprint of a 64-byte Cashu seed
/// (`SHA256(seed)[..4]`) for seed-scoped local Cashu database naming.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn seed_fingerprint_8hex(seed: &[u8; 64]) -> String {
    let digest = Sha256::digest(seed);
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Persist the unified BIP-39 Funds Recovery Phrase in per-account
/// `secure_storage` (NEVER plaintext `localStorage`/`settings.json`).
///
/// Preserves any existing Mostro P2P identity by default when upgrading from a
/// prior phrase; for brand-new accounts without a Mostro mnemonic yet, hydrates
/// Mostro from the same phrase so Cashu, Mostro, and Scruple share one 24-word backup.
pub fn store_funds_mnemonic(words: &str) -> Result<(), String> {
    store_funds_mnemonic_with_options(words, false)
}

/// Persist the unified BIP-39 Funds Recovery Phrase with explicit Mostro rotation control.
///
/// - When `rotate_mostro` is `false` (default): if a previous `funds_mnemonic`
///   existed and Mostro had no dedicated `mostro_mnemonic_{pk}` yet, snapshots
///   the previous phrase into `mostro_mnemonic_{pk}` before writing the new
///   phrase so active P2P trades, bonds, and daemon reputation are never orphaned.
/// - When `rotate_mostro` is `true`: rotates Mostro's dedicated mnemonic to the
///   new phrase (`mostro::keys::import_mnemonic`), resetting the trade index to 1
///   (callers must guard against active trades / unclaimed bonds before enabling).
#[cfg_attr(not(feature = "mostro"), allow(unused_variables))]
pub fn store_funds_mnemonic_with_options(words: &str, rotate_mostro: bool) -> Result<(), String> {
    let valid = validate_funds_mnemonic(words)?;
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    #[cfg(feature = "mostro")]
    let previous_funds = load_funds_mnemonic();

    // Preserve any existing Mostro identity derived from an older funds_mnemonic
    // before replacing `funds_mnemonic_{pk}` (audit §1.4).
    #[cfg(feature = "mostro")]
    if !rotate_mostro
        && let Some(ref prev) = previous_funds
        && **prev != *valid
        && !crate::stores::mostro::keys::has_dedicated_mostro_mnemonic()
        && let Err(e) = crate::stores::mostro::keys::restore_mnemonic(prev)
    {
        log::warn!("store_funds_mnemonic: failed to preserve prior Mostro identity: {e}");
    }

    secure_storage::set_secret(&scoped_key(KEY_FUNDS_MNEMONIC, Some(&pk)), &valid)
        .map_err(|e| format!("Failed to persist funds recovery phrase: {e}"))?;
    *FUNDS_KEY_READY.write() = true;

    #[cfg(feature = "mostro")]
    {
        if rotate_mostro {
            if let Err(e) = crate::stores::mostro::keys::import_mnemonic(&valid) {
                log::warn!("store_funds_mnemonic: failed to rotate Mostro keys: {e}");
            }
        } else if previous_funds.is_none()
            && !crate::stores::mostro::keys::has_dedicated_mostro_mnemonic()
            && let Err(e) = crate::stores::mostro::keys::restore_mnemonic(&valid)
        {
            log::warn!("store_funds_mnemonic: failed to seed Mostro keys: {e}");
        }
    }
    Ok(())
}

/// Load the unified BIP-39 Funds Recovery Phrase for the active account from
/// `secure_storage`, preserving backend errors so NIP-78 saves never overwrite
/// remote recovery phrases with `None` during transient keystore/vault faults.
pub fn try_load_funds_mnemonic() -> Result<Option<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(None);
    };
    match secure_storage::lookup_secret(&scoped_key(KEY_FUNDS_MNEMONIC, Some(&pk))) {
        secure_storage::SecretLookup::Found(s) => {
            let trimmed = s.trim().to_string();
            Ok((!trimmed.is_empty()).then_some(ZeroizeString(trimmed)))
        }
        secure_storage::SecretLookup::NotFound => Ok(None),
        secure_storage::SecretLookup::Error(e) => {
            Err(format!("Failed reading funds mnemonic from secure storage: {e}"))
        }
    }
}

/// Load the unified BIP-39 Funds Recovery Phrase for the active account from
/// `secure_storage`.
pub fn load_funds_mnemonic() -> Option<ZeroizeString> {
    try_load_funds_mnemonic().ok().flatten()
}

/// Update and persist the active account's funds schema version.
pub fn set_funds_schema_version(version: u32) {
    *FUNDS_SCHEMA_VERSION.write() = version;
    if let Some(pk) = active_pubkey_scope() {
        let _ = storage::set(&scoped_key(KEY_FUNDS_SCHEMA_VERSION, Some(&pk)), &version);
    }
}

/// Update and persist the active account's resumable conversion stage.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn set_conversion_stage(stage: ConversionStage) {
    *CONVERSION_STAGE.write() = stage;
    if let Some(pk) = active_pubkey_scope() {
        let _ = storage::set(&scoped_key(KEY_CONVERSION_STAGE, Some(&pk)), &stage);
    }
}

// ── Legacy Cashu Key Archival (P2PK privkeys + NUT-13/NUT-27 seeds) ────────

/// Archive a legacy Cashu P2PK private key hex and/or 64-byte seed hex into
/// per-account `secure_storage` (deduplicated, append-only).
pub fn archive_legacy_cashu_keys(
    p2pk_privkey_hex: Option<&str>,
    seed_hex: Option<&str>,
) -> Result<(), String> {
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    if let Some(privkey) = p2pk_privkey_hex.map(str::trim).filter(|s| !s.is_empty()) {
        let key = scoped_key(KEY_LEGACY_P2PK_PRIVKEYS, Some(&pk));
        let mut list: Vec<String> = secure_storage::get_secret(&key)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let lower = privkey.to_ascii_lowercase();
        if !list.iter().any(|existing| existing.eq_ignore_ascii_case(&lower)) {
            list.push(lower);
            let json = serde_json::to_string(&list)
                .map_err(|e| format!("Failed to serialize legacy P2PK keys: {e}"))?;
            secure_storage::set_secret(&key, &json)
                .map_err(|e| format!("Failed to archive legacy P2PK key: {e}"))?;
        }
    }
    if let Some(seed) = seed_hex.map(str::trim).filter(|s| !s.is_empty()) {
        let key = scoped_key(KEY_LEGACY_SEEDS, Some(&pk));
        let mut list: Vec<String> = secure_storage::get_secret(&key)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let lower = seed.to_ascii_lowercase();
        if !list.iter().any(|existing| existing.eq_ignore_ascii_case(&lower)) {
            list.push(lower);
            let json = serde_json::to_string(&list)
                .map_err(|e| format!("Failed to serialize legacy seeds: {e}"))?;
            secure_storage::set_secret(&key, &json)
                .map_err(|e| format!("Failed to archive legacy seed: {e}"))?;
        }
    }
    Ok(())
}

/// Load archived legacy Cashu P2PK private keys (hex) for the active account,
/// failing closed on secure storage backend errors.
pub fn try_load_legacy_cashu_p2pk_privkeys() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_P2PK_PRIVKEYS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Cashu P2PK keys: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => {
            Err(format!("Failed reading legacy Cashu P2PK keys from secure storage: {e}"))
        }
    }
}

/// Load archived legacy Cashu P2PK private keys (hex) for the active account.
pub fn load_legacy_cashu_p2pk_privkeys() -> Vec<ZeroizeString> {
    try_load_legacy_cashu_p2pk_privkeys().unwrap_or_default()
}

/// Load archived legacy Cashu 64-byte seeds as hex strings, failing closed on
/// secure storage backend errors.
pub fn try_load_legacy_cashu_seeds_hex() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_SEEDS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Cashu seeds: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| s.len() == 128 && s.chars().all(|c| c.is_ascii_hexdigit()))
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => {
            Err(format!("Failed reading legacy Cashu seeds from secure storage: {e}"))
        }
    }
}

/// Load archived legacy Cashu 64-byte seeds as hex strings (for NIP-44 `UserPrefsBlob`).
pub fn load_legacy_cashu_seeds_hex() -> Vec<ZeroizeString> {
    try_load_legacy_cashu_seeds_hex().unwrap_or_default()
}

/// Load archived legacy Cashu 64-byte seeds decoded as `[u8; 64]`.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn load_legacy_cashu_seeds() -> Vec<[u8; 64]> {
    load_legacy_cashu_seeds_hex()
        .into_iter()
        .filter_map(|hex_str| {
            let bytes = hex::decode(&hex_str.0).ok()?;
            bytes.try_into().ok()
        })
        .collect()
}

// ── Unswept Legacy Proofs Ledger (Zero-Fee Roll-on-Spend Tracking) ─────────

/// Persist a set of proof secrets carried over from a legacy seed on fee-charging
/// mints (so Wallet Health can show remaining legacy balance and offer sweep).
pub fn set_unswept_legacy_secrets(secrets: HashSet<String>) {
    let list: Vec<String> = secrets.iter().cloned().collect();
    *UNSWEPT_LEGACY_SECRETS.write() = secrets;
    if let Some(pk) = active_pubkey_scope() {
        let _ = storage::set(&scoped_key(KEY_UNSWEPT_LEGACY_SECRETS, Some(&pk)), &list);
    }
}

/// Remove secrets that have been spent or swept from the unswept legacy ledger.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub fn prune_unswept_legacy_secrets(live_secrets: &HashSet<String>) {
    let changed = {
        let cur = UNSWEPT_LEGACY_SECRETS.peek();
        cur.iter().any(|s| !live_secrets.contains(s))
    };
    if changed {
        let retained: HashSet<String> = UNSWEPT_LEGACY_SECRETS
            .peek()
            .iter()
            .filter(|s| live_secrets.contains(*s))
            .cloned()
            .collect();
        set_unswept_legacy_secrets(retained);
    }
}

// ── Step 2: Silent Returning-User Discovery ────────────────────────────────

/// Summary of what already exists on relays for the signed-in account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnboardingDiscovery {
    pub has_profile: bool,
    pub has_funds_key: bool,
    pub has_legacy_mostro_mnemonic: bool,
    pub has_cashu_wallet_event: bool,
    pub follow_count: usize,
    pub has_nip65_relays: bool,
    pub has_dm_relays: bool,
    pub has_blossom_servers: bool,
}

impl OnboardingDiscovery {
    /// True when the returning user already has follows AND (when built-in
    /// wallet features are enabled) either a unified Funds Key or an existing
    /// Cashu/Mostro wallet (so Steps 3 & 4 can skip).
    pub fn is_fully_set_up(&self) -> bool {
        #[cfg(any(feature = "cashu", feature = "mostro"))]
        {
            self.follow_count > 0
                && (self.has_funds_key
                    || self.has_cashu_wallet_event
                    || self.has_legacy_mostro_mnemonic)
        }
        #[cfg(not(any(feature = "cashu", feature = "mostro")))]
        {
            self.follow_count > 0
        }
    }

    /// True if any core Nostr network list or profile is missing for this account.
    pub fn has_missing_network_health(&self) -> bool {
        !self.has_profile
            || !self.has_nip65_relays
            || !self.has_dm_relays
            || !self.has_blossom_servers
            || self.follow_count == 0
    }
}

/// Step 2 silent discovery: waits boundedly for NIP-65 relays and checks
/// `UserPrefsBlob`, `kind 3`, `kind 17375`, `kind 10002`, `kind 10050`, `kind 10063`
/// without overwriting any remote state.
pub async fn discover_returning_user_state() -> OnboardingDiscovery {
    let mut result = OnboardingDiscovery::default();
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return result;
    };
    let Ok(pk) = nostr::key::PublicKey::parse(&pubkey_str) else {
        return result;
    };

    // Bounded wait for user's NIP-65 relays to apply before querying their lists.
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(2),
        "onboarding::discover_returning_user_state",
    )
    .await;

    // Wait briefly for UserPrefsBlob if it's currently loading.
    let mut waited = 0u32;
    while waited < 1500
        && crate::stores::user_prefs::USER_PREFS_STATE.peek().is_loading()
    {
        crate::platform::timer::sleep_ms(100).await;
        waited += 100;
    }

    init_for_active_account();
    result.has_funds_key = *FUNDS_KEY_READY.peek() || load_funds_mnemonic().is_some();
    #[cfg(feature = "mostro")]
    {
        result.has_legacy_mostro_mnemonic =
            crate::stores::mostro::keys::has_dedicated_mostro_mnemonic();
    }

    // Check kind 0 / 10002 / 10050 / 10063 already hydrated by bootstrap.
    // Note: `BLOSSOM_SERVERS` always defaults to `[DEFAULT_SERVER]` locally, so
    // check `BLOSSOM_SERVERS_REMOTE_FOUND` rather than `!BLOSSOM_SERVERS.is_empty()`.
    result.has_profile = crate::stores::profiles::get_cached_profile(&pk.to_hex()).is_some();
    result.has_nip65_relays = crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .is_some_and(|m| !m.relays.is_empty());
    result.has_dm_relays = !crate::stores::relay::nip65::get_dm_relays_10050_only().is_empty();
    result.has_blossom_servers = *crate::stores::blossom_store::BLOSSOM_SERVERS_REMOTE_FOUND.peek();

    // Single fast batched query for kind 0 (profile), kind 3 (follows),
    // kind 10063 (Blossom servers), and kind 17375 (Cashu wallet) without
    // overwriting any remote state.
    if let Some(client) = nostr_client::get_client() {
        let blossom_kind = nostr::event::Kind::Custom(
            crate::stores::blossom_store::KIND_USER_BLOSSOM_SERVERS,
        );
        let combined_filter = nostr_sdk::prelude::Filter::new()
            .author(pk)
            .kinds([
                nostr::event::Kind::Metadata,
                nostr::event::Kind::ContactList,
                blossom_kind,
                nostr::event::Kind::from(17375),
            ])
            .limit(12);
        if let Ok(events) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![combined_filter]),
            nostr_client::FetchProfile::Fast,
        )
        .await
        {
            if events.iter().any(|e| e.kind == nostr::event::Kind::Metadata) {
                result.has_profile = true;
            }
            if let Some(latest_contacts) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::ContactList)
                .max_by_key(|e| e.created_at)
            {
                result.follow_count = latest_contacts.tags.public_keys().count();
            }
            if let Some(latest_blossom) = events
                .iter()
                .filter(|e| e.kind == blossom_kind)
                .max_by_key(|e| e.created_at)
            {
                let parsed = crate::stores::blossom_store::parse_server_tags(&latest_blossom.tags);
                if !parsed.is_empty() {
                    result.has_blossom_servers = true;
                }
            }
            result.has_cashu_wallet_event = events
                .iter()
                .any(|e| e.kind == nostr::event::Kind::from(17375));
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn unified_derivation_tree_is_deterministic_and_domain_separated() {
        let seed_a = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        let seed_b = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        assert_eq!(seed_a, seed_b);

        let p2pk_a = derive_cashu_p2pk_privkey_hex(TEST_MNEMONIC).unwrap();
        let p2pk_b = derive_cashu_p2pk_privkey_hex(TEST_MNEMONIC).unwrap();
        assert_eq!(p2pk_a, p2pk_b);
        assert_eq!(p2pk_a.len(), 64);

        // Mostro identity key (m/44'/1237'/38383'/0/0) must differ from Cashu P2PK key (m/44'/1237'/17375'/0/0).
        #[cfg(feature = "mostro")]
        let mostro_account = crate::stores::mostro::keys::MOSTRO_ACCOUNT;
        #[cfg(not(feature = "mostro"))]
        let mostro_account: u32 = 38383;
        let mostro_id = nip06::derive_at(TEST_MNEMONIC, None, mostro_account, 0, 0).unwrap();
        assert_ne!(p2pk_a, mostro_id.secret_key().to_secret_hex());
    }

    #[test]
    fn validate_mnemonic_rejects_bad_checksum_and_length() {
        assert!(validate_funds_mnemonic("not a valid phrase").is_err());
        assert!(validate_funds_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon"
        )
        .is_err());
        assert!(validate_funds_mnemonic(TEST_MNEMONIC).is_ok());
    }

    #[test]
    fn seed_fingerprint_is_8_lowercase_hex_chars() {
        let seed = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        let fp = seed_fingerprint_8hex(&seed);
        assert_eq!(fp.len(), 8);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(fp, seed_fingerprint_8hex(&seed));
    }

    #[test]
    fn generate_funds_mnemonic_defaults_to_24_words_post_quantum() {
        let generated = generate_funds_mnemonic().unwrap();
        assert!(is_24_word_phrase(&generated));
        assert_eq!(schema_version_for_phrase(&generated), FUNDS_SCHEMA_V3);
        assert!(validate_funds_mnemonic(&generated).is_ok());
        assert_eq!(schema_version_for_phrase(TEST_MNEMONIC), FUNDS_SCHEMA_V2);
    }

    #[test]
    fn conversion_stage_round_trips_json() {
        for stage in [
            ConversionStage::None,
            ConversionStage::Archived,
            ConversionStage::LocalMigrated,
            ConversionStage::NostrUpdated,
            ConversionStage::Completed,
        ] {
            let json = serde_json::to_string(&stage).unwrap();
            let decoded: ConversionStage = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, stage);
        }
    }
}
