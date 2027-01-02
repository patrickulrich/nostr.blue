//! App-wide persisted internationalization (i18n) with lazy locale catalogs.
//!
//! English (`en`) is compiled in as the canonical zero-latency fallback table.
//! All non-English locale catalogs (`es`, `it`, `de`, `fr`, `ar`, `pt`, `ja`)
//! live under `assets/locales/<code>.json` and are loaded lazily on demand via
//! Dioxus `asset!()` URLs (registered at startup in `lifecycle_wiring.rs`),
//! keeping the main WASM bundle lean while supporting full LTR and RTL scripts.
//!
//! Locale resolution priority:
//! 1. Explicit user preference persisted in `platform::storage` (`"nostr_blue_locale"`)
//!    and synced via NIP-78 `AppSettings.locale` (`"en"|"es"|"it"|"de"|"fr"|"ar"|"pt"|"ja"` or `"auto"`).
//! 2. System/platform locale auto-detection:
//!    - Web: `navigator.languages` (falling back to `navigator.language`)
//!    - Android: `java.util.Locale.getDefault().getLanguage()` via JNI
//!    - Desktop: `LC_ALL` → `LC_MESSAGES` → `LANG`
//! 3. English fallback.

use crate::platform::storage;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, RwLock};

const LOCALE_STORAGE_KEY: &str = "nostr_blue_locale";
const AUTO_LOCALE_VALUE: &str = "auto";

/// Supported display locales.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Locale {
    En,
    Es,
    It,
    De,
    Fr,
    Ar,
    Pt,
    Ja,
}

impl Locale {
    /// All supported locales in display order.
    pub const ALL: [Locale; 8] = [
        Locale::En,
        Locale::Es,
        Locale::It,
        Locale::De,
        Locale::Fr,
        Locale::Ar,
        Locale::Pt,
        Locale::Ja,
    ];

    /// ISO-639-1 language code.
    pub const fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Es => "es",
            Locale::It => "it",
            Locale::De => "de",
            Locale::Fr => "fr",
            Locale::Ar => "ar",
            Locale::Pt => "pt",
            Locale::Ja => "ja",
        }
    }

    /// Whether this locale uses right-to-left script direction.
    pub fn is_rtl(self) -> bool {
        is_rtl_language_code(self.code())
    }

    /// HTML `dir` attribute value (`"rtl"` or `"ltr"`).
    pub fn text_dir(self) -> &'static str {
        if self.is_rtl() {
            "rtl"
        } else {
            "ltr"
        }
    }

    /// Native display name for the language picker.
    pub const fn display_name(self) -> &'static str {
        match self {
            Locale::En => "English",
            Locale::Es => "Español",
            Locale::It => "Italiano",
            Locale::De => "Deutsch",
            Locale::Fr => "Français",
            Locale::Ar => "العربية",
            Locale::Pt => "Português",
            Locale::Ja => "日本語",
        }
    }

    /// Parse a BCP-47 or POSIX locale tag (e.g. `"es"`, `"es-MX"`, `"ar-SA"`, `"de_DE.UTF-8"`).
    /// Returns `None` if the tag is empty, `"auto"`, `"C"`, `"POSIX"`, or unsupported.
    pub fn parse_code(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let without_encoding = trimmed.split(['.', '@']).next().unwrap_or("");
        let primary = without_encoding
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match primary.as_str() {
            "en" => Some(Locale::En),
            "es" => Some(Locale::Es),
            "it" => Some(Locale::It),
            "de" => Some(Locale::De),
            "fr" => Some(Locale::Fr),
            "ar" => Some(Locale::Ar),
            "pt" => Some(Locale::Pt),
            "ja" => Some(Locale::Ja),
            _ => None,
        }
    }

    /// Parse a locale string, falling back to `Locale::En`.
    #[cfg(test)]
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        Self::parse_code(s).unwrap_or(Locale::En)
    }

    /// Check if a language code or BCP-47 tag matches this locale.
    #[cfg(test)]
    pub fn matches(&self, lang: &str) -> bool {
        Self::parse_code(lang) == Some(*self)
    }
}

/// Global active locale used by `tr(...)`. Defaults to English until `init_locale()` runs.
pub static ACTIVE_LOCALE: GlobalSignal<Locale> = Signal::global(|| Locale::En);

/// Explicit user language override (`None` means follow system/browser locale).
pub static LOCALE_OVERRIDE: GlobalSignal<Option<Locale>> = Signal::global(|| None);

/// Version bumped whenever a lazy non-English locale catalog finishes loading,
/// causing reactive `tr(...)` readers to re-render with translated strings.
pub static LOCALE_CATALOG_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// Bounded exponential backoff for failed lazy locale catalog loads so a
/// missing or unreachable catalog asset never triggers a network retry storm
/// on every `tr()` render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocaleLoadBackoff {
    consecutive_failures: u32,
    next_retry_at_ms: u64,
}

const LOCALE_BACKOFF_INITIAL_MS: u64 = 2_000;
const LOCALE_BACKOFF_MAX_MS: u64 = 5 * 60 * 1_000;

static LOCALE_ASSET_URLS: LazyLock<Mutex<HashMap<Locale, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOADED_CATALOGS: LazyLock<RwLock<HashMap<Locale, HashMap<String, String>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static LOADING_LOCALES: LazyLock<Mutex<HashSet<Locale>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static FAILED_LOCALE_LOADS: LazyLock<Mutex<HashMap<Locale, LocaleLoadBackoff>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn locale_retry_delay_ms(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let shift = consecutive_failures.saturating_sub(1).min(16);
    LOCALE_BACKOFF_INITIAL_MS
        .saturating_mul(1u64 << shift)
        .min(LOCALE_BACKOFF_MAX_MS)
}

fn should_defer_locale_load(state: Option<LocaleLoadBackoff>, now_ms: u64) -> bool {
    state.is_some_and(|s| now_ms < s.next_retry_at_ms)
}

