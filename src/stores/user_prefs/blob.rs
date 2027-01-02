//! [`UserPrefsBlob`] — unified user preferences encrypted to self via the
//! main signer (async NIP-44).

use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::social::reactions_store::PreferredReaction;
use crate::stores::ui::create_menu_store::CreateMenuPreferencesData;
use crate::stores::ui::settings_store::AppSettings;
use crate::stores::ui::sidebar_store::{
    FastPassPreferencesData, SidebarItem, SidebarPreferencesData,
};
use crate::stores::user_prefs::apply::BlobSource;
use crate::stores::user_prefs::encrypt;
use crate::stores::user_prefs::save::{Queue, SaveQueue};
use crate::stores::user_prefs::{BlobSlot, BoxFuture, PrefsBlob, MAIN_SLOT, SIDEBAR_SCHEMA_VERSION};
use crate::utils::zeroize_string::ZeroizeString;

/// Wire-compatible AI credentials payload. Stored as raw JSON in
/// `UserPrefsBlob` and bridged to `nostrblue_ai_chat` via
/// `nostrblue_core::lifecycle` JSON preferences adapters so `main.wasm` never
/// statically links `nostrblue-ai-chat` while cross-device saves preserve
/// credentials seamlessly.
pub type AiCredentialsField = serde_json::Value;

/// Wire-compatible weather preferences payload (non-GPS saved cities + unit
/// settings). Stored as raw JSON in `UserPrefsBlob` and bridged to
/// `nostrblue_weather` via `nostrblue_core::lifecycle` JSON preferences
/// adapters so `main.wasm` never statically links `nostrblue-weather` while
/// cross-device saves still preserve weather preferences seamlessly.
pub type WeatherPrefsField = serde_json::Value;

/// Wire-compatible `/code` vertical preferences (git display name, default branch,
/// tab size, line wrap, notification toggles), bridged via `lifecycle` JSON adapter.
pub type CodePrefsField = serde_json::Value;

/// Wire-compatible NIP-29 Groups preferences payload, bridged via `lifecycle` JSON adapter.
pub type GroupsPrefsField = serde_json::Value;

/// Wire-compatible Scruple wallet preferences payload. Full builds deserialize
/// directly into `ScruplePrefsData`; builds without `feature = "scruple"` (such as
/// Google Play Store) preserve the raw JSON so saving prefs never erases settings
/// authored on a full build.
#[cfg(feature = "scruple")]
pub type ScruplePrefsField = crate::stores::scruple::ScruplePrefsData;
#[cfg(not(feature = "scruple"))]
pub type ScruplePrefsField = serde_json::Value;

/// Wire-compatible Bitcoin Cash wallet preferences payload (preserved across builds without `bch`).
#[cfg(feature = "bch")]
pub type BchPrefsField = crate::stores::bch::BchPrefsData;
#[cfg(not(feature = "bch"))]
pub type BchPrefsField = serde_json::Value;

/// Wire-compatible Spark Lightning wallet preferences payload (preserved across builds without `spark`).
#[cfg(feature = "spark")]
pub type SparkPrefsField = crate::stores::spark::SparkPrefsData;
#[cfg(not(feature = "spark"))]
pub type SparkPrefsField = serde_json::Value;

/// Wire-compatible encrypted shopper checkout presets payload, bridged via `lifecycle` JSON adapter.
pub type ShopperPresetsField = serde_json::Value;

/// Carries forward preference fields belonging to verticals disabled at compile
/// time (`mostro` / wallets) so saving `UserPrefsBlob` from a lean build never
/// erases data authored on a full build. Cleared on logout.
#[derive(Default)]
struct PreservedDisabledFields {
    /// Cashu wallet terms acceptance preserved when `feature = "cashu"` is disabled (e.g. Play Store).
    #[cfg(not(feature = "cashu"))]
    cashu_terms_accepted: Option<u32>,
    p2p_terms_accepted: Option<u32>,
    mostro_mnemonic: Option<ZeroizeString>,
    /// Scruple wallet preferences & terms preserved when `feature = "scruple"` is disabled (e.g. Play Store).
    #[cfg(not(feature = "scruple"))]
    scruple_prefs: Option<serde_json::Value>,
    #[cfg(not(feature = "scruple"))]
    scruple_terms_accepted: Option<u32>,
    /// Bitcoin Cash wallet preferences & terms preserved when `feature = "bch"` is disabled (e.g. Play Store).
    #[cfg(not(feature = "bch"))]
    bch_prefs: Option<serde_json::Value>,
    #[cfg(not(feature = "bch"))]
    bch_terms_accepted: Option<u32>,
    /// Spark Lightning wallet preferences & terms preserved when `feature = "spark"` is disabled (e.g. Play Store).
    #[cfg(not(feature = "spark"))]
    spark_prefs: Option<serde_json::Value>,
    #[cfg(not(feature = "spark"))]
    spark_terms_accepted: Option<u32>,
    /// Sidebar items compiled out in lean / Play Store builds (e.g. `Wallet`
    /// without `cashu`, `Mostro` without `mostro`) retained so saving from a
    /// lean build never erases slots authored on a full build.
    disabled_sidebar_items: Vec<SidebarItem>,
}

static PRESERVED_DISABLED_FIELDS: LazyLock<Mutex<PreservedDisabledFields>> =
    LazyLock::new(|| Mutex::new(PreservedDisabledFields::default()));

/// Clear carry-forward fields retained for compile-time-disabled or deferred verticals.
pub fn clear_preserved_disabled_fields() {
    *PRESERVED_DISABLED_FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = PreservedDisabledFields::default();
    nostrblue_core::lifecycle::clear_pending_vertical_prefs();
}

/// Read any `p2p_terms_accepted` version preserved before the lazy `mostro`
/// split chunk mounted, so `MostroRuntimePort` can replay it immediately on init.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn preserved_p2p_terms_accepted() -> Option<u32> {
    PRESERVED_DISABLED_FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .p2p_terms_accepted
}

/// Read any synced Mostro mnemonic preserved before the lazy `mostro` split
/// chunk mounted, so cross-device recovery can restore it BEFORE decrypting
/// `MostroPrefsBlob`.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn preserved_mostro_mnemonic() -> Option<String> {
    PRESERVED_DISABLED_FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mostro_mnemonic
        .as_ref()
        .map(|z| z.to_string())
}

