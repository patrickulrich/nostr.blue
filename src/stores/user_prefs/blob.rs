//! [`UserPrefsBlob`] — unified user preferences encrypted to self via the
//! main signer (async NIP-44).

use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::social::reactions_store::PreferredReaction;
#[cfg(feature = "ai_chat")]
use crate::stores::ui::ai_provider_store::AiProviderState;
use crate::stores::ui::settings_store::AppSettings;
use crate::stores::ui::sidebar_store::SidebarPreferencesData;
use crate::stores::user_prefs::apply::BlobSource;
use crate::stores::user_prefs::encrypt;
use crate::stores::user_prefs::save::{PendingSave, Queue};
use crate::stores::user_prefs::{BlobSlot, BoxFuture, PrefsBlob, MAIN_SLOT, SIDEBAR_SCHEMA_VERSION};

/// Wire-compatible AI credentials payload. Full builds deserialize directly into
/// `AiProviderState`; lean builds without `feature = "ai_chat"` retain the raw
/// JSON value so cross-device preference saves never clobber AI credentials.
#[cfg(feature = "ai_chat")]
pub type AiCredentialsField = AiProviderState;
#[cfg(not(feature = "ai_chat"))]
pub type AiCredentialsField = serde_json::Value;

/// Carries forward preference fields belonging to verticals disabled at compile
/// time (`ai_chat` / `mostro`) so saving `UserPrefsBlob` from a lean build
/// never erases data authored on a full build. Cleared on logout.
#[derive(Default)]
struct PreservedDisabledFields {
    #[cfg(not(feature = "ai_chat"))]
    ai_credentials: Option<serde_json::Value>,
    #[cfg(not(feature = "mostro"))]
    p2p_terms_accepted: Option<u32>,
    #[cfg(not(feature = "mostro"))]
    mostro_mnemonic: Option<String>,
}

static PRESERVED_DISABLED_FIELDS: LazyLock<Mutex<PreservedDisabledFields>> =
    LazyLock::new(|| Mutex::new(PreservedDisabledFields::default()));

/// Clear carry-forward fields retained for compile-time-disabled verticals.
pub fn clear_preserved_disabled_fields() {
    *PRESERVED_DISABLED_FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = PreservedDisabledFields::default();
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

    /// Unified 12/24-word BIP-39 Funds Recovery Phrase (deriving Cashu NUT-13
    /// seed, Cashu P2PK key, and Mostro trade keys). Encrypted at the blob level
    /// via NIP-44 to self; ALWAYS stripped by `sanitized_for_local_cache()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funds_mnemonic: Option<String>,

    /// Archived legacy Cashu P2PK private keys (hex) retained after wallet
    /// conversion so late-arriving NIP-61 nutzaps locked to previous pubkeys
    /// redeem transparently. Stripped from plaintext cache.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_cashu_p2pk_privkeys: Vec<String>,

    /// Archived legacy Cashu 64-byte wallet seeds (hex) retained after wallet
    /// conversion for fallback NUT-27/NUT-13 recovery. Stripped from plaintext cache.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_cashu_seeds: Vec<String>,

    /// Funds schema version (`1` = legacy, `2` = unified BIP-39 + seed-scoped DB).
    #[serde(default = "default_funds_schema_version")]
    pub funds_schema_version: u32,

    /// The Mostro BIP-39 mnemonic, backed up here so the Mostro identity
    /// survives a localStorage wipe and syncs across devices. Encrypted at
    /// the blob level via the **main signer** (NIP-44 to self) — NOT the
    /// Mostro identity key (which is derived from this mnemonic, so
    /// encrypting the mnemonic with it would be circular). Restored by
    /// [`PrefsBlob::apply`] when localStorage lacks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mostro_mnemonic: Option<String>,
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
            .field("reactions_len", &self.reactions.len())
            .field("ai_credentials", &"<redacted>")
            .field("notifications_checked_at", &self.notifications_checked_at)
            .field("app_terms_accepted", &self.app_terms_accepted)
            .field("cashu_terms_accepted", &self.cashu_terms_accepted)
            .field("p2p_terms_accepted", &self.p2p_terms_accepted)
            .field(
                "funds_mnemonic",
                &self.funds_mnemonic.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "legacy_cashu_p2pk_privkeys_len",
                &self.legacy_cashu_p2pk_privkeys.len(),
            )
            .field("legacy_cashu_seeds_len", &self.legacy_cashu_seeds.len())
            .field("funds_schema_version", &self.funds_schema_version)
            .field(
                "mostro_mnemonic",
                &self.mostro_mnemonic.as_ref().map(|_| "<redacted>"),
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
            reactions: Vec::new(),
            ai_credentials: AiCredentialsField::default(),
            notifications_checked_at: 0,
            app_terms_accepted: None,
            cashu_terms_accepted: None,
            p2p_terms_accepted: None,
            funds_mnemonic: None,
            legacy_cashu_p2pk_privkeys: Vec::new(),
            legacy_cashu_seeds: Vec::new(),
            funds_schema_version: default_funds_schema_version(),
            mostro_mnemonic: None,
        }
    }
}

