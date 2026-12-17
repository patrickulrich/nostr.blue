use crate::platform::storage;
use crate::stores::blossom_store::BlossomServersStoreStoreExt;
use crate::stores::relay::wait_for_user_relays;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::{auth_store, blossom_store, nostr_client, theme_store};
/// NIP-78: Application Data Storage
/// Stores user settings on Nostr relays using kind 30078 events
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::{GlobalStore, Store};
use nostr_sdk::prelude::{Filter, FromBech32, Kind};
use serde::{Deserialize, Serialize};
use std::time::Duration;
/// localStorage key for settings cache
const SETTINGS_LOCAL_STORAGE_KEY: &str = "nostr_blue_settings";
/// Privacy policy for external Open Graph link previews.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkPreviewPolicy {
    /// Never auto-fetch previews; always require an explicit click.
    Never,
    /// Auto-fetch previews only for followed authors; click-to-load for strangers.
    #[default]
    FollowsOnly,
    /// Always auto-fetch link previews.
    Always,
}

/// Supported scripture traditions inside the unified `/faith` section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaithTradition {
    Bible,
    Quran,
}

impl FaithTradition {
    pub const ALL: &'static [Self] = &[Self::Bible, Self::Quran];

    pub fn id(self) -> &'static str {
        match self {
            Self::Bible => "bible",
            Self::Quran => "quran",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Bible => "Bible",
            Self::Quran => "Quran",
        }
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Bible => "Christian Scripture, study tools & verse fellowship",
            Self::Quran => "Noble Quran, Arabic recitation, translations & reflections",
        }
    }
}

/// Typography choice for the `/faith` scripture reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderFontFamily {
    #[default]
    Serif,
    Sans,
}

fn default_true() -> bool {
    true
}

fn default_reader_font_size() -> u8 {
    1
}

fn default_quran_display_mode() -> String {
    "translation".to_string()
}

fn default_faith_traditions() -> Vec<FaithTradition> {
    vec![FaithTradition::Bible]
}

/// Reader typography & display preferences synced across devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaithReaderPrefs {
    /// 0 = Compact, 1 = Standard (default), 2 = Large, 3 = Extra Large.
    #[serde(default = "default_reader_font_size")]
    pub font_size: u8,
    #[serde(default)]
    pub font_family: ReaderFontFamily,
    #[serde(default = "default_true")]
    pub show_verse_numbers: bool,
    #[serde(default = "default_true")]
    pub show_red_letter: bool,
    #[serde(default = "default_true")]
    pub show_community_highlights: bool,
    #[serde(default = "default_true")]
    pub auto_follow_audio: bool,
    /// `"arabic"` | `"translation"` | `"both"`.
    #[serde(default = "default_quran_display_mode")]
    pub quran_display_mode: String,
    /// Remembers whether the user last saved a highlight privately (encrypted)
    /// or publicly (NIP-84).
    #[serde(default)]
    pub default_highlight_private: bool,
}

impl Default for FaithReaderPrefs {
    fn default() -> Self {
        Self {
            font_size: default_reader_font_size(),
            font_family: ReaderFontFamily::Serif,
            show_verse_numbers: true,
            show_red_letter: true,
            show_community_highlights: true,
            auto_follow_audio: true,
            quran_display_mode: default_quran_display_mode(),
            default_highlight_private: false,
        }
    }
}

/// User configuration for the unified `/faith` section (Bible / Quran).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaithSettings {
    /// Whether `/faith` appears in navigation.
    #[serde(default)]
    pub enabled: bool,
    /// Set once the user explicitly configures Faith (via Welcome or Settings)
    /// so one-time legacy migration never overrides a deliberate off choice.
    #[serde(default)]
    pub configured: bool,
    /// Which faith tradition(s) the user enabled.
    #[serde(default = "default_faith_traditions")]
    pub traditions: Vec<FaithTradition>,
    /// Preferred landing tradition when multiple are enabled.
    #[serde(default)]
    pub primary_tradition: Option<FaithTradition>,
    /// Reader typography and study preferences.
    #[serde(default)]
    pub reader: FaithReaderPrefs,
}

impl Default for FaithSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            configured: false,
            traditions: default_faith_traditions(),
            primary_tradition: None,
            reader: FaithReaderPrefs::default(),
        }
    }
}