/// Unified user preference blob.
///
/// Serialized to JSON, encrypted via NIP-44 to self using the main signer,
/// and published as kind 30078 with d-tag `nostr.blue/prefs`.
///
/// ## Forward compatibility
///
/// Every field uses `#[serde(default)]` so blobs written by older versions
/// (missing new fields) deserialize correctly with defaults for the missing
/// fields. The `version` field tracks structural changes.
///
/// ## Migration
///
/// During Phase 1 (dual-read), this blob is assembled from legacy d-tags
/// when `nostr.blue/prefs` is not found on relays. See [`super::encrypt`]
/// for the encrypt/decrypt helpers.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct UserPrefsBlob {
    /// Schema version. Bumped on breaking changes; old versions trigger
    /// per-field serde defaults and a re-save in the new format.
    #[serde(default = "default_version")]
    pub version: u32,

    /// App-level settings (theme, blossom servers, sync toggles, etc.).
    #[serde(default)]
    pub settings: AppSettings,

    /// Sidebar layout preferences (item order + page size).
    #[serde(default)]
    pub sidebar: SidebarPreferencesData,

    /// Customizable Fast Pass quick-access shelf (6 or 8 buttons shown below
    /// Search and above Media & Live in the All-Apps directory & drawer).
    #[serde(default)]
    pub fast_pass: FastPassPreferencesData,

    /// Global `+` create launcher preferences (6 primary arc slots, curated
    /// `More` sub-menu, and context-aware keystone toggle).
    #[serde(default)]
    pub create_menu: CreateMenuPreferencesData,

    /// Preferred quick-reaction emojis.
    #[serde(default)]
    pub reactions: Vec<PreferredReaction>,

    /// AI provider credentials + custom provider config. Encrypted at the
    /// blob level (not separately) since the entire blob is NIP-44 encrypted.
    #[serde(default)]
    pub ai_credentials: AiCredentialsField,

    /// Notification "checked at" timestamp (unix seconds). Monotonic —
    /// `max(remote, local)` merge on apply.
    #[serde(default)]
    pub notifications_checked_at: u64,

    /// App-wide terms acceptance version (`Some(v)` if accepted).
    /// When `>= CURRENT_APP_TERMS_VERSION`, satisfies both Cashu and Mostro P2P terms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_terms_accepted: Option<u32>,

    /// Cashu wallet terms acceptance version (`Some(v)` if accepted).
    #[serde(default)]
    pub cashu_terms_accepted: Option<u32>,

    /// Mostro P2P terms acceptance version (`Some(v)` if accepted).
    #[serde(default)]
    pub p2p_terms_accepted: Option<u32>,

    /// Scruple wallet experimental risk terms acceptance version (`Some(v)` if accepted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_terms_accepted: Option<u32>,

    /// Bitcoin Cash wallet terms acceptance version (`Some(v)` if accepted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bch_terms_accepted: Option<u32>,

    /// Spark Lightning wallet terms acceptance version (`Some(v)` if accepted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spark_terms_accepted: Option<u32>,

    /// Unified 24-word (or legacy 12-word) BIP-39 Funds Recovery Phrase (deriving
    /// Cashu NUT-13 seed, Cashu P2PK key, Mostro trade keys, Scruple On-Chain L1,
    /// and Scruple eCash). Encrypted at the blob level via NIP-44 to self;
    /// ALWAYS stripped by `sanitized_for_local_cache()` and zeroized on drop (`D12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funds_mnemonic: Option<ZeroizeString>,

    /// Archived legacy Cashu P2PK private keys (hex) retained after wallet
    /// conversion so late-arriving NIP-61 nutzaps locked to previous pubkeys
    /// redeem transparently. Stripped from plaintext cache and zeroized on drop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_cashu_p2pk_privkeys: Vec<ZeroizeString>,

    /// Archived legacy Cashu 64-byte wallet seeds (hex) retained after wallet
    /// conversion for fallback NUT-27/NUT-13 recovery. Stripped from plaintext cache
    /// and zeroized on drop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_cashu_seeds: Vec<ZeroizeString>,

    /// Superseded BIP-39 Funding Key phrases archived before 12w -> 24w upgrades so
    /// Bitcoin Cash BIP-44 funds can always be swept. Stripped from plaintext cache & zeroized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_bch_mnemonics: Vec<ZeroizeString>,

    /// Superseded BIP-39 Funding Key phrases archived before 12w -> 24w upgrades so
    /// Bitcoin L1 BIP-84 SegWit funds can always be swept. Stripped from plaintext cache & zeroized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_btc_mnemonics: Vec<ZeroizeString>,

    /// Optional user-imported standalone 12- or 24-word BIP-39 Spark mnemonic ("Import Your Own Key").
    /// Encrypted at the blob level via NIP-44 to self; stripped from plaintext cache & zeroized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standalone_spark_mnemonic: Option<ZeroizeString>,

    /// Superseded BIP-39 Funding Key phrases archived before 12w -> 24w upgrades so
    /// Spark balances can always be swept. Stripped from plaintext cache & zeroized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_spark_mnemonics: Vec<ZeroizeString>,

    /// Superseded 24-word Scruple BIP-39 phrases archived on standalone replacement or
    /// cross-device V3 Funding Key collisions so Scruple funds are never orphaned (`P0-13`).
    /// Encrypted at the blob level via NIP-44 to self; stripped from plaintext cache & zeroized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_scruple_mnemonics: Vec<ZeroizeString>,

    /// Funds schema version (`1` = legacy, `2` = unified BIP-39 + seed-scoped DB).
    #[serde(default = "default_funds_schema_version")]
    pub funds_schema_version: u32,

    /// The Mostro BIP-39 mnemonic, backed up here so the Mostro identity
    /// survives a localStorage wipe and syncs across devices. Encrypted at
    /// the blob level via the **main signer** (NIP-44 to self) — NOT the
    /// Mostro identity key (which is derived from this mnemonic, so
    /// encrypting the mnemonic with it would be circular). Restored by
    /// [`PrefsBlob::apply`] when localStorage lacks it. Zeroized on drop (`D12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mostro_mnemonic: Option<ZeroizeString>,

    /// Saved weather cities (excluding device-local GPS) and unit preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<WeatherPrefsField>,

    /// Code vertical preferences (git identity, default branch, viewer & notification prefs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_prefs: Option<CodePrefsField>,

    /// NIP-29 Groups preferences (muted groups + By-Relay vs Flat view mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups_prefs: Option<GroupsPrefsField>,

    /// Personal weekly fitness goals (encrypted via NIP-44 to self).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fitness_goals: Option<nostrblue_protocol::fitness_insights::FitnessGoals>,

    /// Blossom upload optimization, BUD-05 trusted processor, local cache, and
    /// `/blossom` gallery preferences (encrypted via NIP-44 to self).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blossom_prefs: Option<crate::stores::media::blossom_store::BlossomPrefsData>,

    /// NIP-5A / NIP-5D pinned sites & napplets, per-site capability grants,
    /// and offline blob cache settings (encrypted via NIP-44 to self).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsite_prefs: Option<crate::stores::nsite::NsitePrefsData>,

    /// DM preferences (250-room-capped monotonic `last_read`, pinned/muted/archived
    /// rooms, accepted message requests, and media auto-decrypt setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_prefs: Option<crate::stores::dms::DmPrefsData>,

    /// Scruple wallet preferences (federations, CORS proxies, Electrum URL, soft balance cap,
    /// tip relays, `pubkey_prev` rotation history). Preserved across builds without `scruple`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_prefs: Option<ScruplePrefsField>,

    /// Bitcoin Cash wallet preferences (custom Fulcrum WSS, display unit, legacy interop writes).
    /// Preserved across builds without `bch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bch_prefs: Option<BchPrefsField>,

    /// Spark Lightning wallet preferences (key source, custom LNURL domain, privacy mode, synced lud16).
    /// Preserved across builds without `spark`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spark_prefs: Option<SparkPrefsField>,

    /// Encrypted shopper checkout presets (saved addresses, contact info, preferred country).
    /// Encrypted at the blob level via NIP-44 to self; ALWAYS stripped from plaintext local
    /// cache and redacted in `Debug`. Preserved across builds without `marketplace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shopper_presets: Option<ShopperPresetsField>,
}

fn default_version() -> u32 {
    1
}

fn default_funds_schema_version() -> u32 {
    1
}