impl UserPrefsBlob {
    /// Merge `remote` into `local`, returning the merged value.
    ///
    /// For `notifications_checked_at`, `app_terms_accepted`, and
    /// `funds_schema_version`, the maximum wins; archived legacy Cashu key
    /// lists are unioned so no archived recovery material is ever lost.
    pub fn merge(local: &Self, remote: &Self) -> Self {
        let mut merged = remote.clone();
        merged.notifications_checked_at =
            local.notifications_checked_at.max(remote.notifications_checked_at);
        merged.app_terms_accepted = match (local.app_terms_accepted, remote.app_terms_accepted) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        merged.funds_schema_version = local.funds_schema_version.max(remote.funds_schema_version);
        if merged.funds_mnemonic.is_none() {
            merged.funds_mnemonic = local.funds_mnemonic.clone();
        }
        for key in &local.legacy_cashu_p2pk_privkeys {
            if !merged
                .legacy_cashu_p2pk_privkeys
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(key))
            {
                merged.legacy_cashu_p2pk_privkeys.push(key.clone());
            }
        }
        for seed in &local.legacy_cashu_seeds {
            if !merged
                .legacy_cashu_seeds
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(seed))
            {
                merged.legacy_cashu_seeds.push(seed.clone());
            }
        }
        merged
    }
}

/// This blob's save queue (see [`super::save`]).
static QUEUE: Mutex<PendingSave<UserPrefsBlob>> = Mutex::new(PendingSave::new());

impl PrefsBlob for UserPrefsBlob {
    const SLOT: BlobSlot = MAIN_SLOT;