impl FaithSettings {
    pub fn is_active(&self) -> bool {
        self.enabled && !self.traditions.is_empty()
    }

    pub fn has(&self, tradition: FaithTradition) -> bool {
        self.traditions.contains(&tradition)
    }

    pub fn has_bible(&self) -> bool {
        self.has(FaithTradition::Bible)
    }

    pub fn has_quran(&self) -> bool {
        self.has(FaithTradition::Quran)
    }

    pub fn is_bible_only(&self) -> bool {
        self.has_bible() && !self.has_quran()
    }

    pub fn is_quran_only(&self) -> bool {
        self.has_quran() && !self.has_bible()
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn has_both(&self) -> bool {
        self.has_bible() && self.has_quran()
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn effective_primary(&self) -> FaithTradition {
        if let Some(p) = self.primary_tradition
            && self.traditions.contains(&p)
        {
            return p;
        }
        self.traditions
            .first()
            .copied()
            .unwrap_or(FaithTradition::Bible)
    }
}

/// App settings stored on Nostr via encrypted NIP-78 user preferences.
/// Note: Relay configuration is now stored via NIP-65 (kind 10002) and NIP-17 (kind 10050)
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Store)]
pub struct AppSettings {
    pub theme: String,
    #[serde(default)]
    pub blossom_servers: Vec<String>,
    #[serde(default)]
    pub sync_notifications: bool,
    #[serde(default)]
    pub payment_method_preference: String,
    #[serde(default = "default_mempool_endpoint")]
    pub mempool_endpoint: String,
    #[serde(default = "default_publish_client_tag")]
    pub publish_client_tag: bool,
    #[serde(default = "default_enable_negentropy_sync")]
    pub enable_negentropy_sync: bool,
    #[serde(default = "default_negentropy_sync_interval_minutes")]
    pub negentropy_sync_interval_minutes: u32,
    #[serde(default)]
    pub cashu_wallet_auto_load: bool,
    #[serde(default)]
    pub show_sensitive_content: bool,
    /// External link preview fetching policy (privacy control against IP leaks).
    #[serde(default)]
    pub link_preview_policy: LinkPreviewPolicy,
    /// Optional SOCKS5 / Tor proxy URL for native builds (e.g. `socks5h://127.0.0.1:9050`).
    #[serde(default)]
    pub proxy_url: Option<String>,
    /// Send a view receipt to each story's author when watching their
    /// stories. Off by default: publishing viewing activity is an explicit
    /// choice.
    #[serde(default)]
    pub story_view_receipts: bool,
    /// Workout distance/elevation/weight units: "auto", "metric", or
    /// "imperial". Auto resolves from the viewer's locale.
    #[serde(default)]
    pub workout_units: String,
    /// Display language override: `None` (legacy unset), `Some("auto")`, or an
    /// ISO-639-1 code (`"en"`, `"es"`, `"it"`, `"de"`, `"fr"`).
    #[serde(default)]
    pub locale: Option<String>,
    /// Enable Brainstorm Web-of-Trust ranking (ORE API & NIP-50 observer lens).
    #[serde(default = "default_enable_brainstorm_wot")]
    pub enable_brainstorm_wot: bool,
    /// Automatically mirror uploaded public media to backup Blossom servers
    /// via BUD-04 `/mirror` (only when using a local signer; never mirrors
    /// encrypted DM/MLS blobs).
    #[serde(default = "default_blossom_auto_mirror")]
    pub blossom_auto_mirror: bool,
    /// Unified `/faith` section settings (enabled state, tradition selections,
    /// and scripture reader preferences).
    #[serde(default)]
    pub faith: FaithSettings,
    #[serde(default)]
    pub maps: crate::stores::map_store::MapSettings,
    #[serde(default)]
    pub version: u32,
}
fn default_enable_brainstorm_wot() -> bool {
    true
}
fn default_blossom_auto_mirror() -> bool {
    true
}
fn default_mempool_endpoint() -> String {
    crate::services::mempool::DEFAULT_ENDPOINT.to_string()
}
fn default_publish_client_tag() -> bool {
    true
}

fn default_enable_negentropy_sync() -> bool {
    true
}

