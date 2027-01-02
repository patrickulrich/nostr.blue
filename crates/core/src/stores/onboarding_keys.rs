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

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform::{secure_storage, storage};
use crate::stores::auth_store;
use crate::utils::zeroize_string::ZeroizeString;
use nostrblue_protocol::wallet_keys;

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
const KEY_SCRUPLE_IMPORTED_SUBSEED_PREFIX: &str = "scruple_imported_subseed";
const KEY_SPARK_MNEMONIC: &str = "spark_standalone_mnemonic";
/// Local `platform::storage` prefix storing non-secret imported SIP-0003 compartment metadata.
pub const SCRUPLE_IMPORTED_COMPARTMENTS_STORAGE_PREFIX: &str =
    "nostr_blue_scruple_imported_compartments_";
const KEY_LEGACY_P2PK_PRIVKEYS: &str = "legacy_cashu_p2pk_privkeys";
const KEY_LEGACY_SEEDS: &str = "legacy_cashu_seeds";
const KEY_LEGACY_BCH_MNEMONICS: &str = "legacy_bch_mnemonics";
const KEY_LEGACY_BTC_MNEMONICS: &str = "legacy_btc_mnemonics";
const KEY_LEGACY_SPARK_MNEMONICS: &str = "legacy_spark_mnemonics";
const KEY_LEGACY_SCRUPLE_MNEMONICS: &str = "legacy_scruple_mnemonics";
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
        id: "bch",
        label: "Bitcoin Cash",
        description: "Bitcoin Cash builders, peer-to-peer electronic cash communities, and CashTokens creators.",
        keywords: &["bch", "bitcoincash", "bitcoin cash", "cashaddr", "cashtokens"],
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
    dioxus::core::Runtime::try_current()?;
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
///
/// Always scoped strictly to the specified/active pubkey when authenticated —
/// never mirrored into the `guest` key so one account's acceptance cannot leak
/// into another account on the same device (`D7`).
pub fn accept_app_terms_local(pubkey_hex: Option<&str>) {
    let pk = pubkey_hex
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(active_pubkey_scope);
    *APP_TERMS_ACCEPTED.write() = Some(CURRENT_APP_TERMS_VERSION);
    let _ = storage::set(&app_terms_storage_key(pk.as_deref()), &CURRENT_APP_TERMS_VERSION);
    crate::lifecycle::run_app_terms_accepted_hooks(pk.as_deref());
}