    /// Snapshot current GlobalSignals into a [`UserPrefsBlob`].
    fn snapshot() -> Self {
        let mut settings = crate::stores::settings_store::SETTINGS.read().clone();
        // Device-local Tor/SOCKS5 proxy never syncs onto Nostr relays.
        settings.proxy_url = None;
        let sidebar = SidebarPreferencesData {
            items_order: crate::stores::sidebar_store::SIDEBAR_ITEMS.read().clone(),
            items_per_page: *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read(),
            version: SIDEBAR_SCHEMA_VERSION,
        };
        let reactions = crate::stores::reactions_store::PREFERRED_REACTIONS.read().clone();
        let notifications_checked_at =
            *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read() as u64;
        // Back up the Mostro mnemonic (if keys are ready) and unified BIP-39
        // funds recovery phrase + archived legacy Cashu keys so everything
        // survives a storage wipe and syncs across devices (encrypted via NIP-44).
        #[cfg(feature = "mostro")]
        let mostro_mnemonic = crate::stores::mostro::try_get().map(|k| k.mnemonic.0.clone());
        #[cfg(not(feature = "mostro"))]
        let mostro_mnemonic = PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mostro_mnemonic
            .clone();
        let funds_mnemonic = crate::stores::onboarding::load_funds_mnemonic().map(|m| m.0.clone());
        let legacy_cashu_p2pk_privkeys = crate::stores::onboarding::load_legacy_cashu_p2pk_privkeys()
            .into_iter()
            .map(|k| k.0.clone())
            .collect();
        let legacy_cashu_seeds = crate::stores::onboarding::load_legacy_cashu_seeds_hex()
            .into_iter()
            .map(|s| s.0.clone())
            .collect();
        let funds_schema_version = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.read();
        let app_terms_accepted = *crate::stores::onboarding::APP_TERMS_ACCEPTED.read();

        Self {
            version: 1,
            settings,
            sidebar,
            reactions,
            ai_credentials: snapshot_ai_state(),
            notifications_checked_at,
            app_terms_accepted,
            cashu_terms_accepted: snapshot_cashu_terms(),
            p2p_terms_accepted: snapshot_p2p_terms(),
            funds_mnemonic,
            legacy_cashu_p2pk_privkeys,
            legacy_cashu_seeds,
            funds_schema_version,
            mostro_mnemonic,
        }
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

        // Sidebar.
        let sidebar = self.sidebar.clone();
        let sidebar_migrated = sidebar.migrate_to_v2();
        *crate::stores::sidebar_store::SIDEBAR_ITEMS.write() = sidebar_migrated.items_order;
        *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.write() = sidebar_migrated.items_per_page;

        // Reactions.
        if !self.reactions.is_empty() {
            *crate::stores::reactions_store::PREFERRED_REACTIONS.write() = self.reactions.clone();
        }

        // Notifications checked_at — take max.
        {
            let local = *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read();
            let remote = self.notifications_checked_at as i64;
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
        if let Some(_version) = self.cashu_terms_accepted {
            #[cfg(feature = "cashu")]
            {
                *crate::stores::cashu::TERMS_ACCEPTED.write() = Some(_version >= 1);
            }
        }
        if let Some(version) = self.p2p_terms_accepted {
            #[cfg(feature = "mostro")]
            {
                *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.write() = Some(version >= 1);
                *crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED.write() = Some(version);
            }
            #[cfg(not(feature = "mostro"))]
            if !matches!(source, BlobSource::Cache) {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .p2p_terms_accepted = Some(version);
            }
        }

        // Unified BIP-39 Funds Key & archived legacy Cashu keys — restore from
        // authoritative encrypted relay/live blob only (never from plaintext cache).
        if !matches!(source, BlobSource::Cache) {
            if let Some(ref remote_funds) = self.funds_mnemonic {
                let local_funds = crate::stores::onboarding::load_funds_mnemonic();
                if local_funds.as_deref() != Some(remote_funds.as_str())
                    && let Err(e) = crate::stores::onboarding::store_funds_mnemonic(remote_funds) {
                        log::warn!("apply (main): failed to restore funds mnemonic: {e}");
                    }
            }
            for legacy_pk in &self.legacy_cashu_p2pk_privkeys {
                let _ = crate::stores::onboarding::archive_legacy_cashu_keys(Some(legacy_pk), None);
            }
            for legacy_seed in &self.legacy_cashu_seeds {
                let _ =
                    crate::stores::onboarding::archive_legacy_cashu_keys(None, Some(legacy_seed));
            }
            let local_schema = *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek();
            if self.funds_schema_version > local_schema {
                crate::stores::onboarding::set_funds_schema_version(self.funds_schema_version);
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
            #[cfg(feature = "mostro")]
            {
                let local_mnemonic = crate::stores::mostro::keys::stored_mnemonic();
                if local_mnemonic.as_deref() != Some(remote_mnemonic.as_str()) {
                    // Surface the replacement: 'last relay write wins' can confuse a
                    // user who intentionally changed their Mostro identity locally
                    // (e.g. via import_mnemonic). Log so the change is traceable.
                    log::info!(
                        "apply (main): replacing local Mostro mnemonic with \
                         the value from the {:?} blob (cross-device / recovery sync)",
                        source
                    );
                    if let Err(e) = crate::stores::mostro::keys::restore_mnemonic(remote_mnemonic) {
                        log::warn!("apply (main): failed to restore Mostro mnemonic: {e}");
                    }
                }
            }
            #[cfg(not(feature = "mostro"))]
            {
                PRESERVED_DISABLED_FIELDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mostro_mnemonic = Some(remote_mnemonic.clone());
            }
        }

        // AI credentials — from an authoritative source only (the relay
        // blob, a live update), and only when the blob carries some: blobs
        // written before the snapshot read the real state hold the defaults,
        // and applying those would log a device with working keys out of
        // its AI providers. Not from the cached blob either: the local cache
        // is already the instant-UI source for this field, and a cached blob
        // older than a key the user has since changed would take it back.
        #[cfg(feature = "ai_chat")]
        if !matches!(source, BlobSource::Cache)
            && crate::stores::ui::ai_provider_store::has_credentials(&self.ai_credentials)
        {
            crate::stores::ui::ai_provider_store::apply_credentials(self.ai_credentials.clone());
        }
        #[cfg(not(feature = "ai_chat"))]
        if !matches!(source, BlobSource::Cache) && !self.ai_credentials.is_null() {
            PRESERVED_DISABLED_FIELDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ai_credentials = Some(self.ai_credentials.clone());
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
        copy.ai_credentials = AiCredentialsField::default();
        copy
    }

    fn queue() -> Queue<Self> {
        &QUEUE
    }
}

/// The actual AI provider state / credentials, from the local cache.
///
/// The snapshot used to write `AiProviderState::default()` here, so every
/// unified-blob save recorded "no custom providers, no keys" — a device
/// restoring from that blob would come up with the AI chat logged out.
/// Every write path keeps the cache current: the settings panels call
/// `cache_provider_state` before queuing a save.
#[cfg(feature = "ai_chat")]
fn snapshot_ai_state() -> AiCredentialsField {
    ai_state_from_cache(crate::stores::ui::ai_provider_store::load_cached_provider_state())
}

#[cfg(not(feature = "ai_chat"))]
fn snapshot_ai_state() -> AiCredentialsField {
    PRESERVED_DISABLED_FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ai_credentials
        .clone()
        .unwrap_or_default()
}

/// Pure: the cached AI state, or defaults when nothing is cached yet
/// (fresh install, storage unavailable, or post-logout — `logout` deletes
/// the key, so a logged-out snapshot can never carry stale credentials).
#[cfg(feature = "ai_chat")]
pub(crate) fn ai_state_from_cache(cached: Option<AiProviderState>) -> AiProviderState {
    cached.unwrap_or_default()
}

fn snapshot_cashu_terms() -> Option<u32> {
    #[cfg(feature = "cashu")]
    {
        if *crate::stores::cashu::TERMS_ACCEPTED.read() == Some(true) {
            return Some(1);
        }
    }
    None
}

fn snapshot_p2p_terms() -> Option<u32> {
    #[cfg(feature = "mostro")]
    {
        crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED
            .read()
            .filter(|_| {
                *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.read() == Some(true)
            })
    }
    #[cfg(not(feature = "mostro"))]
    {
        PRESERVED_DISABLED_FIELDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .p2p_terms_accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ai_chat")]
    #[test]
    fn ai_state_comes_from_the_cache_not_defaults() {
        use crate::stores::ui::ai_provider_store::{AiProviderKind, CustomAiProvider};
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
            mostro_mnemonic: Some("secret mostro words".to_string()),
            funds_mnemonic: Some("secret funds words".to_string()),
            legacy_cashu_p2pk_privkeys: vec!["aa".repeat(32)],
            legacy_cashu_seeds: vec!["bb".repeat(64)],
            app_terms_accepted: Some(1),
            funds_schema_version: 2,
            ..Default::default()
        };
        let sanitized = blob.sanitized_for_local_cache();
        assert!(sanitized.mostro_mnemonic.is_none());
        assert!(sanitized.funds_mnemonic.is_none());
        assert!(sanitized.legacy_cashu_p2pk_privkeys.is_empty());
        assert!(sanitized.legacy_cashu_seeds.is_empty());
        assert_eq!(sanitized.app_terms_accepted, Some(1));
        assert_eq!(sanitized.funds_schema_version, 2);
        let debug_str = format!("{blob:?}");
        assert!(!debug_str.contains("secret funds words"));
        assert!(!debug_str.contains("secret mostro words"));
    }
}