fn default_negentropy_sync_interval_minutes() -> u32 {
    5
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            blossom_servers: vec![blossom_store::DEFAULT_SERVER.to_string()],
            sync_notifications: false,
            payment_method_preference: "nwc_first".to_string(),
            mempool_endpoint: default_mempool_endpoint(),
            publish_client_tag: default_publish_client_tag(),
            enable_negentropy_sync: default_enable_negentropy_sync(),
            negentropy_sync_interval_minutes: default_negentropy_sync_interval_minutes(),
            cashu_wallet_auto_load: false,
            show_sensitive_content: false,
            link_preview_policy: LinkPreviewPolicy::FollowsOnly,
            proxy_url: None,
            story_view_receipts: false,
            workout_units: String::new(),
            locale: None,
            enable_brainstorm_wot: default_enable_brainstorm_wot(),
            blossom_auto_mirror: default_blossom_auto_mirror(),
            faith: FaithSettings::default(),
            maps: Default::default(),
            version: 7,
        }
    }
}
/// NIP-78 kind for arbitrary custom app data
const APP_DATA_KIND: u16 = 30078;
/// D tag identifier for nostr.blue settings
const SETTINGS_D_TAG: &str = "nostr.blue/settings";
/// Dedicated device-local storage key for the native SOCKS5/Tor proxy URL.
/// Never synced to relays via NIP-78 and never cleared on account logout.
const DEVICE_PROXY_URL_KEY: &str = "nostr_blue_device_proxy_url";

/// Load the device-local native SOCKS5/Tor proxy URL from local storage.
pub fn load_device_proxy_url() -> Option<String> {
    storage::get_string(DEVICE_PROXY_URL_KEY)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_device_proxy_url(proxy_url: Option<&str>) {
    match proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(spec) => {
            let _ = storage::set_string(DEVICE_PROXY_URL_KEY, spec);
        }
        None => {
            let _ = storage::delete(DEVICE_PROXY_URL_KEY);
        }
    }
}
/// Global settings state with per-field reactive lenses (`AppSettingsStoreExt`).
pub static SETTINGS: GlobalStore<AppSettings> = Global::new(AppSettings::default);
pub static SETTINGS_LOADING: GlobalSignal<bool> = Signal::global(|| false);
pub static SETTINGS_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// NIP-78 load-state machine for retry gating (mirrors sidebar/reactions pattern).
pub static SETTINGS_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);
pub static PUBLISH_CLIENT_TAG_SAVE_PENDING: GlobalSignal<Option<bool>> = Signal::global(|| None);

/// Apply a full [`AppSettings`] snapshot granularly through per-field store lenses
/// so only fields whose values actually changed dirty their subscribers.
pub fn apply_settings_granular(next: &AppSettings) {
    let store = SETTINGS.resolve();
    let cur = store.peek().clone();
    if cur.theme != next.theme {
        store.theme().set(next.theme.clone());
    }
    if cur.blossom_servers != next.blossom_servers {
        store.blossom_servers().set(next.blossom_servers.clone());
    }
    if cur.sync_notifications != next.sync_notifications {
        store.sync_notifications().set(next.sync_notifications);
    }
    if cur.payment_method_preference != next.payment_method_preference {
        store
            .payment_method_preference()
            .set(next.payment_method_preference.clone());
    }
    if cur.mempool_endpoint != next.mempool_endpoint {
        store.mempool_endpoint().set(next.mempool_endpoint.clone());
    }
    if cur.publish_client_tag != next.publish_client_tag {
        store.publish_client_tag().set(next.publish_client_tag);
    }
    if cur.enable_negentropy_sync != next.enable_negentropy_sync {
        store
            .enable_negentropy_sync()
            .set(next.enable_negentropy_sync);
    }
    if cur.negentropy_sync_interval_minutes != next.negentropy_sync_interval_minutes {
        store
            .negentropy_sync_interval_minutes()
            .set(next.negentropy_sync_interval_minutes);
    }
    if cur.cashu_wallet_auto_load != next.cashu_wallet_auto_load {
        store
            .cashu_wallet_auto_load()
            .set(next.cashu_wallet_auto_load);
    }
    if cur.show_sensitive_content != next.show_sensitive_content {
        store
            .show_sensitive_content()
            .set(next.show_sensitive_content);
    }
    if cur.link_preview_policy != next.link_preview_policy {
        store.link_preview_policy().set(next.link_preview_policy);
    }
    if cur.proxy_url != next.proxy_url {
        store.proxy_url().set(next.proxy_url.clone());
    }
    if cur.story_view_receipts != next.story_view_receipts {
        store.story_view_receipts().set(next.story_view_receipts);
    }
    if cur.workout_units != next.workout_units {
        store.workout_units().set(next.workout_units.clone());
    }
    if cur.locale != next.locale {
        store.locale().set(next.locale.clone());
    }
    if cur.enable_brainstorm_wot != next.enable_brainstorm_wot {
        store
            .enable_brainstorm_wot()
            .set(next.enable_brainstorm_wot);
    }
    if cur.blossom_auto_mirror != next.blossom_auto_mirror {
        store.blossom_auto_mirror().set(next.blossom_auto_mirror);
    }
    if cur.maps != next.maps {
        store.maps().set(next.maps.clone());
    }
    if cur.faith != next.faith {
        store.faith().set(next.faith.clone());
    }
    if cur.version != next.version {
        store.version().set(next.version);
    }
}
/// Load cached settings from localStorage (synchronous)
fn load_cached_settings() -> Option<AppSettings> {
    storage::get::<AppSettings>(SETTINGS_LOCAL_STORAGE_KEY).ok()
}
/// Save settings to localStorage cache
fn cache_settings(settings: &AppSettings) {
    let _ = storage::set(SETTINGS_LOCAL_STORAGE_KEY, settings);
}