/// Record app-wide terms acceptance locally and immediately publish the
/// encrypted unified `UserPrefsBlob` when authenticated.
pub async fn accept_app_terms_and_sync() -> Result<(), String> {
    let pk = active_pubkey_scope();
    accept_app_terms_local(pk.as_deref());
    if auth_store::is_authenticated()
        && let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await
    {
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

    // Hydrate strictly per-account terms acceptance (never inherit `guest`
    // terms across accounts on the same device — `D7`).
    let account_terms = storage::get::<u32>(&app_terms_storage_key(Some(pk_hex))).ok();
    if let Some(v) = account_terms {
        if v >= CURRENT_APP_TERMS_VERSION {
            accept_app_terms_local(Some(pk_hex));
        } else {
            *APP_TERMS_ACCEPTED.write() = Some(v);
        }
    } else {
        *APP_TERMS_ACCEPTED.write() = None;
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
    let _ = secure_storage::delete_secret(&scoped_key(KEY_SPARK_MNEMONIC, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_P2PK_PRIVKEYS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_SEEDS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_BCH_MNEMONICS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_BTC_MNEMONICS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_SPARK_MNEMONICS, Some(&pk)));
    let _ = secure_storage::delete_secret(&scoped_key(KEY_LEGACY_SCRUPLE_MNEMONICS, Some(&pk)));
    // Delete every imported SIP-0003 `xslsubA...` token from secure_storage by reading the
    // non-secret imported-compartment manifest FIRST. Intentionally leave manifest deletion to
    // `scruple::purge_account_blobs` -> `clear_scruple_auxiliary_storage_keys` so the sync-before-
    // async purge ordering in `lifecycle_wiring.rs` never drops secret IDs before cleanup.
    let manifest_key = format!("{SCRUPLE_IMPORTED_COMPARTMENTS_STORAGE_PREFIX}{pk}");
    if let Ok(metas) =
        storage::get::<Vec<nostrblue_protocol::scruple_types::ScrupleCompartmentMeta>>(
            &manifest_key,
        )
    {
        for meta in metas {
            if let nostrblue_protocol::scruple_types::ScrupleCompartmentRef::Imported {
                compartment_id,
                ..
            } = meta.target
            {
                delete_imported_scruple_subseed(&pk, &compartment_id);
            }
        }
    }
    let _ = storage::delete(&app_terms_storage_key(Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_FUNDS_SCHEMA_VERSION, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_CONVERSION_STAGE, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_UNSWEPT_LEGACY_SECRETS, Some(&pk)));
}

// ── Unified BIP-39 Funds Key Derivation & Secure Storage ───────────────────

/// Generate a fresh 24-word post-quantum BIP-39 Funds Recovery Phrase (256-bit entropy).
pub fn generate_funds_mnemonic() -> Result<ZeroizeString, String> {
    let phrase = wallet_keys::generate_funding_mnemonic_24()?;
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
    if let Some(prev) = try_load_standalone_scruple_mnemonic()?
        && *prev != *valid
        && is_24_word_phrase(&prev)
    {
        archive_legacy_scruple_mnemonic(&prev)?;
    }
    secure_storage::set_secret(&scoped_key(KEY_SCRUPLE_MNEMONIC, Some(&pk)), &valid)
        .map_err(|e| format!("Failed to persist standalone Scruple recovery phrase: {e}"))?;
    Ok(())
}

/// Load the optional standalone 24-word Scruple mnemonic for the active account,
/// failing closed on secure storage backend errors.
#[allow(dead_code)]
pub fn try_load_standalone_scruple_mnemonic() -> Result<Option<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(None);
    };
    match secure_storage::lookup_secret(&scoped_key(KEY_SCRUPLE_MNEMONIC, Some(&pk))) {
        secure_storage::SecretLookup::Found(s) => {
            let trimmed = s.trim().to_string();
            Ok((!trimmed.is_empty()).then_some(ZeroizeString(trimmed)))
        }
        secure_storage::SecretLookup::NotFound => Ok(None),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading standalone Scruple mnemonic from secure storage: {e}"
        )),
    }
}

/// Load the optional standalone 24-word Scruple mnemonic for the active account.
#[allow(dead_code)]
pub fn load_standalone_scruple_mnemonic() -> Option<ZeroizeString> {
    try_load_standalone_scruple_mnemonic().ok().flatten()
}

fn scruple_imported_subseed_secret_key(pubkey_hex: &str, compartment_id: &str) -> String {
    format!(
        "{KEY_SCRUPLE_IMPORTED_SUBSEED_PREFIX}_{}_{}",
        pubkey_hex.trim().to_ascii_lowercase(),
        compartment_id.trim().to_ascii_lowercase()
    )
}

/// Persist a validated SIP-0003 `xslsubA...` imported sub-seed token in per-account
/// `platform::secure_storage` (NEVER in plaintext `localStorage`/`settings.json`).
#[allow(dead_code)]
pub fn store_imported_scruple_subseed(
    pubkey_hex: &str,
    compartment_id: &str,
    token: &str,
) -> Result<(), String> {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return Err("Account pubkey is required to store imported sub-seed".to_string());
    }
    let cid = compartment_id.trim().to_ascii_lowercase();
    if cid.is_empty()
        || cid.len() > 64
        || !cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid imported sub-seed compartment ID".to_string());
    }
    nostrblue_protocol::scruple_types::inspect_sub_seed_token_offline(token)
        .map_err(|e| format!("Invalid SIP-0003 sub-seed token: {e}"))?;
    secure_storage::set_secret(&scruple_imported_subseed_secret_key(&pk, &cid), token)
        .map_err(|e| format!("Failed to persist imported sub-seed token in secure storage: {e}"))
}