impl std::fmt::Debug for UserPrefsBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserPrefsBlob")
            .field("version", &self.version)
            .field("settings", &self.settings)
            .field("sidebar", &self.sidebar)
            .field("fast_pass", &self.fast_pass)
            .field("create_menu", &self.create_menu)
            .field("reactions_len", &self.reactions.len())
            .field("ai_credentials", &"<redacted>")
            .field("notifications_checked_at", &self.notifications_checked_at)
            .field("app_terms_accepted", &self.app_terms_accepted)
            .field("cashu_terms_accepted", &self.cashu_terms_accepted)
            .field("p2p_terms_accepted", &self.p2p_terms_accepted)
            .field("scruple_terms_accepted", &self.scruple_terms_accepted)
            .field("bch_terms_accepted", &self.bch_terms_accepted)
            .field("spark_terms_accepted", &self.spark_terms_accepted)
            .field(
                "funds_mnemonic",
                &self.funds_mnemonic.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "legacy_cashu_p2pk_privkeys_len",
                &self.legacy_cashu_p2pk_privkeys.len(),
            )
            .field("legacy_cashu_seeds_len", &self.legacy_cashu_seeds.len())
            .field("legacy_bch_mnemonics_len", &self.legacy_bch_mnemonics.len())
            .field("legacy_btc_mnemonics_len", &self.legacy_btc_mnemonics.len())
            .field(
                "standalone_spark_mnemonic",
                &self.standalone_spark_mnemonic.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "legacy_spark_mnemonics_len",
                &self.legacy_spark_mnemonics.len(),
            )
            .field(
                "legacy_scruple_mnemonics_len",
                &self.legacy_scruple_mnemonics.len(),
            )
            .field("funds_schema_version", &self.funds_schema_version)
            .field(
                "mostro_mnemonic",
                &self.mostro_mnemonic.as_ref().map(|_| "<redacted>"),
            )
            .field("weather_present", &self.weather.is_some())
            .field("code_prefs_present", &self.code_prefs.is_some())
            .field("groups_prefs_present", &self.groups_prefs.is_some())
            .field("fitness_goals_present", &self.fitness_goals.is_some())
            .field("blossom_prefs_present", &self.blossom_prefs.is_some())
            .field("nsite_prefs_present", &self.nsite_prefs.is_some())
            .field("dm_prefs_present", &self.dm_prefs.is_some())
            .field("scruple_prefs_present", &self.scruple_prefs.is_some())
            .field("bch_prefs_present", &self.bch_prefs.is_some())
            .field("spark_prefs_present", &self.spark_prefs.is_some())
            .field(
                "shopper_presets",
                &self.shopper_presets.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for UserPrefsBlob {
    fn default() -> Self {
        Self {
            version: default_version(),
            settings: AppSettings::default(),
            sidebar: SidebarPreferencesData::default(),
            fast_pass: FastPassPreferencesData::default(),
            create_menu: CreateMenuPreferencesData::default(),
            reactions: Vec::new(),
            ai_credentials: AiCredentialsField::default(),
            notifications_checked_at: 0,
            app_terms_accepted: None,
            cashu_terms_accepted: None,
            p2p_terms_accepted: None,
            scruple_terms_accepted: None,
            bch_terms_accepted: None,
            spark_terms_accepted: None,
            funds_mnemonic: None,
            legacy_cashu_p2pk_privkeys: Vec::new(),
            legacy_cashu_seeds: Vec::new(),
            legacy_bch_mnemonics: Vec::new(),
            legacy_btc_mnemonics: Vec::new(),
            standalone_spark_mnemonic: None,
            legacy_spark_mnemonics: Vec::new(),
            legacy_scruple_mnemonics: Vec::new(),
            funds_schema_version: default_funds_schema_version(),
            mostro_mnemonic: None,
            weather: None,
            code_prefs: None,
            groups_prefs: None,
            fitness_goals: None,
            blossom_prefs: None,
            nsite_prefs: None,
            dm_prefs: None,
            scruple_prefs: None,
            bch_prefs: None,
            spark_prefs: None,
            shopper_presets: None,
        }
    }
}

/// This blob's save queue (see [`super::save`]).
static QUEUE: SaveQueue<UserPrefsBlob> = SaveQueue::new();

impl UserPrefsBlob {
    #[allow(clippy::too_many_arguments)]
    fn snapshot_with_secrets(
        funds_mnemonic: Option<ZeroizeString>,
        legacy_cashu_p2pk_privkeys: Vec<ZeroizeString>,
        legacy_cashu_seeds: Vec<ZeroizeString>,
        legacy_bch_mnemonics: Vec<ZeroizeString>,
        legacy_btc_mnemonics: Vec<ZeroizeString>,
        standalone_spark_mnemonic: Option<ZeroizeString>,
        legacy_spark_mnemonics: Vec<ZeroizeString>,
        legacy_scruple_mnemonics: Vec<ZeroizeString>,
        ai_credentials: AiCredentialsField,
    ) -> Self {
        let mut settings = crate::stores::settings_store::SETTINGS.read().clone();
        // Device-local Tor/SOCKS5 proxy never syncs onto Nostr relays.
        settings.proxy_url = None;
        let mut sidebar_items_order = crate::stores::sidebar_store::SIDEBAR_ITEMS.read().clone();
        // Re-attach any compile-disabled sidebar items preserved from an
        // authoritative remote blob so Play Store / lean builds never erase
        // slots authored on a full build.
        {
            let preserved = PRESERVED_DISABLED_FIELDS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for &disabled_item in &preserved.disabled_sidebar_items {
                if !sidebar_items_order.contains(&disabled_item) {
                    sidebar_items_order.push(disabled_item);
                }
            }
        }
        let sidebar = SidebarPreferencesData {
            items_order: sidebar_items_order,
            items_per_page: *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read(),
            version: SIDEBAR_SCHEMA_VERSION,
        };
        let fast_pass = crate::stores::sidebar_store::FAST_PASS_PREFS
            .read()
            .clone()
            .migrate_legacy_ids();
        let create_menu = crate::stores::create_menu_store::CREATE_MENU_PREFS
            .read()
            .clone();
        let reactions = crate::stores::reactions_store::PREFERRED_REACTIONS.read().clone();
        let notifications_checked_at =
            (*crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read()).max(0) as u64;
        // Back up the Mostro mnemonic (if keys are ready) and unified BIP-39
        // funds recovery phrase + archived legacy Cashu keys so everything
        // survives a storage wipe and syncs across devices (encrypted via NIP-44).
        let mostro_mnemonic = nostrblue_core::lifecycle::mostro_key_sync_port()
            .and_then(|p| p.stored_mnemonic().map(ZeroizeString::from))
            .or_else(|| {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mostro_mnemonic
                    .clone()
            });
        let funds_schema_version = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.read();
        let app_terms_accepted = *crate::stores::onboarding::APP_TERMS_ACCEPTED.read();

        Self {
            version: 1,
            settings,
            sidebar,
            fast_pass,
            create_menu,
            reactions,
            ai_credentials,
            notifications_checked_at,
            app_terms_accepted,
            cashu_terms_accepted: snapshot_cashu_terms(),
            p2p_terms_accepted: snapshot_p2p_terms(),
            scruple_terms_accepted: snapshot_scruple_terms(),
            bch_terms_accepted: snapshot_bch_terms(),
            spark_terms_accepted: snapshot_spark_terms(),
            funds_mnemonic,
            legacy_cashu_p2pk_privkeys,
            legacy_cashu_seeds,
            legacy_bch_mnemonics,
            legacy_btc_mnemonics,
            standalone_spark_mnemonic,
            legacy_spark_mnemonics,
            legacy_scruple_mnemonics,
            funds_schema_version,
            mostro_mnemonic,
            weather: snapshot_weather_prefs(),
            code_prefs: snapshot_code_prefs(),
            groups_prefs: snapshot_groups_prefs(),
            fitness_goals: crate::stores::fitness_store::snapshot_fitness_goals(),
            blossom_prefs: crate::stores::media::blossom_store::snapshot_blossom_prefs(),
            nsite_prefs: crate::stores::nsite::snapshot_nsite_prefs(),
            dm_prefs: crate::stores::dms::snapshot_dm_prefs(),
            scruple_prefs: snapshot_scruple_prefs(),
            bch_prefs: snapshot_bch_prefs(),
            spark_prefs: snapshot_spark_prefs(),
            shopper_presets: snapshot_shopper_presets(),
        }
    }
}

impl PrefsBlob for UserPrefsBlob {
    const SLOT: BlobSlot = MAIN_SLOT;

    /// Snapshot current GlobalSignals into a [`UserPrefsBlob`].
    fn snapshot() -> Self {
        Self::snapshot_with_secrets(
            crate::stores::onboarding::load_funds_mnemonic(),
            crate::stores::onboarding::load_legacy_cashu_p2pk_privkeys(),
            crate::stores::onboarding::load_legacy_cashu_seeds_hex(),
            crate::stores::onboarding::load_legacy_bch_mnemonics(),
            crate::stores::onboarding::load_legacy_btc_mnemonics(),
            crate::stores::onboarding::try_load_standalone_spark_mnemonic()
                .ok()
                .flatten(),
            crate::stores::onboarding::load_legacy_spark_mnemonics(),
            crate::stores::onboarding::load_legacy_scruple_mnemonics(),
            try_snapshot_ai_state().unwrap_or_default(),
        )
    }

    /// Fail-closed snapshot: aborts if the Web vault is locked or any
    /// `secure_storage` lookup errors so remote NIP-78 secrets are never wiped.
    fn try_snapshot() -> Result<Self, String> {
        let vault = crate::platform::secure_storage::web_vault_info();
        if vault.supported && (!vault.initialized || vault.locked) {
            return Err(
                "Refusing to snapshot UserPrefsBlob while encrypted Web vault is unavailable or locked"
                    .to_string(),
            );
        }
        let funds_mnemonic = crate::stores::onboarding::try_load_funds_mnemonic()?;
        let legacy_cashu_p2pk_privkeys =
            crate::stores::onboarding::try_load_legacy_cashu_p2pk_privkeys()?;
        let legacy_cashu_seeds = crate::stores::onboarding::try_load_legacy_cashu_seeds_hex()?;
        let legacy_bch_mnemonics = crate::stores::onboarding::try_load_legacy_bch_mnemonics()?;
        let legacy_btc_mnemonics = crate::stores::onboarding::try_load_legacy_btc_mnemonics()?;
        let standalone_spark_mnemonic =
            crate::stores::onboarding::try_load_standalone_spark_mnemonic()?;
        let legacy_spark_mnemonics =
            crate::stores::onboarding::try_load_legacy_spark_mnemonics()?;
        let legacy_scruple_mnemonics =
            crate::stores::onboarding::try_load_legacy_scruple_mnemonics()?;
        let ai_credentials = try_snapshot_ai_state()?;
        Ok(Self::snapshot_with_secrets(
            funds_mnemonic,
            legacy_cashu_p2pk_privkeys,
            legacy_cashu_seeds,
            legacy_bch_mnemonics,
            legacy_btc_mnemonics,
            standalone_spark_mnemonic,
            legacy_spark_mnemonics,
            legacy_scruple_mnemonics,
            ai_credentials,
        ))
    }

    /// Apply the unified blob to existing per-store GlobalSignals.
    ///
    /// This is the "wiring" that connects the unified blob to the UI. Each
    /// sub-field writes to the corresponding signal + handles side effects
    /// (theme apply, cache write, etc.).
    fn apply(&self, source: BlobSource) {
        // Settings + side effects. Preserve device-local proxy_url so a synced
        // blob from another device never overwrites or disables Tor/SOCKS5.
        let mut settings = self.settings.clone();
        settings.proxy_url = crate::stores::settings_store::load_device_proxy_url();
        let theme = match settings.theme.as_str() {
            "light" => crate::stores::theme_store::Theme::Light,
            "dark" => crate::stores::theme_store::Theme::Dark,
            _ => crate::stores::theme_store::Theme::System,
        };
        crate::stores::theme_store::set_theme_internal(theme);
        crate::stores::ui::i18n::apply_locale_from_settings(settings.locale.as_deref());
        if !settings.blossom_servers.is_empty() {
            use crate::stores::blossom_store::BlossomServersStoreStoreExt;
            *crate::stores::blossom_store::BLOSSOM_SERVERS
                .resolve()
                .data()
                .write() = settings.blossom_servers.clone();
        }
        let _ = crate::platform::storage::set("nostr_blue_settings", &settings);
        crate::stores::settings_store::apply_settings_granular(&settings);

        // Sidebar — preserve compile-disabled variants before migration strips
        // hidden entries from the active UI signal, and keep legacy local cache fresh.
        let sidebar = self.sidebar.clone();
        if !matches!(source, BlobSource::Cache) {
            let disabled: Vec<SidebarItem> = sidebar
                .items_order
                .iter()
                .copied()
                .filter(|item| !item.is_feature_enabled())
                .collect();
            PRESERVED_DISABLED_FIELDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .disabled_sidebar_items = disabled;
        }
        let sidebar_migrated = sidebar.migrate_to_latest();
        crate::stores::sidebar_store::cache_sidebar(&sidebar_migrated);
        *crate::stores::sidebar_store::SIDEBAR_ITEMS.write() = sidebar_migrated.items_order;
        *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.write() = sidebar_migrated.items_per_page;

        // Fast Pass & global `+` Create Menu.
        *crate::stores::sidebar_store::FAST_PASS_PREFS.write() =
            self.fast_pass.clone().migrate_legacy_ids();
        *crate::stores::create_menu_store::CREATE_MENU_PREFS.write() = self.create_menu.clone();

        // Reactions.
        if !self.reactions.is_empty() {
            *crate::stores::reactions_store::PREFERRED_REACTIONS.write() = self.reactions.clone();
        }

        // Notifications checked_at — take max.
        {
            let local = *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read();
            let remote = self.notifications_checked_at.min(i64::MAX as u64) as i64;
            if remote > local {
                *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.write() = remote;
            }
        }

        // Unified app-wide terms — satisfies both Cashu and Mostro P2P terms
        // when >= CURRENT_APP_TERMS_VERSION.
        if let Some(version) = self.app_terms_accepted {
            let local_v = crate::stores::onboarding::APP_TERMS_ACCEPTED
                .peek()
                .unwrap_or(0);
            if version >= local_v {
                *crate::stores::onboarding::APP_TERMS_ACCEPTED.write() = Some(version);
            }
            if version >= crate::stores::onboarding::CURRENT_APP_TERMS_VERSION {
                crate::stores::onboarding::accept_app_terms_local(None);
            }
        }
        // Legacy per-feature terms (honored without forcing re-acceptance).
        if let Some(version) = self.cashu_terms_accepted {
            #[cfg(feature = "cashu")]
            {
                *crate::stores::cashu::TERMS_ACCEPTED.write() = Some(version >= 1);
            }
            #[cfg(not(feature = "cashu"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cashu_terms_accepted = Some(version);
            }
        }
        if let Some(version) = self.p2p_terms_accepted {
            if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
                port.apply_p2p_terms(version);
            }
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .p2p_terms_accepted = Some(version);
            }
        }

        if let Some(version) = self.scruple_terms_accepted {
            #[cfg(feature = "scruple")]
            {
                crate::stores::scruple::apply_scruple_terms(version);
            }
            #[cfg(not(feature = "scruple"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .scruple_terms_accepted = Some(version);
            }
        }
        if let Some(version) = self.bch_terms_accepted {
            #[cfg(feature = "bch")]
            {
                crate::stores::bch::apply_bch_terms(version);
            }
            #[cfg(not(feature = "bch"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .bch_terms_accepted = Some(version);
            }
        }
        if let Some(version) = self.spark_terms_accepted {
            #[cfg(feature = "spark")]
            {
                crate::stores::spark::apply_spark_terms(version);
            }
            #[cfg(not(feature = "spark"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .spark_terms_accepted = Some(version);
            }
        }

        // Unified BIP-39 Funds Key & archived legacy Cashu keys — restore from
        // authoritative encrypted relay/live blob only (never from plaintext cache).
        // Enforce schema-monotonic anti-regression so a lagging V2 12-word relay
        // blob never downgrades a local V3 24-word post-quantum Funding Key.
        if !matches!(source, BlobSource::Cache) {
            let local_schema = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek();
            let mut funds_key_changed = false;
            let mut standalone_spark_changed = false;
            if let Some(ref remote_funds) = self.funds_mnemonic {
                match apply_remote_funds_mnemonic_with(
                    remote_funds,
                    self.funds_schema_version,
                    local_schema,
                    crate::stores::onboarding::try_load_funds_mnemonic,
                    crate::stores::onboarding::store_funds_mnemonic,
                ) {
                    Ok(true) => {
                        funds_key_changed = true;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        log::warn!("apply (main): refused or failed to restore funds mnemonic: {e}");
                    }
                }
            }
            for legacy_pk in &self.legacy_cashu_p2pk_privkeys {
                let _ = crate::stores::onboarding::archive_legacy_cashu_keys(Some(legacy_pk), None);
            }
            for legacy_seed in &self.legacy_cashu_seeds {
                let _ =
                    crate::stores::onboarding::archive_legacy_cashu_keys(None, Some(legacy_seed));
            }
            for legacy_bch in &self.legacy_bch_mnemonics {
                let _ = crate::stores::onboarding::archive_legacy_bch_mnemonic(legacy_bch);
            }
            for legacy_btc in &self.legacy_btc_mnemonics {
                let _ = crate::stores::onboarding::archive_legacy_btc_mnemonic(legacy_btc);
            }
            if let Some(ref remote_spark) = self.standalone_spark_mnemonic {
                match apply_remote_standalone_spark_mnemonic_with(
                    remote_spark,
                    crate::stores::onboarding::try_load_standalone_spark_mnemonic,
                    crate::stores::onboarding::archive_legacy_spark_mnemonic,
                    crate::stores::onboarding::store_standalone_spark_mnemonic,
                ) {
                    Ok(true) => {
                        standalone_spark_changed = true;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        log::warn!(
                            "apply (main): refused or failed to restore standalone Spark mnemonic: {e}"
                        );
                    }
                }
            }
            for legacy_spark in &self.legacy_spark_mnemonics {
                let _ = crate::stores::onboarding::archive_legacy_spark_mnemonic(legacy_spark);
            }
            for legacy_scruple in &self.legacy_scruple_mnemonics {
                let _ = crate::stores::onboarding::archive_legacy_scruple_mnemonic(legacy_scruple);
            }
            let current_schema = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek();
            if self.funds_schema_version > current_schema {
                crate::stores::onboarding::set_funds_schema_version(self.funds_schema_version);
            }
            if (funds_key_changed || standalone_spark_changed)
                && dioxus::core::Runtime::try_current().is_some()
            {
                let expected_gen = crate::stores::auth_store::session_generation();
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "user_prefs_funds_key_rekey_wallets",
                    async move {
                        if !crate::stores::auth_store::session_current(expected_gen) {
                            return;
                        }
                        nostrblue_core::lifecycle::run_vertical_funds_key_changed_hooks().await;
                    },
                );
            }
        }

        // Mostro mnemonic — restore from the (main-signer-encrypted) backup
        // when localStorage lacks it or differs. This is the cross-device /
        // cleared-storage recovery path: the main blob rehydrates the Mostro
        // identity, after which the Mostro blob + daemon restore can proceed
        // with the correct identity. `restore_mnemonic` preserves the existing
        // trade index (the daemon's LastTradeIndex syncs it during restore).
        if !matches!(source, BlobSource::Cache)
            && let Some(ref remote_mnemonic) = self.mostro_mnemonic
        {
            PRESERVED_DISABLED_FIELDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mostro_mnemonic = Some(remote_mnemonic.clone());
            #[cfg(feature = "mostro")]
            {
                let words = remote_mnemonic.to_string();
                let src = format!("{source:?}");
                if let Some(port) = nostrblue_core::lifecycle::mostro_key_sync_port() {
                    if port.stored_mnemonic().as_deref() != Some(words.as_str()) {
                        log::info!(
                            "apply (main): replacing local Mostro mnemonic with \
                             the value from the {src} blob (cross-device / recovery sync)"
                        );
                        if let Err(e) = port.restore_mnemonic(&words) {
                            log::warn!("apply (main): failed to restore Mostro mnemonic: {e}");
                        }
                    }
                } else {
                    // Lazy cross-device recovery: load `chunk:mostro`, restore the
                    // synced mnemonic FIRST, and then load `MostroPrefsBlob` so it
                    // decrypts with the restored identity key.
                    let expected_gen = crate::stores::auth_store::session_generation();
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "mostro_mnemonic_lazy_restore",
                        async move {
                            if crate::routes::mostro_split::ensure_mostro_loaded().await {
                                if !crate::stores::auth_store::session_current(expected_gen) {
                                    return;
                                }
                                let mut restored = false;
                                if let Some(port) = nostrblue_core::lifecycle::mostro_key_sync_port()
                                    && port.stored_mnemonic().as_deref() != Some(words.as_str())
                                {
                                    log::info!(
                                        "apply (main): replacing local Mostro mnemonic with \
                                         the value from the {src} blob (cross-device / recovery sync)"
                                    );
                                    if let Err(e) = port.restore_mnemonic(&words) {
                                        log::warn!("apply (main): failed to restore Mostro mnemonic: {e}");
                                    } else {
                                        restored = true;
                                    }
                                }
                                if restored
                                    && crate::stores::auth_store::session_current(expected_gen)
                                    && let Some(runtime) = nostrblue_core::lifecycle::mostro_runtime_port()
                                {
                                    runtime.load_and_migrate_prefs().await;
                                    if crate::stores::auth_store::session_current(expected_gen) {
                                        runtime.start_prefs_subscription().await;
                                    }
                                }
                            }
                        },
                    );
                }
            }
        }

        // AI credentials — from an authoritative source only (the relay
        // blob, a live update). Clear any stale pending buffer if the remote
        // blob explicitly cleared `ai_credentials` so it cannot resurrect.
        if !matches!(source, BlobSource::Cache) {
            if !self.ai_credentials.is_null() {
                nostrblue_core::lifecycle::apply_vertical_prefs_json(
                    "ai_credentials",
                    self.ai_credentials.clone(),
                    true,
                );
            } else {
                nostrblue_core::lifecycle::clear_pending_vertical_pref("ai_credentials");
            }
        }

        // Weather saved cities & unit preferences (device GPS stays local).
        if let Some(ref remote_weather) = self.weather {
            nostrblue_core::lifecycle::apply_vertical_prefs_json(
                "weather",
                remote_weather.clone(),
                !matches!(source, BlobSource::Cache),
            );
        } else if !matches!(source, BlobSource::Cache) {
            nostrblue_core::lifecycle::clear_pending_vertical_pref("weather");
        }

        // Code vertical preferences.
        if let Some(ref remote_code_prefs) = self.code_prefs {
            nostrblue_core::lifecycle::apply_vertical_prefs_json(
                "code_prefs",
                remote_code_prefs.clone(),
                !matches!(source, BlobSource::Cache),
            );
        } else if !matches!(source, BlobSource::Cache) {
            nostrblue_core::lifecycle::clear_pending_vertical_pref("code_prefs");
        }

        // NIP-29 Groups preferences (muted groups + By-Relay/Flat mode).
        if let Some(ref remote_groups_prefs) = self.groups_prefs {
            nostrblue_core::lifecycle::apply_vertical_prefs_json(
                "groups_prefs",
                remote_groups_prefs.clone(),
                !matches!(source, BlobSource::Cache),
            );
        } else if !matches!(source, BlobSource::Cache) {
            nostrblue_core::lifecycle::clear_pending_vertical_pref("groups_prefs");
        }

        // Personal weekly fitness goals.
        if let Some(ref remote_fitness_goals) = self.fitness_goals {
            crate::stores::fitness_store::apply_fitness_goals(remote_fitness_goals);
        }

        // Blossom media & gallery preferences.
        if let Some(ref remote_blossom_prefs) = self.blossom_prefs {
            crate::stores::media::blossom_store::apply_blossom_prefs(remote_blossom_prefs.clone());
        }

        // NIP-5A / NIP-5D pinned sites, permissions, and cache preferences.
        if let Some(ref remote_nsite_prefs) = self.nsite_prefs {
            crate::stores::nsite::apply_nsite_prefs(remote_nsite_prefs.clone());
        }

        // DM preferences & monotonic read cursors.
        if let Some(ref remote_dm_prefs) = self.dm_prefs {
            crate::stores::dms::apply_dm_prefs(remote_dm_prefs);
        }

        // Scruple wallet preferences (preserved across builds without `scruple`).
        if let Some(ref remote_scruple) = self.scruple_prefs {
            #[cfg(feature = "scruple")]
            {
                crate::stores::scruple::apply_scruple_prefs(remote_scruple.clone());
            }
            #[cfg(not(feature = "scruple"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .scruple_prefs = Some(remote_scruple.clone());
            }
        }

        // Bitcoin Cash wallet preferences (preserved across builds without `bch`).
        if let Some(ref remote_bch) = self.bch_prefs {
            #[cfg(feature = "bch")]
            {
                crate::stores::bch::apply_bch_prefs(remote_bch.clone());
            }
            #[cfg(not(feature = "bch"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .bch_prefs = Some(remote_bch.clone());
            }
        }

        // Spark Lightning wallet preferences (preserved across builds without `spark`).
        if let Some(ref remote_spark) = self.spark_prefs {
            #[cfg(feature = "spark")]
            {
                crate::stores::spark::apply_spark_prefs(remote_spark.clone());
            }
            #[cfg(not(feature = "spark"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .spark_prefs = Some(remote_spark.clone());
            }
        }

        // Encrypted shopper presets — restore/clear ONLY from authoritative encrypted
        // relay/live blobs, never from plaintext localStorage cache. Propagate explicit
        // `None` as `Value::Null` so remote deletion or `device_local_only` opt-out clears
        // previously synced PII instead of resurrecting it across devices.
        if !matches!(source, BlobSource::Cache) {
            nostrblue_core::lifecycle::apply_vertical_prefs_json(
                "shopper_presets",
                self.shopper_presets
                    .clone()
                    .unwrap_or(serde_json::Value::Null),
                true,
            );
        }

        log::debug!(
            "apply (main): applied from {:?} (settings.theme={}, {} reactions, checked_at={})",
            source,
            self.settings.theme,
            self.reactions.len(),
            self.notifications_checked_at
        );
    }

    fn seal(&self) -> BoxFuture<Result<nostr::event::EventBuilder, String>> {
        let blob = self.clone();
        let d_tag = Self::SLOT.d_tag;
        Box::pin(async move {
            encrypt::build_encrypted_signer_event_builder(d_tag, &blob).await
        })
    }

    fn open(content: String) -> BoxFuture<Result<Self, String>> {
        Box::pin(async move { encrypt::decrypt_from_self_signer(&content).await })
    }

    fn sanitized_for_local_cache(&self) -> Self {
        let mut copy = self.clone();
        copy.mostro_mnemonic = None;
        copy.funds_mnemonic = None;
        copy.legacy_cashu_p2pk_privkeys.clear();
        copy.legacy_cashu_seeds.clear();
        copy.legacy_bch_mnemonics.clear();
        copy.legacy_btc_mnemonics.clear();
        copy.standalone_spark_mnemonic = None;
        copy.legacy_spark_mnemonics.clear();
        copy.legacy_scruple_mnemonics.clear();
        copy.ai_credentials = AiCredentialsField::default();
        copy.shopper_presets = None;
        copy
    }

    fn queue() -> Queue<Self> {
        &QUEUE
    }
}

