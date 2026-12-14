//! [`UserPrefsBlob`] — unified user preferences encrypted to self via the
//! main signer (async NIP-44).

use std::sync::Mutex;

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::social::reactions_store::PreferredReaction;
use crate::stores::ui::ai_provider_store::AiProviderState;
use crate::stores::ui::settings_store::AppSettings;
use crate::stores::ui::sidebar_store::SidebarPreferencesData;
use crate::stores::user_prefs::apply::BlobSource;
use crate::stores::user_prefs::encrypt;
use crate::stores::user_prefs::save::{PendingSave, Queue};
use crate::stores::user_prefs::{BlobSlot, BoxFuture, PrefsBlob, MAIN_SLOT, SIDEBAR_SCHEMA_VERSION};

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
    pub ai_credentials: AiProviderState,

    /// Notification "checked at" timestamp (unix seconds). Monotonic —
    /// `max(remote, local)` merge on apply.
    #[serde(default)]
    pub notifications_checked_at: u64,

    /// Cashu wallet terms acceptance version (`Some(v)` if accepted).
    #[serde(default)]
    pub cashu_terms_accepted: Option<u32>,

    /// Mostro P2P terms acceptance version (`Some(v)` if accepted).
    #[serde(default)]
    pub p2p_terms_accepted: Option<u32>,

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

impl std::fmt::Debug for UserPrefsBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserPrefsBlob")
            .field("version", &self.version)
            .field("settings", &self.settings)
            .field("sidebar", &self.sidebar)
            .field("reactions_len", &self.reactions.len())
            .field("ai_credentials", &"<redacted>")
            .field("notifications_checked_at", &self.notifications_checked_at)
            .field("cashu_terms_accepted", &self.cashu_terms_accepted)
            .field("p2p_terms_accepted", &self.p2p_terms_accepted)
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
            ai_credentials: AiProviderState::default(),
            notifications_checked_at: 0,
            cashu_terms_accepted: None,
            p2p_terms_accepted: None,
            mostro_mnemonic: None,
        }
    }
}

impl UserPrefsBlob {
    /// Merge `remote` into `local`, returning the merged value.
    ///
    /// For `notifications_checked_at`, the maximum of local and remote wins
    /// (monotonic across devices). All other fields: remote wins (the event
    /// watermark in the SDK already ensures newer-wins at the event level;
    /// this is the field-level fallback).
    pub fn merge(local: &Self, remote: &Self) -> Self {
        let mut merged = remote.clone();
        merged.notifications_checked_at =
            local.notifications_checked_at.max(remote.notifications_checked_at);
        merged
    }
}

/// This blob's save queue (see [`super::save`]).
static QUEUE: Mutex<PendingSave<UserPrefsBlob>> = Mutex::new(PendingSave::new());

impl PrefsBlob for UserPrefsBlob {
    const SLOT: BlobSlot = MAIN_SLOT;

    /// Snapshot current GlobalSignals into a [`UserPrefsBlob`].
    fn snapshot() -> Self {
        let settings = crate::stores::settings_store::SETTINGS.read().clone();
        let sidebar = SidebarPreferencesData {
            items_order: crate::stores::sidebar_store::SIDEBAR_ITEMS.read().clone(),
            items_per_page: *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read(),
            version: SIDEBAR_SCHEMA_VERSION,
        };
        let reactions = crate::stores::reactions_store::PREFERRED_REACTIONS.read().clone();
        let notifications_checked_at =
            *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read() as u64;
        // Back up the Mostro mnemonic (if keys are ready) so the Mostro
        // identity survives a localStorage wipe and syncs across devices.
        let mostro_mnemonic = crate::stores::mostro::try_get().map(|k| k.mnemonic.0.clone());

        Self {
            version: 1,
            settings,
            sidebar,
            reactions,
            ai_credentials: snapshot_ai_state(),
            notifications_checked_at,
            cashu_terms_accepted: snapshot_cashu_terms(),
            p2p_terms_accepted: snapshot_p2p_terms(),
            mostro_mnemonic,
        }
    }

    /// Apply the unified blob to existing per-store GlobalSignals.
    ///
    /// This is the "wiring" that connects the unified blob to the UI. Each
    /// sub-field writes to the corresponding signal + handles side effects
    /// (theme apply, cache write, etc.).
    fn apply(&self, source: BlobSource) {
        // Settings + side effects.
        let settings = self.settings.clone();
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
                .read()
                .data()
                .write() = settings.blossom_servers.clone();
        }
        let _ = crate::platform::storage::set("nostr_blue_settings", &settings);
        *crate::stores::settings_store::SETTINGS.write() = settings;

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

        // Terms.
        if let Some(_version) = self.cashu_terms_accepted {
            #[cfg(feature = "cashu")]
            {
                *crate::stores::cashu::TERMS_ACCEPTED.write() = Some(_version >= 1);
            }
        }
        if let Some(version) = self.p2p_terms_accepted {
            *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.write() = Some(version >= 1);
            *crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED.write() = Some(version);
        }

        // Mostro mnemonic — restore from the (main-signer-encrypted) backup
        // when localStorage lacks it or differs. This is the cross-device /
        // cleared-storage recovery path: the main blob rehydrates the Mostro
        // identity, after which the Mostro blob + daemon restore can proceed
        // with the correct identity. `restore_mnemonic` preserves the existing
        // trade index (the daemon's LastTradeIndex syncs it during restore).
        if let Some(ref remote_mnemonic) = self.mostro_mnemonic {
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

        // AI credentials — from an authoritative source only (the relay
        // blob, a live update), and only when the blob carries some: blobs
        // written before the snapshot read the real state hold the defaults,
        // and applying those would log a device with working keys out of
        // its AI providers. Not from the cached blob either: the local cache
        // is already the instant-UI source for this field, and a cached blob
        // older than a key the user has since changed would take it back.
        if !matches!(source, BlobSource::Cache)
            && crate::stores::ui::ai_provider_store::has_credentials(&self.ai_credentials)
        {
            crate::stores::ui::ai_provider_store::apply_credentials(self.ai_credentials.clone());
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
        copy.ai_credentials = AiProviderState::default();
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
fn snapshot_ai_state() -> AiProviderState {
    ai_state_from_cache(
        crate::platform::storage::get::<AiProviderState>(
            crate::stores::ui::ai_provider_store::STORAGE_KEY,
        )
        .ok(),
    )
}

/// Pure: the cached AI state, or defaults when nothing is cached yet
/// (fresh install, storage unavailable, or post-logout — `logout` deletes
/// the key, so a logged-out snapshot can never carry stale credentials).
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
    crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED
        .read()
        .filter(|_| {
            *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.read() == Some(true)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