/// Load an imported SIP-0003 `xslsubA...` sub-seed token from `platform::secure_storage`
/// without trimming (preserving exact SIP-0003 §3.4 strictness).
#[allow(dead_code)]
pub fn load_imported_scruple_subseed(
    pubkey_hex: &str,
    compartment_id: &str,
) -> Result<Option<ZeroizeString>, String> {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    let cid = compartment_id.trim().to_ascii_lowercase();
    if pk.is_empty() || cid.is_empty() {
        return Ok(None);
    }
    match secure_storage::lookup_secret(&scruple_imported_subseed_secret_key(&pk, &cid)) {
        secure_storage::SecretLookup::Found(s) => Ok((!s.is_empty()).then_some(ZeroizeString(s))),
        secure_storage::SecretLookup::NotFound => Ok(None),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading imported Scruple sub-seed from secure storage: {e}"
        )),
    }
}

/// Delete one imported SIP-0003 `xslsubA...` sub-seed token from `platform::secure_storage`.
#[allow(dead_code)]
pub fn delete_imported_scruple_subseed(pubkey_hex: &str, compartment_id: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    let cid = compartment_id.trim().to_ascii_lowercase();
    if pk.is_empty() || cid.is_empty() {
        return;
    }
    let _ = secure_storage::delete_secret(&scruple_imported_subseed_secret_key(&pk, &cid));
}

/// Delete a list of imported SIP-0003 `xslsubA...` sub-seed tokens from `platform::secure_storage`.
#[allow(dead_code)]
pub fn purge_all_imported_scruple_subseeds(pubkey_hex: &str, compartment_ids: &[String]) {
    for cid in compartment_ids {
        delete_imported_scruple_subseed(pubkey_hex, cid);
    }
}

/// Validate and normalize a 12- or 24-word BIP-39 phrase (verifying checksum).
/// Tolerant BIP-39 mnemonic normalizer (`P1-6`):
/// - Explicitly blocks accidental `nsec1...` Nostr private key pastes
/// - Strips commas, semicolons, newlines, and numbered-list prefixes (`"1."`, `"2)"`, `"3.able"`)
/// - Lowercases and normalizes whitespace before BIP-39 checksum validation
pub fn normalize_bip39_mnemonic_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.to_ascii_lowercase().contains("nsec1") {
        return Err(
            "That looks like a Nostr private key (nsec1...), not a 12- or 24-word BIP-39 recovery phrase. Do not paste your nsec here."
                .to_string(),
        );
    }
    let replaced = trimmed.replace([',', ';'], " ");
    let mut words: Vec<String> = Vec::new();
    for tok in replaced.split_whitespace() {
        let mut s = tok.trim_start_matches('#');
        let digits_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let after_digits = &s[digits_len..];
            if after_digits.is_empty()
                || after_digits.chars().all(|c| matches!(c, '.' | ')' | ':' | '-'))
            {
                // Standalone list number token like "1.", "2)", "03:"
                continue;
            }
            if after_digits.starts_with(['.', ')', ':', '-']) {
                s = after_digits.trim_start_matches(['.', ')', ':', '-']);
            }
        }
        let cleaned = s.trim_matches(|c: char| !c.is_ascii_alphabetic());
        if !cleaned.is_empty() {
            words.push(cleaned.to_ascii_lowercase());
        }
    }
    Ok(words.join(" "))
}