/// Resolve the active account's normalized hex pubkey for pubkey-scoped local
/// preference caching (`nostr.blue/prefs/{pubkey}`).
fn active_cache_pubkey() -> Option<String> {
    let raw = if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        crate::stores::auth_store::mirrored_pubkey()
    }?;
    crate::utils::nips::nip19::normalize_pubkey(&raw)
        .ok()
        .or_else(|| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_ascii_lowercase())
            }
        })
}

/// Write a sanitized copy of `blob` into the active account's pubkey-scoped
/// localStorage cache so reloads never flash stale sidebar/menu/settings state.
pub fn cache_main_prefs_blob(blob: &UserPrefsBlob) {
    let Some(pubkey) = active_cache_pubkey() else {
        return;
    };
    let cache_key = format!("{}{pubkey}", MAIN_SLOT.cache_prefix);
    let sanitized = blob.sanitized_for_local_cache();
    if let Ok(json) = serde_json::to_string(&sanitized) {
        let _ = crate::platform::storage::set(&cache_key, &json);
    }
}

/// Snapshot current preference signals and write the sanitized blob to the
/// active account's pubkey-scoped localStorage cache synchronously.
pub fn cache_main_prefs_snapshot() {
    if active_cache_pubkey().is_none() {
        return;
    }
    // Local cache strips all secret credentials anyway (`sanitized_for_local_cache`),
    // so never touch `secure_storage` here; remote NIP-78 publishing uses
    // fail-closed `UserPrefsBlob::try_snapshot()` exclusively.
    let snapshot = UserPrefsBlob::snapshot_with_secrets(
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        Vec::new(),
        Vec::new(),
        AiCredentialsField::default(),
    );
    cache_main_prefs_blob(&snapshot);
}