async fn drain_publish_client_tag_queue() {
    if !auth_store::is_authenticated() || *SETTINGS_LOADING.read() {
        return;
    }

    SETTINGS_LOADING.write().clone_from(&true);
    SETTINGS_ERROR.write().clone_from(&None);

    loop {
        let next_enabled = {
            let pending = PUBLISH_CLIENT_TAG_SAVE_PENDING.read();
            pending.as_ref().copied()
        };
        let Some(next_enabled) = next_enabled else {
            break;
        };
        let settings_to_save = {
            SETTINGS.resolve().publish_client_tag().set(next_enabled);
            SETTINGS.peek().clone()
        };
        cache_settings(&settings_to_save);

        if let Err(e) = save_settings(&settings_to_save).await {
            log::warn!("Failed to persist client tag setting to Nostr: {}", e);
            SETTINGS_ERROR.write().clone_from(&Some(e));
            break;
        } else {
            SETTINGS_ERROR.write().clone_from(&None);
            let mut pending = PUBLISH_CLIENT_TAG_SAVE_PENDING.write();
            if pending.as_ref() == Some(&next_enabled) {
                pending.take();
            }
        }
    }

    SETTINGS_LOADING.write().clone_from(&false);
}
fn detect_legacy_faith_traditions() -> Vec<FaithTradition> {
    let mut detected = Vec::new();
    let has_bible_favs = storage::get::<Vec<String>>("nostr_blue_bible_favorite_translations")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let has_quran_favs = storage::get::<Vec<String>>("nostr_blue_quran_favorite_editions")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if has_bible_favs {
        detected.push(FaithTradition::Bible);
    }
    if has_quran_favs {
        detected.push(FaithTradition::Quran);
    }
    detected
}