pub fn validate_funds_mnemonic(words: &str) -> Result<ZeroizeString, String> {
    let normalized = normalize_bip39_mnemonic_input(words)?;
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
    let keys = wallet_keys::derive_nostr_hd_key(&valid, None, CASHU_P2PK_ACCOUNT, 0, 0)?;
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
    let previous_funds = try_load_funds_mnemonic()?;

    // Atomically archive any prior phrase's derived keys BEFORE replacing `funds_mnemonic_{pk}`
    // so upgrades (V2 -> V3) and cross-device V3 collisions never orphan Cashu, Scruple, or
    // Mostro funds (`D3`). Fail closed on any archival error.
    if let Some(ref prev) = previous_funds
        && **prev != *valid
    {
        let old_seed_hex = derive_cashu_nut13_seed(prev).map(|seed| {
            let mut s = ZeroizeString(seed.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let _ = &mut s;
            s
        })?;
        let old_p2pk = ZeroizeString(derive_cashu_p2pk_privkey_hex(prev)?);
        archive_legacy_cashu_keys(Some(&old_p2pk), Some(&old_seed_hex))?;
        // Preserve any prior Funding Key phrase so a 12-word -> 24-word upgrade
        // (or cross-device V3 collision) never orphans Bitcoin Cash BIP-44 or Spark funds.
        archive_legacy_bch_mnemonic(prev)?;
        archive_legacy_btc_mnemonic(prev)?;
        archive_legacy_spark_mnemonic(prev)?;

        // Always archive any superseded 24-word Scruple phrase in the append-only
        // legacy Scruple ledger AND preserve it into the standalone Scruple slot if empty
        // so upgrades or cross-device V3 collisions never orphan Scruple keys (`P0-13`).
        if is_24_word_phrase(prev) {
            archive_legacy_scruple_mnemonic(prev)?;
            if try_load_standalone_scruple_mnemonic()?.is_none() {
                store_standalone_scruple_mnemonic(prev)?;
            }
        }

        // Preserve any existing Mostro identity derived from an older funds_mnemonic
        // before replacing `funds_mnemonic_{pk}` (`C6a`). Works both when the Mostro
        // split chunk is loaded AND when the user upgrades their Funding Key in
        // `/wallet` before visiting `/mostro`.
        #[cfg(feature = "mostro")]
        if !rotate_mostro {
            if let Some(port) = crate::lifecycle::mostro_key_sync_port() {
                if !port.has_dedicated_mostro_mnemonic() {
                    port.restore_mnemonic(prev).map_err(|e| {
                        format!("Refusing to replace funds phrase: failed to preserve prior Mostro identity: {e}")
                    })?;
                }
            } else {
                preserve_mostro_mnemonic_pre_chunk(&pk, prev)?;
            }
        }
    }

    secure_storage::set_secret(&scoped_key(KEY_FUNDS_MNEMONIC, Some(&pk)), &valid)
        .map_err(|e| format!("Failed to persist funds recovery phrase: {e}"))?;
    *FUNDS_KEY_READY.write() = true;

    #[cfg(feature = "mostro")]
    if let Some(port) = crate::lifecycle::mostro_key_sync_port() {
        if rotate_mostro {
            if let Err(e) = port.import_mnemonic(&valid) {
                log::warn!("store_funds_mnemonic: failed to rotate Mostro keys: {e}");
            }
        } else if previous_funds.is_none()
            && !port.has_dedicated_mostro_mnemonic()
            && let Err(e) = port.restore_mnemonic(&valid)
        {
            log::warn!("store_funds_mnemonic: failed to seed Mostro keys: {e}");
        }
    } else if rotate_mostro {
        rotate_mostro_mnemonic_pre_chunk(&pk, &valid)?;
    }
    Ok(())
}

/// Fail-closed pre-chunk archival of the previous `funds_mnemonic` into the
/// dedicated `mostro_mnemonic_{pk}` slot whenever the Mostro split chunk hasn't
/// registered `MostroKeySyncPort` yet.
#[cfg(feature = "mostro")]
pub(crate) fn preserve_mostro_mnemonic_pre_chunk(pk: &str, prev: &str) -> Result<(), String> {
    let scoped_mostro = scoped_key("mostro_mnemonic", Some(pk));
    match secure_storage::lookup_secret(&scoped_mostro) {
        secure_storage::SecretLookup::Found(existing) if !existing.trim().is_empty() => {
            return Ok(());
        }
        secure_storage::SecretLookup::Found(_) | secure_storage::SecretLookup::NotFound => {}
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to replace funds phrase: failed to inspect existing Mostro identity: {e}"
            ));
        }
    }
    if storage::get::<String>(&scoped_mostro)
        .ok()
        .is_some_and(|m| !m.trim().is_empty())
    {
        return Ok(());
    }
    match secure_storage::lookup_secret("mostro_mnemonic") {
        secure_storage::SecretLookup::Found(existing) if !existing.trim().is_empty() => {
            return Ok(());
        }
        secure_storage::SecretLookup::Found(_) | secure_storage::SecretLookup::NotFound => {}
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to replace funds phrase: failed to inspect legacy Mostro identity: {e}"
            ));
        }
    }
    if storage::get::<String>("mostro_mnemonic")
        .ok()
        .is_some_and(|m| !m.trim().is_empty())
    {
        return Ok(());
    }
    secure_storage::set_secret(&scoped_mostro, prev).map_err(|e| {
        format!("Refusing to replace funds phrase: failed to preserve prior Mostro identity: {e}")
    })
}