/// Synchronously hydrate main UI preferences (settings, sidebar, Fast Pass,
/// create menu, reactions) from the active account's pubkey-scoped
/// `UserPrefsBlob` cache right after `auth_store::init_auth()`.
///
/// Returns `true` when a pubkey-scoped cached blob was applied.
pub fn init_main_prefs_from_cache() -> bool {
    let Some(pubkey) = active_cache_pubkey() else {
        return false;
    };
    let cache_key = format!("{}{pubkey}", MAIN_SLOT.cache_prefix);
    if let Ok(cached_json) = crate::platform::storage::get::<String>(&cache_key)
        && let Ok(blob) = serde_json::from_str::<UserPrefsBlob>(&cached_json)
    {
        log::info!("Hydrated main preferences from pubkey-scoped cache");
        blob.apply(BlobSource::Cache);
        return true;
    }
    false
}

/// Storage key prefix shared with `nostrblue_ai_chat::stores::ai_provider_store`.
const AI_STATE_KEY_PREFIX: &str = "nostr_blue_ai_provider_state";

fn scoped_ai_state_key(pubkey_hex: &str) -> String {
    format!("{AI_STATE_KEY_PREFIX}_{}", pubkey_hex.trim().to_ascii_lowercase())
}

/// Fail-closed snapshot of the active account's AI provider credentials.
///
/// - Scoped strictly to `nostr_blue_ai_provider_state_{pubkey_hex}` — never falls
///   back to unscoped global storage (which could belong to a previous account).
/// - Uses `secure_storage::lookup_secret` so locked vaults or transient keyring
///   errors return `Err` instead of silently publishing `Null` and wiping remote
///   NIP-78 credentials.
fn try_snapshot_ai_state_with<FPubkey, FLookup, FPending>(
    active_pubkey: FPubkey,
    lookup_secret: FLookup,
    pending_snapshot: FPending,
) -> Result<AiCredentialsField, String>
where
    FPubkey: FnOnce() -> Option<String>,
    FLookup: FnOnce(&str) -> crate::platform::secure_storage::SecretLookup,
    FPending: FnOnce() -> Option<serde_json::Value>,
{
    let Some(pubkey) = active_pubkey() else {
        return Ok(serde_json::Value::Null);
    };
    let scoped_key = scoped_ai_state_key(&pubkey);
    match lookup_secret(&scoped_key) {
        crate::platform::secure_storage::SecretLookup::Found(raw) => {
            let val = serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| {
                format!("Failed parsing AI credentials from secure storage: {e}")
            })?;
            Ok(val)
        }
        crate::platform::secure_storage::SecretLookup::Error(e) => Err(format!(
            "Failed reading AI credentials from secure storage: {e}"
        )),
        crate::platform::secure_storage::SecretLookup::NotFound => {
            // Preserve buffered remote `ai_credentials` delivered for this
            // session before the AI chat chunk mounted (cleared on logout/switch).
            Ok(pending_snapshot().unwrap_or(serde_json::Value::Null))
        }
    }
}