/// Initialize settings from localStorage cache (synchronous, for instant UI)
/// Call this during app init BEFORE async client initialization
pub fn init_settings_from_cache() {
    let mut device_proxy = load_device_proxy_url();
    match load_cached_settings() {
        Some(mut cached) => {
            log::info!("Initialized settings from localStorage cache");
            // One-time migration: promote legacy proxy_url stored inside the
            // account settings blob into the dedicated device-local key.
            if device_proxy.is_none()
                && let Some(legacy_proxy) = cached
                    .proxy_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                save_device_proxy_url(Some(legacy_proxy));
                device_proxy = Some(legacy_proxy.to_string());
            }
            if !cached.faith.configured && !cached.faith.enabled {
                let legacy = detect_legacy_faith_traditions();
                if !legacy.is_empty() {
                    cached.faith.enabled = true;
                    cached.faith.configured = true;
                    cached.faith.primary_tradition = legacy.first().copied();
                    cached.faith.traditions = legacy;
                    cache_settings(&cached);
                }
            }
            cached.proxy_url = device_proxy.clone();
            if let Err(e) = crate::platform::http::set_http_proxy(device_proxy.as_deref()) {
                log::error!("Failed to initialize HTTP proxy (failing closed): {e}");
            }
            crate::stores::nostr_client::set_proxy_mirror(device_proxy);
            apply_settings_granular(&cached);
            *SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        }
        None => {
            log::debug!("No settings cache found or failed to parse");
            if device_proxy.is_some() {
                if let Err(e) = crate::platform::http::set_http_proxy(device_proxy.as_deref()) {
                    log::error!("Failed to initialize HTTP proxy (failing closed): {e}");
                }
                crate::stores::nostr_client::set_proxy_mirror(device_proxy.clone());
                SETTINGS.resolve().proxy_url().set(device_proxy);
            }
            let legacy = detect_legacy_faith_traditions();
            if !legacy.is_empty() {
                let mut migrated = SETTINGS.peek().clone();
                migrated.faith.enabled = true;
                migrated.faith.configured = true;
                migrated.faith.primary_tradition = legacy.first().copied();
                migrated.faith.traditions = legacy;
                cache_settings(&migrated);
                apply_settings_granular(&migrated);
            }
            *SETTINGS_STATE.write() = Nip78LoadState::Pending;
        }
    }
}
/// Load settings from the legacy `nostr.blue/settings` event (NIP-78).
///
/// A migration fallback, not a second source: `user_prefs::migration`
/// calls it only when the unified `nostr.blue/prefs` blob was not applied,
/// so it never runs alongside the blob it would otherwise race.
pub async fn load_settings() -> Result<(), String> {
    log::info!("Loading settings from Nostr (NIP-78)...");
    SETTINGS_LOADING.write().clone_from(&true);
    SETTINGS_ERROR.write().clone_from(&None);
    *SETTINGS_STATE.write() = Nip78LoadState::Loading;
    let generation = auth_store::session_generation();
    if !auth_store::is_authenticated() {
        log::info!("Not authenticated, using local settings");
        SETTINGS_LOADING.write().clone_from(&false);
        *SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        drain_publish_client_tag_queue().await;
        return Ok(());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey_str = auth_store::AUTH_STATE.read()
        .pubkey
        .clone()
        .ok_or("No pubkey")?;
    let pubkey = nostr::key::PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| nostr::key::PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(SETTINGS_D_TAG)
        .limit(1);
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "settings_store::load_settings",
    )
    .await;
    nostr_client::ensure_relays_ready(&client).await;
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("Settings load: session changed during fetch, not applying");
        SETTINGS_LOADING.write().clone_from(&false);
        return Ok(());
    }
    match fetched {
        Ok(Some(event)) => {
            log::info!("Found settings event: {}", event.id);
            match serde_json::from_str::<AppSettings>(&event.content) {
                Ok(mut settings) => {
                    // Proxy configuration is strictly device-local; never let a
                    // synced NIP-78 settings event overwrite or clear it.
                    settings.proxy_url = load_device_proxy_url();
                    log::info!("Loaded settings from Nostr: {:?}", settings);
                    let theme = match settings.theme.as_str() {
                        "light" => theme_store::Theme::Light,
                        "dark" => theme_store::Theme::Dark,
                        _ => theme_store::Theme::System,
                    };
                    theme_store::set_theme_internal(theme);
                    crate::stores::ui::i18n::apply_locale_from_settings(settings.locale.as_deref());
                    if !settings.blossom_servers.is_empty() {
                        *blossom_store::BLOSSOM_SERVERS.resolve().data().write() =
                            settings.blossom_servers.clone();
                    }
                    cache_settings(&settings);
                    apply_settings_granular(&settings);
                    SETTINGS_LOADING.write().clone_from(&false);
                    *SETTINGS_STATE.write() = Nip78LoadState::Loaded;
                    drain_publish_client_tag_queue().await;
                    return Ok(());
                }
                Err(e) => {
                    log::warn!("Failed to parse settings: {}", e);
                    SETTINGS_ERROR
                        .write()
                        .clone_from(&Some(format!("Parse error: {}", e)));
                }
            }
        }
        Ok(None) => {
            log::info!("No settings found on Nostr, using defaults");
        }
        Err(e) => {
            log::warn!("Failed to fetch settings: {}", e);
            SETTINGS_ERROR
                .write()
                .clone_from(&Some(format!("Fetch error: {}", e)));
        }
    }
    // No settings event found or parse/fetch error. Distinguish "user relays
    // not applied" (Failed → eligible for retry) from "genuinely no settings"
    // (LoadedDefaults). This prevents a premature fetch against bootstrap
    // relays from permanently baking in defaults.
    *SETTINGS_STATE.write() = if !*USER_RELAYS_APPLIED.peek() {
        Nip78LoadState::Failed("User relays not applied, retry needed".into())
    } else {
        Nip78LoadState::LoadedDefaults
    };
    SETTINGS_LOADING.write().clone_from(&false);
    drain_publish_client_tag_queue().await;
    Ok(())
}
/// Save settings via the encrypted unified NIP-78 user preferences blob
/// (no plaintext kind-30078 dual-publish).
pub async fn save_settings(settings: &AppSettings) -> Result<(), String> {
    log::info!("Saving settings via encrypted NIP-78 preferences...");
    if !auth_store::is_authenticated() {
        log::info!("Not authenticated, skipping Nostr sync");
        return Ok(());
    }
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let mut settings_to_save = settings.clone();
    settings_to_save.blossom_servers = blossom_store::BLOSSOM_SERVERS.resolve().data().read().clone();
    cache_settings(&settings_to_save);
    // Write the store granularly FIRST, then enqueue the encrypted unified-blob
    // sidecar so `UserPrefsBlob::snapshot` reads the updated `SETTINGS`.
    apply_settings_granular(&settings_to_save);
    crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    Ok(())
}
/// Apply one change to the settings and save them.
///
/// Only the fields mutated by `change` dirty their subscribers via
/// [`apply_settings_granular`]. `label` names the change in the error log.
pub async fn update_and_publish(label: &str, change: impl FnOnce(&mut AppSettings)) {
    let mut settings = SETTINGS.peek().clone();
    change(&mut settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save {label}: {e}");
    }
}