/// Pre-chunk Mostro identity rotation when the user explicitly opted to rotate
/// Mostro alongside a Funding Key replacement before mounting the Mostro chunk.
#[cfg(feature = "mostro")]
fn rotate_mostro_mnemonic_pre_chunk(pk: &str, valid: &str) -> Result<(), String> {
    let scoped_mostro = scoped_key("mostro_mnemonic", Some(pk));
    let scoped_idx = scoped_key("mostro_trade_index", Some(pk));
    secure_storage::set_secret(&scoped_mostro, valid)
        .map_err(|e| format!("Failed to rotate Mostro mnemonic: {e}"))?;
    storage::set(&scoped_idx, &1u32)
        .map_err(|e| format!("Failed to reset Mostro trade index: {e}"))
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
        let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
            secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Cashu P2PK keys: {e}"))?,
            secure_storage::SecretLookup::NotFound => Vec::new(),
            secure_storage::SecretLookup::Error(e) => {
                return Err(format!(
                    "Refusing to overwrite legacy Cashu P2PK archive on storage error: {e}"
                ));
            }
        };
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
        let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
            secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Cashu seeds: {e}"))?,
            secure_storage::SecretLookup::NotFound => Vec::new(),
            secure_storage::SecretLookup::Error(e) => {
                return Err(format!(
                    "Refusing to overwrite legacy Cashu seed archive on storage error: {e}"
                ));
            }
        };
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

/// Archive a superseded Funding Key BIP-39 phrase in per-account `secure_storage`
/// (deduplicated, append-only) so 12w -> 24w upgrades never orphan BCH BIP-44 funds.
pub fn archive_legacy_bch_mnemonic(mnemonic: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    let key = scoped_key(KEY_LEGACY_BCH_MNEMONICS, Some(&pk));
    let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
            .map_err(|e| format!("Corrupt archived legacy BCH mnemonics: {e}"))?,
        secure_storage::SecretLookup::NotFound => Vec::new(),
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to overwrite legacy BCH mnemonic archive on storage error: {e}"
            ));
        }
    };
    if !list.iter().any(|existing| existing == &*valid) {
        list.push(valid.0.clone());
        let json = serde_json::to_string(&list)
            .map_err(|e| format!("Failed to serialize archived BCH phrases: {e}"))?;
        secure_storage::set_secret(&key, &json)
            .map_err(|e| format!("Failed to archive legacy BCH phrase: {e}"))?;
    }
    Ok(())
}

/// Load archived superseded Funding Key phrases for BCH recovery, failing closed on storage error.
pub fn try_load_legacy_bch_mnemonics() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_BCH_MNEMONICS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy BCH mnemonics: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => {
            Err(format!("Failed reading legacy BCH mnemonics from secure storage: {e}"))
        }
    }
}

/// Load archived superseded Funding Key phrases for BCH sweeping.
pub fn load_legacy_bch_mnemonics() -> Vec<ZeroizeString> {
    try_load_legacy_bch_mnemonics().unwrap_or_default()
}

/// Persist an optional user-imported standalone 12- or 24-word BIP-39 Spark mnemonic
/// ("Import Your Own Key") in per-account `secure_storage`.
pub fn store_standalone_spark_mnemonic(words: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(words)?;
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    secure_storage::set_secret(&scoped_key(KEY_SPARK_MNEMONIC, Some(&pk)), &valid)
        .map_err(|e| format!("Failed to persist standalone Spark recovery phrase: {e}"))?;
    Ok(())
}

/// Load the optional standalone Spark mnemonic, failing closed on storage backend errors.
pub fn try_load_standalone_spark_mnemonic() -> Result<Option<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(None);
    };
    match secure_storage::lookup_secret(&scoped_key(KEY_SPARK_MNEMONIC, Some(&pk))) {
        secure_storage::SecretLookup::Found(s) => {
            let trimmed = s.trim().to_string();
            Ok((!trimmed.is_empty()).then_some(ZeroizeString(trimmed)))
        }
        secure_storage::SecretLookup::NotFound => Ok(None),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading standalone Spark mnemonic from secure storage: {e}"
        )),
    }
}