fn try_snapshot_ai_state() -> Result<AiCredentialsField, String> {
    try_snapshot_ai_state_with(
        active_cache_pubkey,
        crate::platform::secure_storage::lookup_secret,
        || nostrblue_core::lifecycle::snapshot_vertical_prefs_json("ai_credentials"),
    )
}

fn snapshot_weather_prefs() -> Option<WeatherPrefsField> {
    nostrblue_core::lifecycle::snapshot_vertical_prefs_json("weather")
}

fn snapshot_code_prefs() -> Option<CodePrefsField> {
    nostrblue_core::lifecycle::snapshot_vertical_prefs_json("code_prefs")
}

fn snapshot_groups_prefs() -> Option<GroupsPrefsField> {
    nostrblue_core::lifecycle::snapshot_vertical_prefs_json("groups_prefs")
}

/// Pure helper preserved for unit tests.
#[cfg(all(test, feature = "ai_chat"))]
pub(crate) fn ai_state_from_cache(
    cached: Option<crate::stores::ui::ai_provider_store::AiProviderState>,
) -> crate::stores::ui::ai_provider_store::AiProviderState {
    cached.unwrap_or_default()
}

fn snapshot_cashu_terms() -> Option<u32> {
    #[cfg(feature = "cashu")]
    {
        if *crate::stores::cashu::TERMS_ACCEPTED.read() == Some(true) {
            return Some(1);
        }
        None
    }
    #[cfg(not(feature = "cashu"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cashu_terms_accepted
    }
}

fn snapshot_p2p_terms() -> Option<u32> {
    nostrblue_core::lifecycle::mostro_runtime_port()
        .and_then(|port| port.snapshot_p2p_terms())
        .or_else(|| {
            PRESERVED_DISABLED_FIELDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .p2p_terms_accepted
        })
}

fn snapshot_scruple_terms() -> Option<u32> {
    #[cfg(feature = "scruple")]
    {
        if crate::stores::scruple::check_terms_accepted() {
            return Some(1);
        }
        None
    }
    #[cfg(not(feature = "scruple"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .scruple_terms_accepted
    }
}

fn snapshot_scruple_prefs() -> Option<ScruplePrefsField> {
    #[cfg(feature = "scruple")]
    {
        use crate::stores::scruple::ScrupleWalletStoreStoreExt;
        Some(
            crate::stores::scruple::SCRUPLE_WALLET
                .resolve()
                .prefs()
                .peek()
                .clone(),
        )
    }
    #[cfg(not(feature = "scruple"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .scruple_prefs
            .clone()
    }
}

fn snapshot_bch_terms() -> Option<u32> {
    #[cfg(feature = "bch")]
    {
        if crate::stores::bch::check_terms_accepted() {
            return Some(1);
        }
        None
    }
    #[cfg(not(feature = "bch"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bch_terms_accepted
    }
}

fn snapshot_bch_prefs() -> Option<BchPrefsField> {
    #[cfg(feature = "bch")]
    {
        use crate::stores::bch::BchWalletStoreStoreExt;
        Some(
            crate::stores::bch::BCH_WALLET
                .resolve()
                .prefs()
                .peek()
                .clone(),
        )
    }
    #[cfg(not(feature = "bch"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bch_prefs
            .clone()
    }
}

fn snapshot_spark_terms() -> Option<u32> {
    #[cfg(feature = "spark")]
    {
        if crate::stores::spark::check_terms_accepted() {
            return Some(1);
        }
        None
    }
    #[cfg(not(feature = "spark"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spark_terms_accepted
    }
}