/// Update theme and save to Nostr
#[cfg(feature = "web")]
pub async fn update_theme(theme: theme_store::Theme) {
    theme_store::set_theme_internal(theme);
    update_and_publish("the theme setting", |settings| {
        settings.theme = match theme {
            theme_store::Theme::Light => "light".to_string(),
            theme_store::Theme::Dark => "dark".to_string(),
            theme_store::Theme::System => "system".to_string(),
        };
    })
    .await;
}

/// Update notification sync setting and save to Nostr
pub async fn update_notification_sync(enabled: bool) {
    update_and_publish("the notification sync setting", |settings| {
        settings.sync_notifications = enabled;
    })
    .await;
}

/// Update payment method preference and save to Nostr
pub async fn update_payment_method_preference(preference: String) {
    update_and_publish("the payment method preference", |settings| {
        settings.payment_method_preference = preference;
    })
    .await;
}

/// Update client tag publishing setting and save to Nostr
pub async fn update_publish_client_tag(enabled: bool) {
    SETTINGS.resolve().publish_client_tag().set(enabled);
    let settings = SETTINGS.peek().clone();
    cache_settings(&settings);
    PUBLISH_CLIENT_TAG_SAVE_PENDING.write().replace(enabled);
    if !auth_store::is_authenticated() {
        return;
    }
    drain_publish_client_tag_queue().await;
}

/// Update Brainstorm Web-of-Trust enrichment enabled setting and save to Nostr.
pub async fn update_brainstorm_wot_enabled(enabled: bool) {
    update_and_publish("the Brainstorm Web-of-Trust setting", |settings| {
        settings.enable_brainstorm_wot = enabled;
    })
    .await;
}

/// Update negentropy sync enabled setting and save to Nostr
pub async fn update_negentropy_sync_enabled(enabled: bool) {
    update_and_publish("the negentropy sync setting", |settings| {
        settings.enable_negentropy_sync = enabled;
    })
    .await;
}

/// Update negentropy sync interval setting and save to Nostr
pub async fn update_negentropy_sync_interval_minutes(interval_minutes: u32) {
    update_and_publish("the negentropy sync interval setting", |settings| {
        settings.negentropy_sync_interval_minutes = interval_minutes.clamp(1, 1440);
    })
    .await;
}

/// Update workout units setting ("auto" | "metric" | "imperial") and save
pub async fn update_workout_units(units: String) {
    let units = match units.as_str() {
        "metric" => "metric".to_string(),
        "imperial" => "imperial".to_string(),
        _ => "auto".to_string(),
    };
    update_and_publish("the workout units setting", move |settings| {
        settings.workout_units = units;
    })
    .await;
}