/// Load the optional standalone Spark mnemonic for the active account.
#[cfg_attr(not(feature = "spark"), allow(dead_code))]
pub fn load_standalone_spark_mnemonic() -> Option<ZeroizeString> {
    try_load_standalone_spark_mnemonic().ok().flatten()
}

/// Delete the standalone imported Spark mnemonic for the active account.
#[cfg_attr(not(feature = "spark"), allow(dead_code))]
pub fn delete_standalone_spark_mnemonic() -> Result<(), String> {
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    let _ = secure_storage::delete_secret(&scoped_key(KEY_SPARK_MNEMONIC, Some(&pk)));
    Ok(())
}

/// Archive a superseded Funding Key BIP-39 phrase in per-account `secure_storage`
/// (deduplicated, append-only) so 12w -> 24w upgrades never orphan Spark balances.
pub fn archive_legacy_spark_mnemonic(mnemonic: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    let key = scoped_key(KEY_LEGACY_SPARK_MNEMONICS, Some(&pk));
    let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
            .map_err(|e| format!("Corrupt archived legacy Spark mnemonics: {e}"))?,
        secure_storage::SecretLookup::NotFound => Vec::new(),
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to overwrite legacy Spark mnemonic archive on storage error: {e}"
            ));
        }
    };
    if !list.iter().any(|existing| existing == &*valid) {
        list.push(valid.0.clone());
        let json = serde_json::to_string(&list)
            .map_err(|e| format!("Failed to serialize archived Spark phrases: {e}"))?;
        secure_storage::set_secret(&key, &json)
            .map_err(|e| format!("Failed to archive legacy Spark phrase: {e}"))?;
    }
    Ok(())
}

/// Load archived superseded Funding Key phrases for Spark recovery, failing closed on storage error.
pub fn try_load_legacy_spark_mnemonics() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_SPARK_MNEMONICS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Spark mnemonics: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading legacy Spark mnemonics from secure storage: {e}"
        )),
    }
}

/// Load archived superseded Funding Key phrases for Spark sweeping.
pub fn load_legacy_spark_mnemonics() -> Vec<ZeroizeString> {
    try_load_legacy_spark_mnemonics().unwrap_or_default()
}

/// Archive a superseded Funding Key BIP-39 phrase in per-account `secure_storage`
/// (deduplicated, append-only) so 12w -> 24w upgrades never orphan Bitcoin L1 BIP-84 balances.
pub fn archive_legacy_btc_mnemonic(mnemonic: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    let key = scoped_key(KEY_LEGACY_BTC_MNEMONICS, Some(&pk));
    let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
            .map_err(|e| format!("Corrupt archived legacy BTC mnemonics: {e}"))?,
        secure_storage::SecretLookup::NotFound => Vec::new(),
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to overwrite legacy BTC mnemonic archive on storage error: {e}"
            ));
        }
    };
    if !list.iter().any(|existing| existing == &*valid) {
        list.push(valid.0.clone());
        let json = serde_json::to_string(&list)
            .map_err(|e| format!("Failed to serialize archived BTC phrases: {e}"))?;
        secure_storage::set_secret(&key, &json)
            .map_err(|e| format!("Failed to archive legacy BTC phrase: {e}"))?;
    }
    Ok(())
}

/// Load archived superseded Funding Key phrases for Bitcoin L1 recovery, failing closed on storage error.
pub fn try_load_legacy_btc_mnemonics() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_BTC_MNEMONICS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy BTC mnemonics: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading legacy BTC mnemonics from secure storage: {e}"
        )),
    }
}

/// Load archived superseded Funding Key phrases for Bitcoin L1 sweeping.
pub fn load_legacy_btc_mnemonics() -> Vec<ZeroizeString> {
    try_load_legacy_btc_mnemonics().unwrap_or_default()
}