fn next_locale_load_backoff(prev: Option<LocaleLoadBackoff>, now_ms: u64) -> LocaleLoadBackoff {
    let consecutive_failures = prev
        .map(|s| s.consecutive_failures.saturating_add(1))
        .unwrap_or(1);
    let delay = locale_retry_delay_ms(consecutive_failures);
    LocaleLoadBackoff {
        consecutive_failures,
        next_retry_at_ms: now_ms.saturating_add(delay),
    }
}

fn record_locale_load_failure(locale: Locale, now_ms: u64) {
    let mut failed = FAILED_LOCALE_LOADS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev = failed.get(&locale).copied();
    failed.insert(locale, next_locale_load_backoff(prev, now_ms));
}

fn clear_locale_load_failure(locale: Locale) {
    FAILED_LOCALE_LOADS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&locale);
}

/// Register the hashed Dioxus `asset!()` URL for a non-English locale JSON catalog.
pub fn register_locale_asset_url(locale: Locale, url: String) {
    if locale == Locale::En {
        return;
    }
    LOCALE_ASSET_URLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(locale, url);
    clear_locale_load_failure(locale);
}

fn locale_asset_url(locale: Locale) -> String {
    LOCALE_ASSET_URLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&locale)
        .cloned()
        .unwrap_or_else(|| format!("/assets/locales/{}.json", locale.code()))
}

/// Lazily fetch and cache the JSON catalog for a non-English locale.
/// Safe to call repeatedly; concurrent loads are deduplicated and failed loads
/// back off exponentially so repeated `tr()` renders never spam fetches.
pub fn ensure_locale_loaded(locale: Locale) {
    if locale == Locale::En {
        return;
    }
    if LOADED_CATALOGS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&locale)
    {
        return;
    }
    let now_ms = crate::platform::timestamp::now_millis();
    {
        let failed = FAILED_LOCALE_LOADS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if should_defer_locale_load(failed.get(&locale).copied(), now_ms) {
            return;
        }
    }
    {
        let mut inflight = LOADING_LOCALES.lock().unwrap_or_else(|e| e.into_inner());
        if !inflight.insert(locale) {
            return;
        }
    }
    let url = locale_asset_url(locale);
    crate::platform::spawn::spawn_forever_catch_unwind("i18n_load_locale", async move {
        struct Guard {
            locale: Locale,
            succeeded: bool,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                // Record backoff BEFORE releasing `LOADING_LOCALES` so no render
                // thread can observe an unguarded window between failure and backoff.
                if !self.succeeded {
                    record_locale_load_failure(self.locale, crate::platform::timestamp::now_millis());
                }
                LOADING_LOCALES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&self.locale);
            }
        }
        let mut guard = Guard {
            locale,
            succeeded: false,
        };
        match crate::platform::dom::read_bundled_text_asset(&url).await {
            Ok(json) => match serde_json::from_str::<HashMap<String, String>>(&json) {
                Ok(parsed) => {
                    LOADED_CATALOGS
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(locale, parsed);
                    clear_locale_load_failure(locale);
                    guard.succeeded = true;
                    if dioxus::core::Runtime::try_current().is_some() {
                        *LOCALE_CATALOG_VERSION.write() += 1;
                    }
                }
                Err(e) => {
                    log::warn!("Failed to parse locale catalog {} ({}): {}", locale.code(), url, e);
                }
            },
            Err(e) => {
                log::warn!("Failed to load locale catalog {} ({}): {}", locale.code(), url, e);
            }
        }
    });
}

/// Detect the best supported locale from a prioritized list of BCP-47 / POSIX language tags.
pub fn resolve_locale_from_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> Locale {
    for tag in tags {
        if let Some(locale) = Locale::parse_code(tag) {
            return locale;
        }
    }
    Locale::En
}

/// Detect the current platform/system locale without mutating global signals.
pub fn detect_system_locale() -> Locale {
    #[cfg(feature = "web")]
    {
        if let Some(window) = web_sys::window() {
            let navigator = window.navigator();
            let mut tags: Vec<String> = Vec::new();
            for lang in navigator.languages().iter() {
                if let Some(s) = lang.as_string() {
                    tags.push(s);
                }
            }
            if tags.is_empty()
                && let Some(language) = navigator.language() {
                    tags.push(language);
                }
            return resolve_locale_from_tags(tags.iter().map(String::as_str));
        }
        Locale::En
    }
    #[cfg(feature = "mobile_platform")]
    {
        let lang = crate::platform::android_jni::system_locale_language();
        resolve_locale_from_tags(lang.as_deref())
    }
    #[cfg(all(feature = "native", not(feature = "mobile_platform")))]
    {
        let candidates: Vec<String> = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|var| std::env::var(var).ok())
            .filter(|v| !v.trim().is_empty())
            .collect();
        resolve_locale_from_tags(candidates.iter().map(String::as_str))
    }
}

/// Initialize the active locale at app startup.
///
/// Honors any saved explicit user preference in local storage (or cached `SETTINGS`),
/// otherwise auto-detects from the platform locale.
pub fn init_locale() {
    let stored = storage::get_string(LOCALE_STORAGE_KEY).or_else(|| {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .locale
            .clone()
    });
    let explicit = stored.as_deref().and_then(|raw| {
        if raw.eq_ignore_ascii_case(AUTO_LOCALE_VALUE) {
            None
        } else {
            Locale::parse_code(raw)
        }
    });
    let resolved = explicit.unwrap_or_else(detect_system_locale);
    *LOCALE_OVERRIDE.write() = explicit;
    *ACTIVE_LOCALE.write() = resolved;
    ensure_locale_loaded(resolved);
    apply_document_direction(resolved);
}