/// Update display locale preference (`"auto"` or ISO-639-1 code) and save.
pub async fn update_locale(locale: Option<String>) {
    SETTINGS.resolve().locale().set(locale);
    let settings = SETTINGS.peek().clone();
    cache_settings(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save the locale setting: {e}");
    }
}

/// Get current mempool endpoint (returns default if empty)
pub fn get_mempool_endpoint() -> String {
    let endpoint = SETTINGS.resolve().mempool_endpoint().read().clone();
    if endpoint.is_empty() {
        default_mempool_endpoint()
    } else {
        endpoint
    }
}

/// Get the canonical external origin for links shared outside the app.
pub fn get_canonical_external_origin() -> String {
    #[cfg(feature = "web")]
    {
        web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .filter(|origin| !origin.is_empty())
            .unwrap_or_else(|| "https://nostr.blue".to_string())
    }
    #[cfg(not(feature = "web"))]
    {
        "https://nostr.blue".to_string()
    }
}
/// Update mempool endpoint and save to Nostr
pub async fn update_mempool_endpoint(endpoint: String) {
    update_and_publish("the mempool endpoint", |settings| {
        settings.mempool_endpoint = if endpoint.is_empty() {
            default_mempool_endpoint()
        } else {
            endpoint.trim_end_matches('/').to_string()
        };
    })
    .await;
}
/// Reset mempool endpoint to default
pub async fn reset_mempool_endpoint() {
    update_mempool_endpoint(default_mempool_endpoint()).await;
}
/// Update Cashu wallet auto-load setting and save to Nostr
#[cfg(feature = "cashu")]
pub async fn update_cashu_wallet_auto_load(enabled: bool) {
    SETTINGS.resolve().cashu_wallet_auto_load().set(enabled);
    let settings = SETTINGS.peek().clone();
    if let Err(e) = save_settings(&settings).await {
        log::warn!(
            "Failed to persist Cashu wallet auto-load setting to Nostr: {}",
            e
        );
        cache_settings(&settings);
    }
}

pub async fn update_show_sensitive_content(enabled: bool) {
    update_and_publish("the sensitive-content setting", |settings| {
        settings.show_sensitive_content = enabled;
    })
    .await;
}

pub async fn update_story_view_receipts(enabled: bool) {
    update_and_publish("the story view-receipt setting", |settings| {
        settings.story_view_receipts = enabled;
    })
    .await;
}

pub async fn update_blossom_auto_mirror(enabled: bool) {
    update_and_publish("the Blossom auto-mirror setting", |settings| {
        settings.blossom_auto_mirror = enabled;
    })
    .await;
}

pub async fn update_maps(change: impl FnOnce(&mut crate::stores::map_store::MapSettings)) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.maps);
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Map preference sync failed: {err}");
    }
}

/// Update unified `/faith` settings, persisting immediately to local cache (even
/// for guests) and enqueueing encrypted NIP-78 sync when signed in.
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn update_faith_settings(mut faith: FaithSettings) {
    faith.configured = true;
    // Deduplicate traditions while preserving order.
    let mut deduped = Vec::new();
    for t in faith.traditions {
        if !deduped.contains(&t) {
            deduped.push(t);
        }
    }
    faith.traditions = deduped;
    if faith.traditions.is_empty() {
        faith.enabled = false;
    }
    if let Some(primary) = faith.primary_tradition
        && !faith.traditions.contains(&primary)
    {
        faith.primary_tradition = faith.traditions.first().copied();
    }
    let mut settings = SETTINGS.peek().clone();
    settings.faith = faith;
    cache_settings(&settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save the Faith settings: {e}");
    }
}

/// Update only the reader typography/display preferences inside `/faith`.
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn update_faith_reader_prefs(reader: FaithReaderPrefs) {
    let mut settings = SETTINGS.peek().clone();
    settings.faith.reader = reader;
    cache_settings(&settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save Faith reader preferences: {e}");
    }
}

/// Enable `/faith` with the given tradition(s) in one call (used by Welcome &
/// quick-enable banners).
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn enable_faith_with_traditions(traditions: Vec<FaithTradition>) {
    let mut faith = SETTINGS.peek().faith.clone();
    let list = if traditions.is_empty() {
        vec![FaithTradition::Bible]
    } else {
        traditions
    };
    faith.enabled = true;
    faith.configured = true;
    faith.primary_tradition = list.first().copied();
    faith.traditions = list;
    update_faith_settings(faith).await;
}