/// Archive a superseded 24-word Scruple BIP-39 phrase in per-account `secure_storage`
/// (deduplicated, append-only) so standalone replacement or cross-device V3 collisions
/// never orphan Scruple funds (`P0-13`).
pub fn archive_legacy_scruple_mnemonic(mnemonic: &str) -> Result<(), String> {
    let valid = validate_funds_mnemonic(mnemonic)?;
    if !is_24_word_phrase(&valid) {
        return Err("Scruple legacy archive requires a 24-word BIP-39 phrase".to_string());
    }
    let pk = active_pubkey_scope().ok_or("Not authenticated")?;
    let key = scoped_key(KEY_LEGACY_SCRUPLE_MNEMONICS, Some(&pk));
    let mut list: Vec<String> = match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => serde_json::from_str(&json)
            .map_err(|e| format!("Corrupt archived legacy Scruple mnemonics: {e}"))?,
        secure_storage::SecretLookup::NotFound => Vec::new(),
        secure_storage::SecretLookup::Error(e) => {
            return Err(format!(
                "Refusing to overwrite legacy Scruple mnemonic archive on storage error: {e}"
            ));
        }
    };
    if !list.iter().any(|existing| existing == &*valid) {
        list.push(valid.0.clone());
        let json = serde_json::to_string(&list)
            .map_err(|e| format!("Failed to serialize archived Scruple phrases: {e}"))?;
        secure_storage::set_secret(&key, &json)
            .map_err(|e| format!("Failed to archive legacy Scruple phrase: {e}"))?;
    }
    Ok(())
}

/// Load archived superseded 24-word Scruple phrases for recovery, failing closed on storage error.
pub fn try_load_legacy_scruple_mnemonics() -> Result<Vec<ZeroizeString>, String> {
    let Some(pk) = active_pubkey_scope() else {
        return Ok(Vec::new());
    };
    let key = scoped_key(KEY_LEGACY_SCRUPLE_MNEMONICS, Some(&pk));
    match secure_storage::lookup_secret(&key) {
        secure_storage::SecretLookup::Found(json) => {
            let parsed: Vec<String> = serde_json::from_str(&json)
                .map_err(|e| format!("Corrupt archived legacy Scruple mnemonics: {e}"))?;
            Ok(parsed
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(ZeroizeString)
                .collect())
        }
        secure_storage::SecretLookup::NotFound => Ok(Vec::new()),
        secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading legacy Scruple mnemonics from secure storage: {e}"
        )),
    }
}

/// Load archived superseded 24-word Scruple phrases for recovery display/export.
pub fn load_legacy_scruple_mnemonics() -> Vec<ZeroizeString> {
    try_load_legacy_scruple_mnemonics().unwrap_or_default()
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

/// Verification status of a remote replaceable list or profile during
/// returning-user onboarding discovery (`D7`).
///
/// Only `ConfirmedAbsent` permits publishing default lists — `Unknown` and
/// `FetchFailed` fail closed so a timeout or relay outage can never overwrite
/// an existing returning user's remote `kind:0`/`10002`/`10050`/`10063`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscoveryStatus {
    #[default]
    Unknown,
    Present,
    ConfirmedAbsent,
    FetchFailed,
}

impl DiscoveryStatus {
    pub fn is_confirmed_absent(self) -> bool {
        matches!(self, Self::ConfirmedAbsent)
    }
}

/// Summary of what already exists on relays for the signed-in account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnboardingDiscovery {
    pub has_profile: bool,
    pub has_funds_key: bool,
    pub has_legacy_mostro_mnemonic: bool,
    pub has_cashu_wallet_event: bool,
    pub has_scruple_tip_config: bool,
    pub has_bch_address: bool,
    pub discovered_bch_address: Option<String>,
    pub has_legacy_bch_wallet_event: bool,
    pub follow_count: usize,
    pub has_nip65_relays: bool,
    pub has_dm_relays: bool,
    pub has_blossom_servers: bool,
    pub marmot_enabled: bool,
    pub has_local_marmot_vault: bool,
    pub has_marmot_key_packages: bool,
    pub marmot_has_pq_kp: bool,
    pub profile_status: DiscoveryStatus,
    pub nip65_relays_status: DiscoveryStatus,
    pub dm_relays_status: DiscoveryStatus,
    pub blossom_servers_status: DiscoveryStatus,
    pub contacts_status: DiscoveryStatus,
    pub prefs_status: DiscoveryStatus,
    pub funds_key_status: DiscoveryStatus,
    pub marmot_kp_status: DiscoveryStatus,
}