/// Apply a locale preference loaded from synced `AppSettings`.
///
/// `None` indicates an older settings blob without a `locale` field and is a no-op
/// so existing local choices are preserved. `Some("auto")` switches to system auto-detection.
pub fn apply_locale_from_settings(raw: Option<&str>) {
    let Some(raw) = raw else {
        return;
    };
    if raw.eq_ignore_ascii_case(AUTO_LOCALE_VALUE) {
        let _ = storage::set_string(LOCALE_STORAGE_KEY, AUTO_LOCALE_VALUE);
        let resolved = detect_system_locale();
        clear_locale_load_failure(resolved);
        *LOCALE_OVERRIDE.write() = None;
        *ACTIVE_LOCALE.write() = resolved;
        ensure_locale_loaded(resolved);
        apply_document_direction(resolved);
    } else if let Some(locale) = Locale::parse_code(raw) {
        let _ = storage::set_string(LOCALE_STORAGE_KEY, locale.code());
        clear_locale_load_failure(locale);
        *LOCALE_OVERRIDE.write() = Some(locale);
        *ACTIVE_LOCALE.write() = locale;
        ensure_locale_loaded(locale);
        apply_document_direction(locale);
    }
}

/// Update the user's display language preference, persisting locally and via NIP-78 settings.
///
/// Pass `None` for `"auto"` (follow system/browser locale) or `Some(locale)` for an explicit override.
pub fn set_locale_preference(choice: Option<Locale>) {
    let serialized = match choice {
        Some(locale) => locale.code().to_string(),
        None => AUTO_LOCALE_VALUE.to_string(),
    };
    if let Err(e) = storage::set_string(LOCALE_STORAGE_KEY, &serialized) {
        log::warn!("Failed to persist locale preference to storage: {}", e);
    }
    let resolved = choice.unwrap_or_else(detect_system_locale);
    clear_locale_load_failure(resolved);
    *LOCALE_OVERRIDE.write() = choice;
    *ACTIVE_LOCALE.write() = resolved;
    ensure_locale_loaded(resolved);
    apply_document_direction(resolved);
    dioxus::prelude::spawn(async move {
        crate::stores::ui::settings_store::update_locale(Some(serialized)).await;
    });
}