/// Update link-preview auto-fetch privacy policy (Never / FollowsOnly / Always).
pub async fn update_link_preview_policy(policy: LinkPreviewPolicy) {
    update_and_publish("the link-preview privacy policy", |settings| {
        settings.link_preview_policy = policy;
    })
    .await;
}

/// Return the configured native SOCKS5/Tor proxy URL (untracked peek).
#[cfg(not(target_arch = "wasm32"))]
pub fn get_proxy_url() -> Option<String> {
    SETTINGS
        .peek()
        .proxy_url
        .as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(load_device_proxy_url)
}

/// Update the device-local native SOCKS5/Tor proxy URL, applying it to HTTP
/// clients, the Nostr relay pool, NWC, NIP-46 remote signers, and Cashu mints.
/// Pass `None` or an empty string to disable. Never published to Nostr relays.
pub async fn update_proxy_url(proxy_url: Option<String>) -> Result<(), String> {
    let cleaned = proxy_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(ref spec) = cleaned
        && crate::stores::nostr_client::parse_proxy_config(spec).is_none()
    {
        return Err(
            "Invalid proxy address. Use host:port, socks5h://127.0.0.1:9050, or onion://127.0.0.1:9050."
                .to_string(),
        );
    }
    crate::platform::http::set_http_proxy(cleaned.as_deref())?;
    crate::stores::nostr_client::set_proxy_mirror(cleaned.clone());
    save_device_proxy_url(cleaned.as_deref());
    SETTINGS.resolve().proxy_url().set(cleaned);
    crate::stores::nostr_client::apply_proxy_change().await?;
    if let Err(e) = crate::stores::nwc_store::reapply_proxy().await {
        log::warn!("Failed to reapply proxy to NWC wallet transport: {e}");
    }
    if let Err(e) = crate::stores::auth_store::reapply_proxy_to_remote_signer().await {
        log::warn!("Failed to reapply proxy to NIP-46 remote signer: {e}");
    }
    #[cfg(all(feature = "cashu", not(target_arch = "wasm32")))]
    if let Err(e) = crate::stores::cashu_cdk_bridge::reapply_proxy().await {
        log::warn!("Failed to apply updated proxy to Cashu wallet repository: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::AppSettings;

    #[test]
    fn publish_client_tag_defaults_to_true_when_missing() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"system","version":5}"#).expect("valid settings");
        assert!(settings.publish_client_tag);
    }

    #[test]
    fn negentropy_sync_defaults_when_missing() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"system","version":6}"#).expect("valid settings");
        assert!(settings.enable_negentropy_sync);
        assert_eq!(settings.negentropy_sync_interval_minutes, 5);
    }

    #[test]
    fn locale_defaults_to_none_on_legacy_v7_blob() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"dark","version":7}"#).expect("valid v7 settings");
        assert_eq!(settings.locale, None);
        let with_locale: AppSettings = serde_json::from_str(
            r#"{"theme":"dark","locale":"es","version":7}"#,
        )
        .expect("valid v7 settings with locale");
        assert_eq!(with_locale.locale.as_deref(), Some("es"));
        assert!(with_locale.enable_brainstorm_wot);
        assert!(!with_locale.faith.enabled);
        assert_eq!(with_locale.faith.traditions, vec![super::FaithTradition::Bible]);
    }

    #[test]
    fn faith_settings_helpers_distinguish_single_and_multi_traditions() {
        use super::{FaithSettings, FaithTradition};
        let bible_only = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Bible],
            ..Default::default()
        };
        assert!(bible_only.is_active());
        assert!(bible_only.is_bible_only());
        assert!(!bible_only.is_quran_only());
        assert!(!bible_only.has_both());
        assert_eq!(bible_only.effective_primary(), FaithTradition::Bible);

        let quran_only = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Quran],
            ..Default::default()
        };
        assert!(quran_only.is_quran_only());
        assert_eq!(quran_only.effective_primary(), FaithTradition::Quran);

        let both = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Bible, FaithTradition::Quran],
            primary_tradition: Some(FaithTradition::Quran),
            ..Default::default()
        };
        assert!(both.has_both());
        assert!(!both.is_bible_only());
        assert!(!both.is_quran_only());
        assert_eq!(both.effective_primary(), FaithTradition::Quran);
    }
}