impl OnboardingDiscovery {
    /// Discovery snapshot for a brand-new keypair generated in Step 1: all
    /// remote replaceable lists and encrypted backups are genuinely absent by construction.
    pub fn for_new_signup() -> Self {
        Self {
            profile_status: DiscoveryStatus::ConfirmedAbsent,
            nip65_relays_status: DiscoveryStatus::ConfirmedAbsent,
            dm_relays_status: DiscoveryStatus::ConfirmedAbsent,
            blossom_servers_status: DiscoveryStatus::ConfirmedAbsent,
            contacts_status: DiscoveryStatus::ConfirmedAbsent,
            prefs_status: DiscoveryStatus::ConfirmedAbsent,
            funds_key_status: DiscoveryStatus::ConfirmedAbsent,
            marmot_kp_status: DiscoveryStatus::ConfirmedAbsent,
            ..Self::default()
        }
    }

    /// True when the returning user already has an existing built-in wallet or
    /// synced/local Funding Key.
    pub fn has_existing_funds_or_wallet(&self) -> bool {
        self.has_funds_key
            || self.has_cashu_wallet_event
            || self.has_scruple_tip_config
            || self.has_bch_address
            || self.has_legacy_bch_wallet_event
            || self.has_legacy_mostro_mnemonic
    }

    /// Missing prerequisites required to run Marmot MLS cleanly.
    /// Always empty when `self.marmot_enabled` is false so opted-out users
    /// never see unsolicited Marmot warnings.
    pub fn marmot_prerequisites_missing(&self) -> Vec<&'static str> {
        if !self.marmot_enabled {
            return Vec::new();
        }
        let mut missing = Vec::new();
        if self.nip65_relays_status.is_confirmed_absent() {
            missing.push("NIP-65 relays (kind 10002)");
        }
        if self.dm_relays_status.is_confirmed_absent() {
            missing.push("DM / Welcome inbox relays (kind 10050)");
        }
        if self.blossom_servers_status.is_confirmed_absent() {
            missing.push("Blossom media servers (kind 10063)");
        }
        if !self.has_local_marmot_vault || self.marmot_kp_status.is_confirmed_absent() {
            missing.push("Device KeyPackages (kind 30443)");
        }
        missing
    }

    /// True when the returning user already has follows AND (when built-in
    /// wallet features are enabled) either an existing Funding Key/wallet or an
    /// unverified backup check (fail-closed: never push a duplicate generator).
    pub fn is_fully_set_up(&self) -> bool {
        #[cfg(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        ))]
        {
            self.follow_count > 0 && !self.funds_key_status.is_confirmed_absent()
        }
        #[cfg(not(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        )))]
        {
            self.follow_count > 0
        }
    }

    /// True only when at least one core Nostr network list or profile was
    /// authoritatively confirmed absent (never triggers on timeout/fetch failure),
    /// or when Marmot is opted in and missing a required prerequisite.
    pub fn has_missing_network_health(&self) -> bool {
        self.profile_status.is_confirmed_absent()
            || self.nip65_relays_status.is_confirmed_absent()
            || self.dm_relays_status.is_confirmed_absent()
            || self.blossom_servers_status.is_confirmed_absent()
            || self.contacts_status.is_confirmed_absent()
            || !self.marmot_prerequisites_missing().is_empty()
    }
}

/// Classify `funds_key_status` fail-closed from local/remote wallet presence,
/// `UserPrefsBlob` settlement, and relay fetch outcome.
pub fn classify_funds_key_status(
    has_existing: bool,
    prefs_status: DiscoveryStatus,
    relay_fetch_ok: bool,
    user_relays_applied: bool,
) -> DiscoveryStatus {
    if has_existing {
        return DiscoveryStatus::Present;
    }
    let prefs_settled = matches!(
        prefs_status,
        DiscoveryStatus::Present | DiscoveryStatus::ConfirmedAbsent
    );
    if prefs_settled && relay_fetch_ok && user_relays_applied {
        DiscoveryStatus::ConfirmedAbsent
    } else {
        DiscoveryStatus::FetchFailed
    }
}