/// Build the compiled-in canonical English string table.
fn build_english_strings() -> HashMap<&'static str, &'static str> {
    let mut m = HashMap::new();

    // =========================================================================
    // English (canonical key set — every other locale must cover 100% of keys)
    // =========================================================================

    // --- Navigation ---
    m.insert("nav.home", "Home");
    m.insert("nav.explore", "Explore");
    m.insert("nav.articles", "Articles");
    m.insert("nav.music", "Music");
    m.insert("nav.photos", "Photos");
    m.insert("nav.videos", "Videos");
    m.insert("nav.live", "Live");
    m.insert("nav.verts", "Verts");
    m.insert("nav.notifications", "Notifications");
    m.insert("nav.messages", "Messages");
    m.insert("nav.marmot", "Marmot");
    m.insert("nav.bookmarks", "Bookmarks");
    m.insert("nav.profile", "Profile");
    m.insert("nav.settings", "Settings");
    m.insert("nav.voice_messages", "Voice Messages");
    m.insert("nav.polls", "Polls");
    m.insert("nav.workouts", "Workouts");
    m.insert("nav.web_bookmarks", "Web Bookmarks");
    m.insert("nav.podcasts", "Podcasts");
    m.insert("nav.radio", "Radio");
    m.insert("nav.wallet_hub", "Wallet");
    m.insert("nav.cashu", "Cashu");
    m.insert("nav.scruple_wallet", "Scruple Wallet");
    m.insert("nav.bch_wallet", "Bitcoin Cash");
    m.insert("nav.spark_wallet", "Spark Wallet");
    m.insert("nav.mostro", "Mostro");
    m.insert("nav.communities", "Communities");
    m.insert("nav.topics", "Topics");
    m.insert("nav.events", "Events");
    m.insert("nav.calendar", "Calendar");
    m.insert("nav.recipes", "Recipes");
    m.insert("nav.pinboards", "Pinboards");
    m.insert("nav.trending", "Trending");
    m.insert("nav.nips", "NIPs");
    m.insert("nav.badges", "Badges");
    m.insert("nav.attestations", "Attestations");
    m.insert("nav.citations", "Citations");
    m.insert("nav.code", "Code");
    m.insert("nav.lists", "Lists");
    m.insert("nav.packs", "Packs");
    m.insert("nav.chats", "Chats");
    m.insert("nav.dvm", "DVM");
    m.insert("nav.wiki", "Wiki");
    m.insert("nav.groups", "Groups");
    m.insert("nav.publications", "Publications");
    m.insert("nav.shop", "Marketplace");
    m.insert("nav.blossom", "Blossom");
    m.insert("nav.sites", "Sites");
    m.insert("nav.bible", "Bible");
    m.insert("nav.quran", "Quran");
    m.insert("nav.faith", "Faith");
    m.insert("nav.highlights", "Highlights");
    m.insert("nav.ai_chat", "AI Chat");
    m.insert("nav.nests", "Nests");
    m.insert("nav.weather", "Weather");
    m.insert("nav.games", "Games");
    m.insert("nav.places", "Places");
    m.insert("nav.maps", "Maps");
    m.insert("nav.more", "More");
    m.insert("nav.edit_sidebar", "Edit Sidebar");

    // --- Feed chrome ---
    m.insert("feed.following", "Following");
    m.insert("feed.following_desc", "Top level posts only");
    m.insert("feed.following_replies", "Following + Replies");
    m.insert("feed.following_replies_desc", "All posts including replies");
    m.insert("feed.global", "Global");
    m.insert("feed.global_desc", "Posts from everyone");
    m.insert("feed.your_lists", "Your Lists");
    m.insert("feed.relay_feeds", "Relay Feeds");
    m.insert("feed.refresh", "Refresh feed");
    m.insert("feed.go", "Go");
    m.insert("feed.load_more_error", "Couldn't load more — tap to retry");
    m.insert("feed.show_new_one", "Show 1 new {item}");
    m.insert("feed.show_new_many", "Show {count} new {items}");
    m.insert("feed.show_new_99_plus", "Show 99+ new {items}");

    // --- Common / shared states ---
    m.insert("common.loading", "Loading...");
    m.insert("common.sign_in_required", "Sign In Required");
    m.insert("common.sign_in", "Sign In");
    m.insert("common.go_back", "Go back");
    m.insert("common.cancel", "Cancel");
    m.insert("common.save", "Save");
    m.insert("common.publish", "Publish");
    m.insert("common.retry", "Retry");
    m.insert("common.refresh", "Refresh");
    m.insert("common.close", "Close");
    m.insert("common.confirm", "Confirm");
    m.insert("common.delete", "Delete");
    m.insert("common.edit", "Edit");
    m.insert("common.share", "Share");
    m.insert("common.copy", "Copy");
    m.insert("common.copied", "Copied");
    m.insert("common.search", "Search");
    m.insert("common.back", "Back");
    m.insert("common.next", "Next");
    m.insert("common.done", "Done");
    m.insert("common.continue", "Continue");
    m.insert("common.error", "Error");
    m.insert("common.preparing", "Preparing {item}");
    m.insert("common.initializing_desc",
        "nostr.blue is still initializing{subject}. This usually takes a moment after the app starts.",
    );
    m.insert("common.sign_in_to_access",
        "Sign in with your Nostr identity to access {item}.",
    );

    // --- Command Palette ---
    m.insert("command.placeholder", "Jump to page, setting, or action...");
    m.insert("command.quick_jump", "Quick jump...");
    m.insert("command.no_results", "No matching commands");
    m.insert("command.group_actions", "Quick Actions");
    m.insert("command.group_navigation", "Navigation");
    m.insert("command.group_settings", "Settings");

    // --- Settings ---
    m.insert("settings.title", "Settings");
    m.insert("settings.subtitle", "Manage your account, relays, and preferences");
    m.insert("settings.account", "Account");
    m.insert("settings.not_logged_in", "Not logged in");
    m.insert("settings.login_from_home", "Go to the home page to log in");
    m.insert("settings.theme", "Theme");
    m.insert("settings.theme_synced_desc",
        "Your theme preference is synced across devices using NIP-78",
    );
    m.insert("settings.theme_local_desc",
        "Login to sync your theme preference across devices",
    );
    m.insert("settings.theme_light", "Light");
    m.insert("settings.theme_dark", "Dark");
    m.insert("settings.theme_system", "System");
    m.insert("settings.syncing", "Syncing...");
    m.insert("settings.sync_failed", "Sync failed");
    m.insert("settings.synced_nip78", "Synced via NIP-78");
    m.insert("settings.language", "Language");
    m.insert("settings.language_desc",
        "Choose the display language for nostr.blue. Auto follows your browser or device language.",
    );
    m.insert("settings.language_auto", "Auto (System)");
    m.insert("settings.language_detected", "Currently using {language}");
    m.insert("settings.workout_units", "Workout Units");
    m.insert("settings.workout_units_desc",
        "Distance, elevation, and weight units for workout cards and the composer. Auto follows your locale.",
    );
    m.insert("settings.units_auto", "Auto");
    m.insert("settings.units_metric", "Metric");
    m.insert("settings.units_imperial", "Imperial");
    m.insert("settings.content_moderation", "Content Moderation");
    m.insert("settings.content_moderation_desc", "Manage blocked users and muted posts");
    m.insert("settings.blocked_users", "Blocked Users");
    m.insert("settings.relays", "Relays");
    m.insert("settings.payments", "Payments");
    m.insert("settings.privacy", "Privacy & Lock");
    m.insert("settings.notifications", "Notifications");
    m.insert("settings.list_backups", "List Backups");
    m.insert("settings.devtools", "Developer Tools");

    // --- Mostro P2P ---
    m.insert("mostro.actions", "Actions");
    m.insert("mostro.payout_invoice", "Payout Invoice");
    m.insert("mostro.submit_invoice", "Submit Invoice");
    m.insert("mostro.generate_nwc", "Generate (NWC)");
    m.insert("mostro.fiat_sent", "Mark Fiat Sent");
    m.insert("mostro.release_sats", "Release Sats");
    m.insert("mostro.cancel_trade", "Cancel Trade");
    m.insert("mostro.accept_cancel", "Accept Cancel");
    m.insert("mostro.open_dispute", "Open Dispute");
    m.insert("mostro.rate_counterpart", "Rate Counterpart");
    m.insert("mostro.submit_rating", "Submit Rating");
    m.insert("mostro.pay_bond", "Pay Bond");
    m.insert("mostro.claim_bond", "Claim Bond Payout");
    m.insert("mostro.take_with_mostro", "Take with Mostro →");
    m.insert("mostro.taking", "Taking…");
    m.insert("mostro.specify_amount", "Specify Amount");
    m.insert("mostro.take_order", "Take Order");
    m.insert("mostro.payout_invoice_optional", "Payout Invoice (optional)");
    m.insert("mostro.skip", "Skip");
    m.insert("mostro.confirm_release_title", "Release Sats");
    m.insert("mostro.confirm_release_body",
        "Releasing settles the Lightning escrow and pays out the buyer. \
         This action is irreversible — only release after you have confirmed \
         receipt of the fiat payment.",
    );
    m.insert("mostro.release", "Release");
    m.insert("mostro.dont_release", "Don't Release");
    m.insert("mostro.confirm_cancel_title", "Cancel Trade");
    m.insert("mostro.confirm_cancel_body",
        "Are you sure you want to cancel this trade? The counterparty will be notified.",
    );
    m.insert("mostro.yes_cancel", "Yes, Cancel");
    m.insert("mostro.keep_trade", "Keep Trade");
    m.insert("mostro.switch_daemon", "Switch Mostro Daemon?");
    m.insert("mostro.switch_and_take", "Switch & Take");
    m.insert("mostro.preferences", "Preferences");
    m.insert("mostro.default_fiat", "Default Fiat Currency");
    m.insert("mostro.default_ln_address", "Default Lightning Address");
    m.insert("mostro.notifications_label", "Notifications");
    m.insert("mostro.trade_updates", "Trade updates");
    m.insert("mostro.chat_messages", "Chat messages");
    m.insert("mostro.dispute_updates", "Dispute updates");
    m.insert("mostro.sound", "Sound");
    m.insert("mostro.vibration", "Vibration");
    m.insert("mostro.history_expiration", "Trade History Expiration");
    m.insert("mostro.save_preferences", "Save Preferences");
    m.insert("mostro.enable_notifications", "Enable Notifications");
    m.insert("mostro.notifications_enabled", "✓ Notifications are enabled");
    m.insert("mostro.progress", "Progress");
    m.insert("mostro.in_dispute", "In Dispute");
    m.insert("mostro.cancel_pending", "Cancel Pending");
    m.insert("mostro.canceled", "Canceled");
    m.insert("mostro.mutual_cancel", "Mutual Cancel");
    m.insert("mostro.admin_canceled", "Admin Canceled");
    m.insert("mostro.expired", "Expired");
    m.insert("mostro.chat", "Chat");
    m.insert("mostro.chat_locked",
        "Chat will be available once the trade is active and counterparty is revealed.",
    );
    m.insert("mostro.no_messages", "No messages yet");
    m.insert("mostro.download", "Download");
    m.insert("mostro.downloading", "Downloading…");
    m.insert("mostro.download_encrypted", "Download (encrypted)");
    m.insert("mostro.no_reputation", "No reputation data");
    m.insert("mostro.counterparty", "Counterparty");
    m.insert("mostro.rate_received_title", "Rating received");
    m.insert("mostro.rate_received_body",
        "You received a {stars}-star rating from your counterparty.",
    );

    // --- Accessibility, Shell, Onboarding & Verticals ---
    m.insert("a11y.skip_to_main", "Skip to main content");
    m.insert("a11y.navigated_to", "Navigated to {section}");
    m.insert("a11y.primary_nav", "Primary navigation");
    m.insert("a11y.search", "Search");
    m.insert("a11y.close_all_apps", "Close All Apps");
    m.insert("shell.all_apps", "All Apps");
    m.insert("shell.terms", "Terms of Service");
    m.insert("shell.privacy", "Privacy Policy");
    m.insert("shell.about", "About");
    m.insert("shell.something_went_wrong", "Something went wrong");
    m.insert("shell.try_again", "Try again");
    m.insert("settings.appearance_title", "Appearance & Navigation");
    m.insert("settings.color_mode", "Color Mode");
    m.insert("welcome.title", "Welcome to nostr.blue");
    m.insert("welcome.create_account", "Create Account");
    m.insert("welcome.sign_in_existing", "Sign in with existing key");
    m.insert("welcome.get_started", "Get Started");
    m.insert("welcome.skip_for_now", "Skip for now");
    m.insert("social.reply", "Reply");
    m.insert("social.repost", "Repost");
    m.insert("social.like", "Like");
    m.insert("social.zap", "Zap");
    m.insert("social.bookmark", "Bookmark");
    m.insert("social.bookmarked", "Bookmarked");
    m.insert("social.share_note", "Share note");
    m.insert("social.edit_note", "Edit note");
    m.insert("social.new_post", "New Post");
    m.insert("social.replies_one", "1 reply");
    m.insert("social.replies_many", "{count} replies");
    m.insert("dms.new_message", "New Message");
    m.insert("dms.search_placeholder", "Search messages...");
    m.insert("dms.type_message", "Type a message...");
    m.insert("dms.send", "Send");
    m.insert("dms.known", "Known");
    m.insert("dms.requests", "Requests");
    m.insert("dms.archived", "Archived");
    m.insert("dms.call_history", "Call History");
    m.insert("wallets.send", "Send");
    m.insert("wallets.receive", "Receive");
    m.insert("wallets.overview", "Overview");
    m.insert("wallets.activity", "Activity");
    m.insert("wallets.add_wallet", "Add Wallet");
    m.insert("wallets.total_balance", "Total Balance");
    m.insert("wallets.bitcoin", "Bitcoin");
    m.insert("wallets.onchain", "On-Chain");
    m.insert("wallets.lightning", "Lightning");
    m.insert("wallets.transactions_one", "1 transaction");
    m.insert("wallets.transactions_many", "{count} transactions");
    m.insert("marketplace.checkout", "Checkout");
    m.insert("marketplace.cart", "Cart");
    m.insert("marketplace.orders", "Orders");
    m.insert("marketplace.sell", "Sell");
    m.insert("marketplace.add_to_cart", "Add to Cart");
    m.insert("marketplace.in_stock", "In Stock");
    m.insert("marketplace.out_of_stock", "Out of Stock");
    m.insert("marketplace.all_assets", "All Assets");
    m.insert("marketplace.items_one", "1 item");
    m.insert("marketplace.items_many", "{count} items");
    m.insert("faith.verse_of_the_day", "Verse of the Day");
    m.insert("faith.bible", "Bible");
    m.insert("faith.quran", "Quran");
    m.insert("faith.study_notes", "Study Notes");
    m.insert("faith.highlights", "Highlights");
    m.insert("kb.recent_citations", "Recent");
    m.insert("kb.my_citations", "My Citations");
    m.insert("kb.view_diff", "View Diff");
    m.insert("kb.merge_requests", "Merge Requests");
    m.insert("audio.queue", "Queue");
    m.insert("audio.chapters", "Chapters");
    m.insert("audio.transcript", "Transcript");
    m.insert("audio.inbox", "Inbox");
    m.insert("audio.library", "Library");
    m.insert("ai.new_chat", "New Chat");
    m.insert("ai.send_message", "Send");
    m.insert("ai.report_response", "Report Response");
    m.insert("spaces.my_chats", "My Chats");
    m.insert("spaces.discover", "Discover");
    m.insert("spaces.all_posts", "All Posts");

    m
}