fn snapshot_spark_prefs() -> Option<SparkPrefsField> {
    #[cfg(feature = "spark")]
    {
        use crate::stores::spark::SparkWalletStoreStoreExt;
        Some(
            crate::stores::spark::SPARK_WALLET
                .resolve()
                .prefs()
                .peek()
                .clone(),
        )
    }
    #[cfg(not(feature = "spark"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spark_prefs
            .clone()
    }
}

fn snapshot_shopper_presets() -> Option<ShopperPresetsField> {
    nostrblue_core::lifecycle::snapshot_vertical_prefs_json("shopper_presets")
}

/// Fail-closed remote `funds_mnemonic` restoration with V3 24-word anti-regression.
///
/// - Never treats a secure-storage read error as `Ok(None)` (prevents bypassing
///   anti-regression or overwriting a local phrase during transient keystore/vault faults).
/// - Delegates distinct overwrites to `store_funds` (`onboarding::store_funds_mnemonic`),
///   which atomically archives displaced local Cashu, BCH, Spark, Scruple, and Mostro keys.
fn apply_remote_funds_mnemonic_with<FLoad, FStore>(
    remote_funds: &str,
    remote_schema_version: u32,
    local_schema_version: u32,
    try_load_local: FLoad,
    store_funds: FStore,
) -> Result<bool, String>
where
    FLoad: FnOnce() -> Result<Option<ZeroizeString>, String>,
    FStore: FnOnce(&str) -> Result<(), String>,
{
    let local_funds = try_load_local()?;
    let local_is_v3_24 = local_schema_version >= crate::stores::onboarding::FUNDS_SCHEMA_V3
        && local_funds
            .as_deref()
            .is_some_and(crate::stores::onboarding::is_24_word_phrase);
    let remote_is_24 = crate::stores::onboarding::is_24_word_phrase(remote_funds);
    let would_regress = local_is_v3_24
        && (remote_schema_version < crate::stores::onboarding::FUNDS_SCHEMA_V3 || !remote_is_24);
    if would_regress {
        log::info!(
            "apply (main): refusing to regress local FUNDS_SCHEMA_V3 24-word phrase with remote v{}",
            remote_schema_version
        );
        return Ok(false);
    }
    if local_funds.as_deref().map(str::trim) == Some(remote_funds.trim()) {
        return Ok(false);
    }
    store_funds(remote_funds)?;
    Ok(true)
}