fn english_strings() -> &'static HashMap<&'static str, &'static str> {
    static EN_STRINGS: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    EN_STRINGS.get_or_init(build_english_strings)
}

#[cfg(test)]
fn ensure_locale_loaded_from_disk_for_test(locale: Locale) {
    if locale == Locale::En {
        return;
    }
    if LOADED_CATALOGS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&locale)
    {
        return;
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/locales")
        .join(format!("{}.json", locale.code()));
    if let Ok(raw) = std::fs::read_to_string(&path)
        && let Ok(parsed) = serde_json::from_str::<HashMap<String, String>>(&raw)
    {
        LOADED_CATALOGS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(locale, parsed);
    }
}

/// Look up a translated string by key in the active locale.
///
/// Subscribes the calling Dioxus component to `ACTIVE_LOCALE` and
/// `LOCALE_CATALOG_VERSION`. Falls back to English while a lazy catalog
/// loads, then to the key itself.
pub fn tr(key: &str) -> String {
    let locale = *ACTIVE_LOCALE.read();
    let _catalog_ver = *LOCALE_CATALOG_VERSION.read();
    if locale != Locale::En {
        ensure_locale_loaded(locale);
    }
    tr_with_locale(key, locale)
}

/// Look up a translated string in the active locale and replace `{name}` placeholders.
pub fn tr_with_args(key: &str, args: &[(&str, &str)]) -> String {
    let locale = *ACTIVE_LOCALE.read();
    let _catalog_ver = *LOCALE_CATALOG_VERSION.read();
    if locale != Locale::En {
        ensure_locale_loaded(locale);
    }
    tr_with_locale_args(key, locale, args)
}

/// Pure translation function — no Dioxus runtime dependency. Used by `tr()` and by tests.
pub fn tr_with_locale(key: &str, locale: Locale) -> String {
    if locale != Locale::En {
        #[cfg(test)]
        ensure_locale_loaded_from_disk_for_test(locale);
        if let Some(val) = LOADED_CATALOGS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&locale)
            .and_then(|cat| cat.get(key))
            .cloned()
        {
            return val;
        }
    }
    english_strings()
        .get(key)
        .copied()
        .unwrap_or(key)
        .to_string()
}

/// Pure translation function with structured `{name}` placeholder replacement.
pub fn tr_with_locale_args(key: &str, locale: Locale, args: &[(&str, &str)]) -> String {
    let mut out = tr_with_locale(key, locale);
    for (name, value) in args {
        let placeholder = format!("{{{name}}}");
        out = out.replace(&placeholder, value);
    }
    out
}

/// Returns `true` when a BCP-47 language tag refers to a right-to-left script
/// (Arabic, Hebrew, Persian, Urdu, Yiddish, Pashto, Divehi).
pub fn is_rtl_language_code(tag: &str) -> bool {
    let primary = tag
        .trim()
        .split(['.', '@', '-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        primary.as_str(),
        "ar" | "he" | "iw" | "fa" | "ur" | "yi" | "ps" | "dv"
    )
}

/// Sync `<html dir="ltr|rtl" lang="...">` across Web, Desktop, and Android whenever
/// the active locale changes.
pub fn apply_document_direction(locale: Locale) {
    let _ = locale;
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        if let Some(doc) = web_sys::window().and_then(|w| w.document())
            && let Some(root) = doc.document_element()
        {
            let _ = root.set_attribute("dir", locale.text_dir());
            let _ = root.set_attribute("lang", locale.code());
        }
    }
    #[cfg(feature = "native")]
    {
        if let Some(rt) = dioxus::core::Runtime::try_current()
            && rt
                .consume_context_from_scope::<std::rc::Rc<dyn dioxus::document::Document>>(
                    dioxus::core::ScopeId::ROOT,
                )
                .is_some()
        {
            let dir_json = serde_json::to_string(locale.text_dir())
                .unwrap_or_else(|_| r#""ltr""#.to_string());
            let lang_json = serde_json::to_string(locale.code())
                .unwrap_or_else(|_| r#""en""#.to_string());
            let script = format!(
                "if (document.documentElement) {{ document.documentElement.setAttribute('dir', {dir_json}); document.documentElement.setAttribute('lang', {lang_json}); }}"
            );
            let _ = dioxus::document::eval(&script);
        }
    }
}

/// CLDR cardinal plural categories (Unicode LDML).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    /// Key suffix convention (`<base>.zero`, `<base>.one`, ..., `<base>.other`).
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// Resolve the CLDR cardinal [`PluralCategory`] for a BCP-47 language tag and integer `n`.
pub fn plural_category_for_code(lang_code: &str, n: u64) -> PluralCategory {
    let primary = lang_code
        .trim()
        .split(['.', '@', '-', '_'])
        .next()
        .unwrap_or("en")
        .to_ascii_lowercase();
    let mod10 = n % 10;
    let mod100 = n % 100;
    match primary.as_str() {
        // French / Portuguese / Hindi / Armenian: 0 and 1 are singular ("one")
        "fr" | "pt" | "hi" | "hy" => {
            if n <= 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        // East & South Slavic (Russian, Ukrainian, Serbian, Croatian, Bosnian)
        "ru" | "uk" | "sr" | "hr" | "bs" => {
            if mod10 == 1 && mod100 != 11 {
                PluralCategory::One
            } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
                PluralCategory::Few
            } else {
                PluralCategory::Many
            }
        }
        // Polish
        "pl" => {
            if n == 1 {
                PluralCategory::One
            } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
                PluralCategory::Few
            } else {
                PluralCategory::Many
            }
        }
        // Arabic (full 6-category CLDR rule)
        "ar" => match n {
            0 => PluralCategory::Zero,
            1 => PluralCategory::One,
            2 => PluralCategory::Two,
            _ if (3..=10).contains(&mod100) => PluralCategory::Few,
            _ if (11..=99).contains(&mod100) => PluralCategory::Many,
            _ => PluralCategory::Other,
        },
        // CJK, Thai, Vietnamese, Indonesian, Malay, Turkish: no plural inflection
        "ja" | "zh" | "ko" | "th" | "vi" | "id" | "ms" | "tr" => PluralCategory::Other,
        // Germanic / Romance default (en, de, es, it, nl, sv, ...)
        _ => {
            if n == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
    }
}

/// Resolve the CLDR cardinal [`PluralCategory`] for a supported [`Locale`].
pub fn plural_category(locale: Locale, n: u64) -> PluralCategory {
    plural_category_for_code(locale.code(), n)
}

/// Plural-aware translation lookup with automatic `{count}` interpolation.
///
/// Looks up `<base_key>.<category>`, then `<base_key>_<category>`, falling
/// back to `<base_key>.other`, `<base_key>_many`, and finally `<base_key>`.
pub fn tr_plural_with_locale(
    base_key: &str,
    locale: Locale,
    count: u64,
    extra_args: &[(&str, &str)],
) -> String {
    let cat = plural_category(locale, count);
    let suffix = cat.suffix();
    let candidates = [
        format!("{base_key}.{suffix}"),
        format!("{base_key}_{suffix}"),
        format!("{base_key}.other"),
        format!("{base_key}_many"),
    ];
    let raw = candidates
        .iter()
        .find_map(|candidate| {
            let resolved = tr_with_locale(candidate, locale);
            (resolved != *candidate).then_some(resolved)
        })
        .unwrap_or_else(|| tr_with_locale(base_key, locale));
    let count_str = count.to_string();
    let mut out = raw.replace("{count}", &count_str);
    for (name, value) in extra_args {
        let placeholder = format!("{{{name}}}");
        out = out.replace(&placeholder, value);
    }
    out
}

/// Reactive plural-aware translation using `ACTIVE_LOCALE`.
pub fn tr_plural(base_key: &str, count: u64, extra_args: &[(&str, &str)]) -> String {
    let locale = *ACTIVE_LOCALE.read();
    let _catalog_ver = *LOCALE_CATALOG_VERSION.read();
    if locale != Locale::En {
        ensure_locale_loaded(locale);
    }
    tr_plural_with_locale(base_key, locale, count, extra_args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut placeholders = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('}') {
                let name = &rest[..end];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    placeholders.insert(name.to_string());
                }
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        placeholders
    }

    #[test]
    fn test_tr_english() {
        assert_eq!(tr_with_locale("mostro.actions", Locale::En), "Actions");
        assert_eq!(tr_with_locale("mostro.release_sats", Locale::En), "Release Sats");
        assert_eq!(tr_with_locale("mostro.take_with_mostro", Locale::En), "Take with Mostro →");
        assert_eq!(tr_with_locale("nav.home", Locale::En), "Home");
        assert_eq!(tr_with_locale("settings.language", Locale::En), "Language");
    }

    #[test]
    fn test_tr_with_args_interpolation() {
        assert_eq!(
            tr_with_locale_args("mostro.rate_received_body", Locale::En, &[("stars", "5")]),
            "You received a 5-star rating from your counterparty."
        );
        assert_eq!(
            tr_with_locale_args("mostro.rate_received_body", Locale::Es, &[("stars", "5")]),
            "Recibiste una calificación de 5 estrellas de tu contraparte."
        );
        assert_eq!(
            tr_with_locale_args(
                "feed.show_new_many",
                Locale::De,
                &[("count", "4"), ("items", "posts")]
            ),
            "4 neue posts anzeigen"
        );
    }

    #[test]
    fn test_tr_fallback_to_key() {
        assert_eq!(
            tr_with_locale("mostro.nonexistent_key", Locale::En),
            "mostro.nonexistent_key"
        );
    }

    #[test]
    fn test_locale_parse_and_matches() {
        assert_eq!(Locale::parse_code("en"), Some(Locale::En));
        assert_eq!(Locale::parse_code("es-MX"), Some(Locale::Es));
        assert_eq!(Locale::parse_code("de_DE.UTF-8"), Some(Locale::De));
        assert_eq!(Locale::parse_code("fr-CA"), Some(Locale::Fr));
        assert_eq!(Locale::parse_code("it_IT@euro"), Some(Locale::It));
        assert_eq!(Locale::parse_code("auto"), None);
        assert_eq!(Locale::parse_code("ja-JP"), Some(Locale::Ja));
        assert_eq!(Locale::parse_code("ar-SA"), Some(Locale::Ar));
        assert_eq!(Locale::parse_code("pt-BR"), Some(Locale::Pt));
        assert_eq!(Locale::parse_code("zh-CN"), None);
        assert_eq!(Locale::from_str("ES"), Locale::Es);
        assert_eq!(Locale::from_str("unknown"), Locale::En);
        assert!(Locale::En.matches("en-US"));
        assert!(Locale::Es.matches("es"));
        assert!(!Locale::En.matches("es"));
    }

    #[test]
    fn test_resolve_locale_from_tags_priority() {
        assert_eq!(resolve_locale_from_tags(["zh-CN", "fr-CA", "en-US"]), Locale::Fr);
        assert_eq!(resolve_locale_from_tags(["ar-EG", "en-US"]), Locale::Ar);
        assert_eq!(resolve_locale_from_tags(["C.UTF-8", "POSIX"]), Locale::En);
    }

    #[test]
    fn test_cldr_plural_categories_and_rtl_detection() {
        // English: 1 -> One, 0 & 2 -> Other
        assert_eq!(plural_category(Locale::En, 0), PluralCategory::Other);
        assert_eq!(plural_category(Locale::En, 1), PluralCategory::One);
        assert_eq!(plural_category(Locale::En, 2), PluralCategory::Other);

        // French: 0 and 1 -> One, 2 -> Other
        assert_eq!(plural_category(Locale::Fr, 0), PluralCategory::One);
        assert_eq!(plural_category(Locale::Fr, 1), PluralCategory::One);
        assert_eq!(plural_category(Locale::Fr, 2), PluralCategory::Other);

        // Russian: 1/21 -> One, 2/23 -> Few, 5/11/12 -> Many
        assert_eq!(plural_category_for_code("ru", 1), PluralCategory::One);
        assert_eq!(plural_category_for_code("ru", 21), PluralCategory::One);
        assert_eq!(plural_category_for_code("ru", 2), PluralCategory::Few);
        assert_eq!(plural_category_for_code("ru", 23), PluralCategory::Few);
        assert_eq!(plural_category_for_code("ru", 11), PluralCategory::Many);
        assert_eq!(plural_category_for_code("ru", 12), PluralCategory::Many);
        assert_eq!(plural_category_for_code("ru", 5), PluralCategory::Many);

        // Arabic: all 6 categories
        assert_eq!(plural_category_for_code("ar", 0), PluralCategory::Zero);
        assert_eq!(plural_category_for_code("ar", 1), PluralCategory::One);
        assert_eq!(plural_category_for_code("ar", 2), PluralCategory::Two);
        assert_eq!(plural_category_for_code("ar", 5), PluralCategory::Few);
        assert_eq!(plural_category_for_code("ar", 15), PluralCategory::Many);
        assert_eq!(plural_category_for_code("ar", 100), PluralCategory::Other);

        // CJK: always Other
        assert_eq!(plural_category_for_code("ja", 1), PluralCategory::Other);
        assert_eq!(plural_category_for_code("zh-Hans", 1), PluralCategory::Other);

        // RTL detection
        assert!(is_rtl_language_code("ar"));
        assert!(is_rtl_language_code("ar-SA"));
        assert!(is_rtl_language_code("he-IL"));
        assert!(is_rtl_language_code("fa"));
        assert!(!is_rtl_language_code("en-US"));
        assert_eq!(Locale::En.text_dir(), "ltr");
        assert_eq!(Locale::Ar.text_dir(), "rtl");
        assert!(Locale::Ar.is_rtl());
    }

    #[test]
    fn test_full_key_and_placeholder_parity_across_all_locales() {
        let en = build_english_strings();
        let all_keys: BTreeSet<&'static str> = en.keys().copied().collect();
        assert!(!all_keys.is_empty());

        for key in &all_keys {
            let en_val = en
                .get(key)
                .unwrap_or_else(|| panic!("missing English canonical entry for key '{key}'"));
            assert!(!en_val.trim().is_empty(), "empty English entry for key '{key}'");
        }

        let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/locales");
        for locale in Locale::ALL {
            if locale == Locale::En {
                continue;
            }
            let path = locales_dir.join(format!("{}.json", locale.code()));
            let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!("missing locale JSON catalog {} for {:?}: {e}", path.display(), locale)
            });
            let cat: HashMap<String, String> = serde_json::from_str(&raw).unwrap_or_else(|e| {
                panic!("invalid JSON in locale catalog {}: {e}", path.display())
            });
            let cat_keys: BTreeSet<&str> = cat.keys().map(String::as_str).collect();
            assert_eq!(
                cat_keys, all_keys,
                "key parity mismatch for locale {:?}",
                locale
            );

            for key in &all_keys {
                let en_val = en[key];
                let expected_placeholders = extract_placeholders(en_val);
                let value = &cat[*key];
                assert!(
                    !value.trim().is_empty(),
                    "empty translation for key '{key}' in locale {:?}",
                    locale
                );
                let actual_placeholders = extract_placeholders(value);
                assert_eq!(
                    actual_placeholders, expected_placeholders,
                    "placeholder mismatch for key '{key}' in locale {:?}: expected {:?}, got {:?}",
                    locale, expected_placeholders, actual_placeholders
                );
            }
        }
    }

    #[test]
    fn test_locale_load_backoff_progression_cap_and_reset() {
        assert_eq!(locale_retry_delay_ms(0), 0);
        assert_eq!(locale_retry_delay_ms(1), 2_000);
        assert_eq!(locale_retry_delay_ms(2), 4_000);
        assert_eq!(locale_retry_delay_ms(3), 8_000);
        assert_eq!(locale_retry_delay_ms(4), 16_000);
        assert_eq!(locale_retry_delay_ms(5), 32_000);
        assert_eq!(locale_retry_delay_ms(10), LOCALE_BACKOFF_MAX_MS);
        assert_eq!(locale_retry_delay_ms(u32::MAX), LOCALE_BACKOFF_MAX_MS);

        assert!(!should_defer_locale_load(None, 1_000));

        let first = next_locale_load_backoff(None, 10_000);
        assert_eq!(first.consecutive_failures, 1);
        assert_eq!(first.next_retry_at_ms, 12_000);
        assert!(should_defer_locale_load(Some(first), 10_000));
        assert!(should_defer_locale_load(Some(first), 11_999));
        assert!(!should_defer_locale_load(Some(first), 12_000));

        let second = next_locale_load_backoff(Some(first), 12_000);
        assert_eq!(second.consecutive_failures, 2);
        assert_eq!(second.next_retry_at_ms, 16_000);
        assert!(should_defer_locale_load(Some(second), 15_999));
        assert!(!should_defer_locale_load(Some(second), 16_000));

        // Saturating arithmetic protects against timestamp / failure overflow.
        let saturated = next_locale_load_backoff(
            Some(LocaleLoadBackoff {
                consecutive_failures: u32::MAX,
                next_retry_at_ms: u64::MAX,
            }),
            u64::MAX - 10,
        );
        assert_eq!(saturated.consecutive_failures, u32::MAX);
        assert_eq!(saturated.next_retry_at_ms, u64::MAX);

        // Stateful failure table records cooldown and clears cleanly on reset.
        record_locale_load_failure(Locale::Ja, 50_000);
        {
            let failed = FAILED_LOCALE_LOADS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(should_defer_locale_load(failed.get(&Locale::Ja).copied(), 50_500));
        }
        clear_locale_load_failure(Locale::Ja);
        {
            let failed = FAILED_LOCALE_LOADS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(!should_defer_locale_load(failed.get(&Locale::Ja).copied(), 50_500));
        }
    }
}