/// Fail-closed remote `standalone_spark_mnemonic` restoration with prior-phrase archival.
///
/// - Fails closed on any secure-storage read error (never overwrites an unreadable local slot).
/// - Archives any displaced distinct local standalone Spark mnemonic via `archive_legacy`
///   BEFORE calling `store_standalone`, aborting overwrite if archival fails.
fn apply_remote_standalone_spark_mnemonic_with<FLoad, FArchive, FStore>(
    remote_spark: &str,
    try_load_local: FLoad,
    archive_legacy: FArchive,
    store_standalone: FStore,
) -> Result<bool, String>
where
    FLoad: FnOnce() -> Result<Option<ZeroizeString>, String>,
    FArchive: FnOnce(&str) -> Result<(), String>,
    FStore: FnOnce(&str) -> Result<(), String>,
{
    let local_spark = try_load_local()?;
    if local_spark.as_deref().map(str::trim) == Some(remote_spark.trim()) {
        return Ok(false);
    }
    if let Some(prev) = local_spark.as_deref() {
        archive_legacy(prev)?;
    }
    store_standalone(remote_spark)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ai_chat")]
    #[test]
    fn ai_state_comes_from_the_cache_not_defaults() {
        use crate::stores::ui::ai_provider_store::{AiProviderKind, AiProviderState, CustomAiProvider};
        let cached = AiProviderState {
            selected_provider_id: "custom-a".to_string(),
            custom_providers: vec![CustomAiProvider {
                id: "custom-a".to_string(),
                name: "Custom A".to_string(),
                base_url: "https://example.com/v1".to_string(),
                api_key: "secret-a".to_string(),
                provider_kind: AiProviderKind::OpenAiCompatible,
                default_model: None,
            }],
            ..Default::default()
        };
        assert_eq!(ai_state_from_cache(Some(cached.clone())), cached);
        // No cache (fresh install / post-logout) → defaults, never stale.
        assert_eq!(ai_state_from_cache(None), AiProviderState::default());
    }

    #[test]
    fn sanitized_for_local_cache_strips_all_secret_fields() {
        let blob = UserPrefsBlob {
            mostro_mnemonic: Some(ZeroizeString::from("secret mostro words")),
            funds_mnemonic: Some(ZeroizeString::from("secret funds words")),
            legacy_cashu_p2pk_privkeys: vec![ZeroizeString("aa".repeat(32))],
            legacy_cashu_seeds: vec![ZeroizeString("bb".repeat(64))],
            legacy_bch_mnemonics: vec![ZeroizeString::from("secret legacy bch phrase")],
            legacy_btc_mnemonics: vec![ZeroizeString::from("secret legacy btc phrase")],
            standalone_spark_mnemonic: Some(ZeroizeString::from("secret standalone spark words")),
            legacy_spark_mnemonics: vec![ZeroizeString::from("secret legacy spark phrase")],
            legacy_scruple_mnemonics: vec![ZeroizeString::from("secret legacy scruple phrase")],
            shopper_presets: Some(serde_json::json!({
                "default_email": "secret-shopper@example.com"
            })),
            app_terms_accepted: Some(1),
            funds_schema_version: 2,
            ..Default::default()
        };
        let sanitized = blob.sanitized_for_local_cache();
        assert!(sanitized.mostro_mnemonic.is_none());
        assert!(sanitized.funds_mnemonic.is_none());
        assert!(sanitized.legacy_cashu_p2pk_privkeys.is_empty());
        assert!(sanitized.legacy_cashu_seeds.is_empty());
        assert!(sanitized.legacy_bch_mnemonics.is_empty());
        assert!(sanitized.legacy_btc_mnemonics.is_empty());
        assert!(sanitized.standalone_spark_mnemonic.is_none());
        assert!(sanitized.legacy_spark_mnemonics.is_empty());
        assert!(sanitized.legacy_scruple_mnemonics.is_empty());
        assert!(sanitized.shopper_presets.is_none());
        assert_eq!(sanitized.app_terms_accepted, Some(1));
        assert_eq!(sanitized.funds_schema_version, 2);
        let debug_str = format!("{blob:?}");
        assert!(!debug_str.contains("secret funds words"));
        assert!(!debug_str.contains("secret mostro words"));
        assert!(!debug_str.contains("secret legacy bch phrase"));
        assert!(!debug_str.contains("secret standalone spark words"));
        assert!(!debug_str.contains("secret legacy spark phrase"));
        assert!(!debug_str.contains("secret legacy scruple phrase"));
        assert!(!debug_str.contains("secret-shopper@example.com"));
    }

    static TEST_PREFS_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(not(feature = "cashu"))]
    #[test]
    fn playstore_preserves_cashu_terms_accepted_across_apply_and_snapshot() {
        let _guard = TEST_PREFS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus::core::ScopeId::ROOT, || {
            clear_preserved_disabled_fields();

            let remote = UserPrefsBlob {
                cashu_terms_accepted: Some(2),
                ..Default::default()
            };
            remote.apply(BlobSource::Relay);
            assert_eq!(snapshot_cashu_terms(), Some(2));
            clear_preserved_disabled_fields();
        });
    }

    #[test]
    fn remote_none_clears_stale_pending_vertical_prefs_without_resurrection() {
        let _guard = TEST_PREFS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus::core::ScopeId::ROOT, || {
            clear_preserved_disabled_fields();

            // Seed pending vertical prefs directly so this assertion stays deterministic
            // even if another test in the same binary already mounted vertical adapters.
            nostrblue_core::lifecycle::seed_pending_vertical_pref_for_test(
                "weather",
                serde_json::json!({"cities": ["Austin"]}),
            );
            nostrblue_core::lifecycle::seed_pending_vertical_pref_for_test(
                "code_prefs",
                serde_json::json!({"tab_size": 2}),
            );
            nostrblue_core::lifecycle::seed_pending_vertical_pref_for_test(
                "groups_prefs",
                serde_json::json!({"muted_groups": ["wss://groups.example.com|alpha"]}),
            );
            nostrblue_core::lifecycle::seed_pending_vertical_pref_for_test(
                "shopper_presets",
                serde_json::json!({"default_country": "US"}),
            );

            // Authoritative remote blob clears all four fields without resurrecting pending entries.
            let cleared = UserPrefsBlob::default();
            cleared.apply(BlobSource::Relay);
            assert_eq!(
                nostrblue_core::lifecycle::peek_pending_vertical_pref("weather"),
                None
            );
            assert_eq!(
                nostrblue_core::lifecycle::peek_pending_vertical_pref("code_prefs"),
                None
            );
            assert_eq!(
                nostrblue_core::lifecycle::peek_pending_vertical_pref("groups_prefs"),
                None
            );
            assert_eq!(snapshot_shopper_presets(), None);

            clear_preserved_disabled_fields();
        });
    }

    #[test]
    fn standalone_spark_mnemonic_fails_closed_on_read_and_archive_errors_and_archives_displaced() {
        const LOCAL_PHRASE: &str =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        const REMOTE_PHRASE: &str =
            "legal winner thank year wave sausage worth useful legal winner thank yellow";

        // 1. Storage read error MUST fail closed without archiving or overwriting.
        let mut archived = Vec::<String>::new();
        let mut stored = Vec::<String>::new();
        let err = apply_remote_standalone_spark_mnemonic_with(
            REMOTE_PHRASE,
            || Err("vault locked".to_string()),
            |prev| {
                archived.push(prev.to_string());
                Ok(())
            },
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(archived.is_empty());
        assert!(stored.is_empty());

        // 2. Archival failure MUST fail closed without overwriting the local phrase.
        let err = apply_remote_standalone_spark_mnemonic_with(
            REMOTE_PHRASE,
            || Ok(Some(ZeroizeString::from(LOCAL_PHRASE))),
            |_| Err("archive write failed".to_string()),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(stored.is_empty());

        // 3. Distinct remote phrase archives displaced local phrase BEFORE storing remote phrase.
        let events = std::cell::RefCell::new(Vec::<(&'static str, String)>::new());
        let updated = apply_remote_standalone_spark_mnemonic_with(
            REMOTE_PHRASE,
            || Ok(Some(ZeroizeString::from(LOCAL_PHRASE))),
            |prev| {
                events.borrow_mut().push(("archive", prev.to_string()));
                Ok(())
            },
            |next| {
                events.borrow_mut().push(("store", next.to_string()));
                Ok(())
            },
        )
        .expect("archival + restore should succeed");
        assert!(updated);
        assert_eq!(
            *events.borrow(),
            vec![
                ("archive", LOCAL_PHRASE.to_string()),
                ("store", REMOTE_PHRASE.to_string()),
            ]
        );

        // 4. Identical phrase (ignoring whitespace) is a no-op.
        let touched = std::cell::Cell::new(false);
        let updated = apply_remote_standalone_spark_mnemonic_with(
            &format!("  {LOCAL_PHRASE}  "),
            || Ok(Some(ZeroizeString::from(LOCAL_PHRASE))),
            |_| {
                touched.set(true);
                Ok(())
            },
            |_| {
                touched.set(true);
                Ok(())
            },
        )
        .expect("identical phrase should succeed as no-op");
        assert!(!updated);
        assert!(!touched.get());

        // 5. Absent local slot stores directly without archiving.
        let events_empty = std::cell::RefCell::new(Vec::<(&'static str, String)>::new());
        let updated = apply_remote_standalone_spark_mnemonic_with(
            REMOTE_PHRASE,
            || Ok(None),
            |prev| {
                events_empty.borrow_mut().push(("archive", prev.to_string()));
                Ok(())
            },
            |next| {
                events_empty.borrow_mut().push(("store", next.to_string()));
                Ok(())
            },
        )
        .expect("fresh restore should succeed");
        assert!(updated);
        assert_eq!(*events_empty.borrow(), vec![("store", REMOTE_PHRASE.to_string())]);
    }

    #[test]
    fn funds_mnemonic_fails_closed_on_read_error_and_blocks_v3_regression() {
        const LOCAL_24: &str =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        const REMOTE_24: &str =
            "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";
        const REMOTE_12: &str =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

        // 1. Storage read error MUST fail closed (never bypass anti-regression or store).
        let mut stored = Vec::<String>::new();
        let err = apply_remote_funds_mnemonic_with(
            REMOTE_12,
            2,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            || Err("keyring unavailable".to_string()),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(stored.is_empty());

        // 2. Local V3 24-word refuses lagging V2 12-word regression.
        let updated = apply_remote_funds_mnemonic_with(
            REMOTE_12,
            2,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            || Ok(Some(ZeroizeString::from(LOCAL_24))),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        )
        .expect("regression refusal returns Ok(false)");
        assert!(!updated);
        assert!(stored.is_empty());

        // 3. Distinct V3 24-word replacement delegates cleanly to `store_funds`.
        let updated = apply_remote_funds_mnemonic_with(
            REMOTE_24,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            || Ok(Some(ZeroizeString::from(LOCAL_24))),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        )
        .expect("v3 replacement should succeed");
        assert!(updated);
        assert_eq!(stored, vec![REMOTE_24.to_string()]);

        // 4. Local V2 12-word upgraded remotely to V3 24-word returns Ok(true) so re-key hooks run.
        stored.clear();
        let upgraded = apply_remote_funds_mnemonic_with(
            REMOTE_24,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            2,
            || Ok(Some(ZeroizeString::from(REMOTE_12))),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        )
        .expect("12w->24w upgrade should succeed");
        assert!(upgraded);
        assert_eq!(stored, vec![REMOTE_24.to_string()]);

        // 5. Identical phrase (ignoring whitespace) returns Ok(false) so active engines are not needlessly restarted.
        stored.clear();
        let unchanged = apply_remote_funds_mnemonic_with(
            &format!("  {LOCAL_24}  "),
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            crate::stores::onboarding::FUNDS_SCHEMA_V3,
            || Ok(Some(ZeroizeString::from(LOCAL_24))),
            |next| {
                stored.push(next.to_string());
                Ok(())
            },
        )
        .expect("identical phrase should be a no-op");
        assert!(!unchanged);
        assert!(stored.is_empty());
    }

    #[test]
    fn ai_state_snapshot_fails_closed_and_scopes_strictly_by_pubkey() {
        use crate::platform::secure_storage::SecretLookup;

        // 1. Unauthenticated -> Null without reading storage or leaking pending prefs.
        let unauth = try_snapshot_ai_state_with(
            || None,
            |_| panic!("must not read secure_storage when unauthenticated"),
            || Some(serde_json::json!({"routstr_api_key": "sk-stale"})),
        )
        .expect("unauthenticated snapshot returns Null");
        assert!(unauth.is_null());

        // 2. Backend error -> fail closed (`Err`), never silently fall back to pending or Null.
        let err = try_snapshot_ai_state_with(
            || Some("aa".repeat(32)),
            |key| {
                assert_eq!(key, format!("nostr_blue_ai_provider_state_{}", "aa".repeat(32)));
                SecretLookup::Error("vault locked".to_string())
            },
            || Some(serde_json::json!({"routstr_api_key": "sk-should-not-mask-error"})),
        );
        assert!(err.is_err());

        // 3. Corrupted JSON in secure_storage -> fail closed (`Err`).
        let corrupt = try_snapshot_ai_state_with(
            || Some("bb".repeat(32)),
            |_| SecretLookup::Found("{not-json".to_string()),
            || None,
        );
        assert!(corrupt.is_err());

        // 4. Scoped key found -> returns parsed JSON and never queries unscoped key.
        let found = try_snapshot_ai_state_with(
            || Some("CC".repeat(32)),
            |key| {
                assert_eq!(key, format!("nostr_blue_ai_provider_state_{}", "cc".repeat(32)));
                SecretLookup::Found(r#"{"selected_provider_id":"routstr","routstr_api_key":"sk-c"}"#.to_string())
            },
            || None,
        )
        .expect("valid scoped secret should parse");
        assert_eq!(found["routstr_api_key"], "sk-c");

        // 5. NotFound -> returns pending vertical prefs (or Null when absent).
        let pending = try_snapshot_ai_state_with(
            || Some("dd".repeat(32)),
            |_| SecretLookup::NotFound,
            || Some(serde_json::json!({"selected_provider_id": "ppq"})),
        )
        .expect("not found with pending should preserve pending");
        assert_eq!(pending["selected_provider_id"], "ppq");

        let empty = try_snapshot_ai_state_with(
            || Some("ee".repeat(32)),
            |_| SecretLookup::NotFound,
            || None,
        )
        .expect("not found without pending returns Null");
        assert!(empty.is_null());
    }
}
