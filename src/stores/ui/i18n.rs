//! App-wide persisted internationalization (i18n).
//!
//! Backed by a compile-time string table keyed by `(namespace.key, Locale)`.
//! Falls back to English when the active locale has no entry for a key,
//! and to the key itself when no entry exists at all.
//!
//! Supports: English (default), Spanish, Italian, German, French.
//! Locale resolution priority:
//! 1. Explicit user preference persisted in `platform::storage` (`"nostr_blue_locale"`)
//!    and synced via NIP-78 `AppSettings.locale` (`"en"|"es"|"it"|"de"|"fr"` or `"auto"`).
//! 2. System/platform locale auto-detection:
//!    - Web: `navigator.languages` (falling back to `navigator.language`)
//!    - Android: `java.util.Locale.getDefault().getLanguage()` via JNI
//!    - Desktop: `LC_ALL` → `LC_MESSAGES` → `LANG`
//! 3. English fallback.

use crate::platform::storage;
use dioxus::prelude::*;
use std::collections::HashMap;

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
}

impl Locale {
    /// All supported locales in display order.
    pub const ALL: [Locale; 5] = [Locale::En, Locale::Es, Locale::It, Locale::De, Locale::Fr];

    /// ISO-639-1 language code.
    pub const fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Es => "es",
            Locale::It => "it",
            Locale::De => "de",
            Locale::Fr => "fr",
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
        }
    }

    /// Parse a BCP-47 or POSIX locale tag (e.g. `"es"`, `"es-MX"`, `"de_DE.UTF-8"`).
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
    *LOCALE_OVERRIDE.write() = explicit;
    *ACTIVE_LOCALE.write() = explicit.unwrap_or_else(detect_system_locale);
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
        *LOCALE_OVERRIDE.write() = None;
        *ACTIVE_LOCALE.write() = detect_system_locale();
    } else if let Some(locale) = Locale::parse_code(raw) {
        let _ = storage::set_string(LOCALE_STORAGE_KEY, locale.code());
        *LOCALE_OVERRIDE.write() = Some(locale);
        *ACTIVE_LOCALE.write() = locale;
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
    *LOCALE_OVERRIDE.write() = choice;
    *ACTIVE_LOCALE.write() = choice.unwrap_or_else(detect_system_locale);
    dioxus::prelude::spawn(async move {
        crate::stores::ui::settings_store::update_locale(Some(serialized)).await;
    });
}

/// Build the compile-time string table.
fn build_strings() -> HashMap<(&'static str, Locale), &'static str> {
    let mut m = HashMap::new();

    // =========================================================================
    // English (canonical key set — every other locale must cover 100% of keys)
    // =========================================================================

    // --- Navigation ---
    m.insert(("nav.home", Locale::En), "Home");
    m.insert(("nav.explore", Locale::En), "Explore");
    m.insert(("nav.articles", Locale::En), "Articles");
    m.insert(("nav.music", Locale::En), "Music");
    m.insert(("nav.photos", Locale::En), "Photos");
    m.insert(("nav.videos", Locale::En), "Videos");
    m.insert(("nav.live", Locale::En), "Live");
    m.insert(("nav.verts", Locale::En), "Verts");
    m.insert(("nav.notifications", Locale::En), "Notifications");
    m.insert(("nav.messages", Locale::En), "Messages");
    m.insert(("nav.bookmarks", Locale::En), "Bookmarks");
    m.insert(("nav.profile", Locale::En), "Profile");
    m.insert(("nav.settings", Locale::En), "Settings");
    m.insert(("nav.voice_messages", Locale::En), "Voice Messages");
    m.insert(("nav.polls", Locale::En), "Polls");
    m.insert(("nav.workouts", Locale::En), "Workouts");
    m.insert(("nav.web_bookmarks", Locale::En), "Web Bookmarks");
    m.insert(("nav.podcasts", Locale::En), "Podcasts");
    m.insert(("nav.radio", Locale::En), "Radio");
    m.insert(("nav.cashu", Locale::En), "Cashu");
    m.insert(("nav.scruple_wallet", Locale::En), "Scruple Wallet");
    m.insert(("nav.bch_wallet", Locale::En), "Bitcoin Cash");
    m.insert(("nav.spark_wallet", Locale::En), "Spark Wallet");
    m.insert(("nav.mostro", Locale::En), "Mostro");
    m.insert(("nav.communities", Locale::En), "Communities");
    m.insert(("nav.topics", Locale::En), "Topics");
    m.insert(("nav.events", Locale::En), "Events");
    m.insert(("nav.calendar", Locale::En), "Calendar");
    m.insert(("nav.recipes", Locale::En), "Recipes");
    m.insert(("nav.pinboards", Locale::En), "Pinboards");
    m.insert(("nav.trending", Locale::En), "Trending");
    m.insert(("nav.nips", Locale::En), "NIPs");
    m.insert(("nav.badges", Locale::En), "Badges");
    m.insert(("nav.attestations", Locale::En), "Attestations");
    m.insert(("nav.citations", Locale::En), "Citations");
    m.insert(("nav.code", Locale::En), "Code");
    m.insert(("nav.lists", Locale::En), "Lists");
    m.insert(("nav.packs", Locale::En), "Packs");
    m.insert(("nav.chats", Locale::En), "Chats");
    m.insert(("nav.dvm", Locale::En), "DVM");
    m.insert(("nav.wiki", Locale::En), "Wiki");
    m.insert(("nav.groups", Locale::En), "Groups");
    m.insert(("nav.publications", Locale::En), "Publications");
    m.insert(("nav.shop", Locale::En), "Marketplace");
    m.insert(("nav.blossom", Locale::En), "Blossom");
    m.insert(("nav.sites", Locale::En), "Sites");
    m.insert(("nav.bible", Locale::En), "Bible");
    m.insert(("nav.quran", Locale::En), "Quran");
    m.insert(("nav.faith", Locale::En), "Faith");
    m.insert(("nav.highlights", Locale::En), "Highlights");
    m.insert(("nav.ai_chat", Locale::En), "AI Chat");
    m.insert(("nav.nests", Locale::En), "Nests");
    m.insert(("nav.weather", Locale::En), "Weather");
    m.insert(("nav.games", Locale::En), "Games");
    m.insert(("nav.places", Locale::En), "Places");
    m.insert(("nav.maps", Locale::En), "Maps");
    m.insert(("nav.more", Locale::En), "More");
    m.insert(("nav.edit_sidebar", Locale::En), "Edit Sidebar");

    // --- Feed chrome ---
    m.insert(("feed.following", Locale::En), "Following");
    m.insert(("feed.following_desc", Locale::En), "Top level posts only");
    m.insert(("feed.following_replies", Locale::En), "Following + Replies");
    m.insert(("feed.following_replies_desc", Locale::En), "All posts including replies");
    m.insert(("feed.global", Locale::En), "Global");
    m.insert(("feed.global_desc", Locale::En), "Posts from everyone");
    m.insert(("feed.your_lists", Locale::En), "Your Lists");
    m.insert(("feed.relay_feeds", Locale::En), "Relay Feeds");
    m.insert(("feed.refresh", Locale::En), "Refresh feed");
    m.insert(("feed.go", Locale::En), "Go");
    m.insert(("feed.load_more_error", Locale::En), "Couldn't load more — tap to retry");
    m.insert(("feed.show_new_one", Locale::En), "Show 1 new {item}");
    m.insert(("feed.show_new_many", Locale::En), "Show {count} new {items}");
    m.insert(("feed.show_new_99_plus", Locale::En), "Show 99+ new {items}");

    // --- Common / shared states ---
    m.insert(("common.loading", Locale::En), "Loading...");
    m.insert(("common.sign_in_required", Locale::En), "Sign In Required");
    m.insert(("common.sign_in", Locale::En), "Sign In");
    m.insert(("common.go_back", Locale::En), "Go back");
    m.insert(("common.cancel", Locale::En), "Cancel");
    m.insert(("common.save", Locale::En), "Save");
    m.insert(("common.publish", Locale::En), "Publish");
    m.insert(("common.retry", Locale::En), "Retry");
    m.insert(("common.refresh", Locale::En), "Refresh");
    m.insert(("common.preparing", Locale::En), "Preparing {item}");
    m.insert(
        ("common.initializing_desc", Locale::En),
        "nostr.blue is still initializing{subject}. This usually takes a moment after the app starts.",
    );
    m.insert(
        ("common.sign_in_to_access", Locale::En),
        "Sign in with your Nostr identity to access {item}.",
    );

    // --- Settings ---
    m.insert(("settings.title", Locale::En), "Settings");
    m.insert(("settings.subtitle", Locale::En), "Manage your account, relays, and preferences");
    m.insert(("settings.account", Locale::En), "Account");
    m.insert(("settings.not_logged_in", Locale::En), "Not logged in");
    m.insert(("settings.login_from_home", Locale::En), "Go to the home page to log in");
    m.insert(("settings.theme", Locale::En), "Theme");
    m.insert(
        ("settings.theme_synced_desc", Locale::En),
        "Your theme preference is synced across devices using NIP-78",
    );
    m.insert(
        ("settings.theme_local_desc", Locale::En),
        "Login to sync your theme preference across devices",
    );
    m.insert(("settings.theme_light", Locale::En), "Light");
    m.insert(("settings.theme_dark", Locale::En), "Dark");
    m.insert(("settings.theme_system", Locale::En), "System");
    m.insert(("settings.syncing", Locale::En), "Syncing...");
    m.insert(("settings.sync_failed", Locale::En), "Sync failed");
    m.insert(("settings.synced_nip78", Locale::En), "Synced via NIP-78");
    m.insert(("settings.language", Locale::En), "Language");
    m.insert(
        ("settings.language_desc", Locale::En),
        "Choose the display language for nostr.blue. Auto follows your browser or device language.",
    );
    m.insert(("settings.language_auto", Locale::En), "Auto (System)");
    m.insert(("settings.language_detected", Locale::En), "Currently using {language}");
    m.insert(("settings.workout_units", Locale::En), "Workout Units");
    m.insert(
        ("settings.workout_units_desc", Locale::En),
        "Distance, elevation, and weight units for workout cards and the composer. Auto follows your locale.",
    );
    m.insert(("settings.units_auto", Locale::En), "Auto");
    m.insert(("settings.units_metric", Locale::En), "Metric");
    m.insert(("settings.units_imperial", Locale::En), "Imperial");
    m.insert(("settings.content_moderation", Locale::En), "Content Moderation");
    m.insert(("settings.content_moderation_desc", Locale::En), "Manage blocked users and muted posts");
    m.insert(("settings.blocked_users", Locale::En), "Blocked Users");

    // --- Mostro P2P ---
    m.insert(("mostro.actions", Locale::En), "Actions");
    m.insert(("mostro.payout_invoice", Locale::En), "Payout Invoice");
    m.insert(("mostro.submit_invoice", Locale::En), "Submit Invoice");
    m.insert(("mostro.generate_nwc", Locale::En), "Generate (NWC)");
    m.insert(("mostro.fiat_sent", Locale::En), "Mark Fiat Sent");
    m.insert(("mostro.release_sats", Locale::En), "Release Sats");
    m.insert(("mostro.cancel_trade", Locale::En), "Cancel Trade");
    m.insert(("mostro.accept_cancel", Locale::En), "Accept Cancel");
    m.insert(("mostro.open_dispute", Locale::En), "Open Dispute");
    m.insert(("mostro.rate_counterpart", Locale::En), "Rate Counterpart");
    m.insert(("mostro.submit_rating", Locale::En), "Submit Rating");
    m.insert(("mostro.pay_bond", Locale::En), "Pay Bond");
    m.insert(("mostro.claim_bond", Locale::En), "Claim Bond Payout");
    m.insert(("mostro.take_with_mostro", Locale::En), "Take with Mostro →");
    m.insert(("mostro.taking", Locale::En), "Taking…");
    m.insert(("mostro.specify_amount", Locale::En), "Specify Amount");
    m.insert(("mostro.take_order", Locale::En), "Take Order");
    m.insert(("mostro.payout_invoice_optional", Locale::En), "Payout Invoice (optional)");
    m.insert(("mostro.skip", Locale::En), "Skip");
    m.insert(("mostro.confirm_release_title", Locale::En), "Release Sats");
    m.insert(
        ("mostro.confirm_release_body", Locale::En),
        "Releasing settles the Lightning escrow and pays out the buyer. \
         This action is irreversible — only release after you have confirmed \
         receipt of the fiat payment.",
    );
    m.insert(("mostro.release", Locale::En), "Release");
    m.insert(("mostro.dont_release", Locale::En), "Don't Release");
    m.insert(("mostro.confirm_cancel_title", Locale::En), "Cancel Trade");
    m.insert(
        ("mostro.confirm_cancel_body", Locale::En),
        "Are you sure you want to cancel this trade? The counterparty will be notified.",
    );
    m.insert(("mostro.yes_cancel", Locale::En), "Yes, Cancel");
    m.insert(("mostro.keep_trade", Locale::En), "Keep Trade");
    m.insert(("mostro.switch_daemon", Locale::En), "Switch Mostro Daemon?");
    m.insert(("mostro.switch_and_take", Locale::En), "Switch & Take");
    m.insert(("mostro.preferences", Locale::En), "Preferences");
    m.insert(("mostro.default_fiat", Locale::En), "Default Fiat Currency");
    m.insert(("mostro.default_ln_address", Locale::En), "Default Lightning Address");
    m.insert(("mostro.notifications_label", Locale::En), "Notifications");
    m.insert(("mostro.trade_updates", Locale::En), "Trade updates");
    m.insert(("mostro.chat_messages", Locale::En), "Chat messages");
    m.insert(("mostro.dispute_updates", Locale::En), "Dispute updates");
    m.insert(("mostro.sound", Locale::En), "Sound");
    m.insert(("mostro.vibration", Locale::En), "Vibration");
    m.insert(("mostro.history_expiration", Locale::En), "Trade History Expiration");
    m.insert(("mostro.save_preferences", Locale::En), "Save Preferences");
    m.insert(("mostro.enable_notifications", Locale::En), "Enable Notifications");
    m.insert(("mostro.notifications_enabled", Locale::En), "✓ Notifications are enabled");
    m.insert(("mostro.progress", Locale::En), "Progress");
    m.insert(("mostro.in_dispute", Locale::En), "In Dispute");
    m.insert(("mostro.cancel_pending", Locale::En), "Cancel Pending");
    m.insert(("mostro.canceled", Locale::En), "Canceled");
    m.insert(("mostro.mutual_cancel", Locale::En), "Mutual Cancel");
    m.insert(("mostro.admin_canceled", Locale::En), "Admin Canceled");
    m.insert(("mostro.expired", Locale::En), "Expired");
    m.insert(("mostro.chat", Locale::En), "Chat");
    m.insert(
        ("mostro.chat_locked", Locale::En),
        "Chat will be available once the trade is active and counterparty is revealed.",
    );
    m.insert(("mostro.no_messages", Locale::En), "No messages yet");
    m.insert(("mostro.download", Locale::En), "Download");
    m.insert(("mostro.downloading", Locale::En), "Downloading…");
    m.insert(("mostro.download_encrypted", Locale::En), "Download (encrypted)");
    m.insert(("mostro.no_reputation", Locale::En), "No reputation data");
    m.insert(("mostro.counterparty", Locale::En), "Counterparty");
    m.insert(("mostro.rate_received_title", Locale::En), "Rating received");
    m.insert(
        ("mostro.rate_received_body", Locale::En),
        "You received a {stars}-star rating from your counterparty.",
    );

    // =========================================================================
    // Spanish (Es)
    // =========================================================================

    m.insert(("nav.home", Locale::Es), "Inicio");
    m.insert(("nav.explore", Locale::Es), "Explorar");
    m.insert(("nav.articles", Locale::Es), "Artículos");
    m.insert(("nav.music", Locale::Es), "Música");
    m.insert(("nav.photos", Locale::Es), "Fotos");
    m.insert(("nav.videos", Locale::Es), "Videos");
    m.insert(("nav.live", Locale::Es), "En vivo");
    m.insert(("nav.verts", Locale::Es), "Verticales");
    m.insert(("nav.notifications", Locale::Es), "Notificaciones");
    m.insert(("nav.messages", Locale::Es), "Mensajes");
    m.insert(("nav.bookmarks", Locale::Es), "Marcadores");
    m.insert(("nav.profile", Locale::Es), "Perfil");
    m.insert(("nav.settings", Locale::Es), "Configuración");
    m.insert(("nav.voice_messages", Locale::Es), "Mensajes de voz");
    m.insert(("nav.polls", Locale::Es), "Encuestas");
    m.insert(("nav.workouts", Locale::Es), "Entrenamientos");
    m.insert(("nav.web_bookmarks", Locale::Es), "Marcadores web");
    m.insert(("nav.podcasts", Locale::Es), "Pódcasts");
    m.insert(("nav.radio", Locale::Es), "Radio");
    m.insert(("nav.cashu", Locale::Es), "Cashu");
    m.insert(("nav.scruple_wallet", Locale::Es), "Billetera Scruple");
    m.insert(("nav.bch_wallet", Locale::Es), "Bitcoin Cash");
    m.insert(("nav.spark_wallet", Locale::Es), "Spark Wallet");
    m.insert(("nav.mostro", Locale::Es), "Mostro");
    m.insert(("nav.communities", Locale::Es), "Comunidades");
    m.insert(("nav.topics", Locale::Es), "Temas");
    m.insert(("nav.events", Locale::Es), "Eventos");
    m.insert(("nav.calendar", Locale::Es), "Calendario");
    m.insert(("nav.recipes", Locale::Es), "Recetas");
    m.insert(("nav.pinboards", Locale::Es), "Tableros");
    m.insert(("nav.trending", Locale::Es), "Tendencias");
    m.insert(("nav.nips", Locale::Es), "NIPs");
    m.insert(("nav.badges", Locale::Es), "Insignias");
    m.insert(("nav.attestations", Locale::Es), "Atestaciones");
    m.insert(("nav.citations", Locale::Es), "Citas");
    m.insert(("nav.code", Locale::Es), "Código");
    m.insert(("nav.lists", Locale::Es), "Listas");
    m.insert(("nav.packs", Locale::Es), "Paquetes");
    m.insert(("nav.chats", Locale::Es), "Chats");
    m.insert(("nav.dvm", Locale::Es), "DVM");
    m.insert(("nav.wiki", Locale::Es), "Wiki");
    m.insert(("nav.groups", Locale::Es), "Grupos");
    m.insert(("nav.publications", Locale::Es), "Publicaciones");
    m.insert(("nav.shop", Locale::Es), "Mercado");
    m.insert(("nav.blossom", Locale::Es), "Blossom");
    m.insert(("nav.sites", Locale::Es), "Sitios");
    m.insert(("nav.bible", Locale::Es), "Biblia");
    m.insert(("nav.quran", Locale::Es), "Corán");
    m.insert(("nav.faith", Locale::Es), "Fe");
    m.insert(("nav.highlights", Locale::Es), "Destacados");
    m.insert(("nav.ai_chat", Locale::Es), "Chat IA");
    m.insert(("nav.nests", Locale::Es), "Nests");
    m.insert(("nav.weather", Locale::Es), "Clima");
    m.insert(("nav.games", Locale::Es), "Juegos");
    m.insert(("nav.places", Locale::Es), "Lugares");
    m.insert(("nav.maps", Locale::Es), "Mapas");
    m.insert(("nav.more", Locale::Es), "Más");
    m.insert(("nav.edit_sidebar", Locale::Es), "Editar barra lateral");

    m.insert(("feed.following", Locale::Es), "Siguiendo");
    m.insert(("feed.following_desc", Locale::Es), "Solo publicaciones principales");
    m.insert(("feed.following_replies", Locale::Es), "Siguiendo + Respuestas");
    m.insert(("feed.following_replies_desc", Locale::Es), "Todas las publicaciones y respuestas");
    m.insert(("feed.global", Locale::Es), "Global");
    m.insert(("feed.global_desc", Locale::Es), "Publicaciones de todos");
    m.insert(("feed.your_lists", Locale::Es), "Tus listas");
    m.insert(("feed.relay_feeds", Locale::Es), "Feeds de relays");
    m.insert(("feed.refresh", Locale::Es), "Actualizar feed");
    m.insert(("feed.go", Locale::Es), "Ir");
    m.insert(("feed.load_more_error", Locale::Es), "No se pudo cargar más — toca para reintentar");
    m.insert(("feed.show_new_one", Locale::Es), "Mostrar 1 {item} nuevo");
    m.insert(("feed.show_new_many", Locale::Es), "Mostrar {count} {items} nuevos");
    m.insert(("feed.show_new_99_plus", Locale::Es), "Mostrar 99+ {items} nuevos");

    m.insert(("common.loading", Locale::Es), "Cargando...");
    m.insert(("common.sign_in_required", Locale::Es), "Inicio de sesión requerido");
    m.insert(("common.sign_in", Locale::Es), "Iniciar sesión");
    m.insert(("common.go_back", Locale::Es), "Volver");
    m.insert(("common.cancel", Locale::Es), "Cancelar");
    m.insert(("common.save", Locale::Es), "Guardar");
    m.insert(("common.publish", Locale::Es), "Publicar");
    m.insert(("common.retry", Locale::Es), "Reintentar");
    m.insert(("common.refresh", Locale::Es), "Actualizar");
    m.insert(("common.preparing", Locale::Es), "Preparando {item}");
    m.insert(
        ("common.initializing_desc", Locale::Es),
        "nostr.blue todavía se está inicializando{subject}. Esto suele tomar un momento al iniciar la aplicación.",
    );
    m.insert(
        ("common.sign_in_to_access", Locale::Es),
        "Inicia sesión con tu identidad de Nostr para acceder a {item}.",
    );

    m.insert(("settings.title", Locale::Es), "Configuración");
    m.insert(("settings.subtitle", Locale::Es), "Administra tu cuenta, relays y preferencias");
    m.insert(("settings.account", Locale::Es), "Cuenta");
    m.insert(("settings.not_logged_in", Locale::Es), "No has iniciado sesión");
    m.insert(("settings.login_from_home", Locale::Es), "Ve a la página de inicio para iniciar sesión");
    m.insert(("settings.theme", Locale::Es), "Tema");
    m.insert(
        ("settings.theme_synced_desc", Locale::Es),
        "Tu preferencia de tema se sincroniza entre dispositivos mediante NIP-78",
    );
    m.insert(
        ("settings.theme_local_desc", Locale::Es),
        "Inicia sesión para sincronizar tu preferencia de tema entre dispositivos",
    );
    m.insert(("settings.theme_light", Locale::Es), "Claro");
    m.insert(("settings.theme_dark", Locale::Es), "Oscuro");
    m.insert(("settings.theme_system", Locale::Es), "Sistema");
    m.insert(("settings.syncing", Locale::Es), "Sincronizando...");
    m.insert(("settings.sync_failed", Locale::Es), "Error de sincronización");
    m.insert(("settings.synced_nip78", Locale::Es), "Sincronizado vía NIP-78");
    m.insert(("settings.language", Locale::Es), "Idioma");
    m.insert(
        ("settings.language_desc", Locale::Es),
        "Elige el idioma de nostr.blue. Automático sigue el idioma de tu navegador o dispositivo.",
    );
    m.insert(("settings.language_auto", Locale::Es), "Automático (Sistema)");
    m.insert(("settings.language_detected", Locale::Es), "Usando actualmente {language}");
    m.insert(("settings.workout_units", Locale::Es), "Unidades de entrenamiento");
    m.insert(
        ("settings.workout_units_desc", Locale::Es),
        "Unidades de distancia, elevación y peso para tarjetas y editor de entrenamientos. Automático sigue tu región.",
    );
    m.insert(("settings.units_auto", Locale::Es), "Automático");
    m.insert(("settings.units_metric", Locale::Es), "Métrico");
    m.insert(("settings.units_imperial", Locale::Es), "Imperial");
    m.insert(("settings.content_moderation", Locale::Es), "Moderación de contenido");
    m.insert(("settings.content_moderation_desc", Locale::Es), "Administra usuarios bloqueados y publicaciones silenciadas");
    m.insert(("settings.blocked_users", Locale::Es), "Usuarios bloqueados");

    m.insert(("mostro.actions", Locale::Es), "Acciones");
    m.insert(("mostro.payout_invoice", Locale::Es), "Factura de Pago");
    m.insert(("mostro.submit_invoice", Locale::Es), "Enviar Factura");
    m.insert(("mostro.generate_nwc", Locale::Es), "Generar (NWC)");
    m.insert(("mostro.fiat_sent", Locale::Es), "Fiat Enviado");
    m.insert(("mostro.release_sats", Locale::Es), "Liberar Sats");
    m.insert(("mostro.cancel_trade", Locale::Es), "Cancelar Intercambio");
    m.insert(("mostro.accept_cancel", Locale::Es), "Aceptar Cancelación");
    m.insert(("mostro.open_dispute", Locale::Es), "Abrir Disputa");
    m.insert(("mostro.rate_counterpart", Locale::Es), "Calificar Contraparte");
    m.insert(("mostro.submit_rating", Locale::Es), "Enviar Calificación");
    m.insert(("mostro.pay_bond", Locale::Es), "Pagar Fianza");
    m.insert(("mostro.claim_bond", Locale::Es), "Reclamar Pago de Fianza");
    m.insert(("mostro.take_with_mostro", Locale::Es), "Tomar con Mostro →");
    m.insert(("mostro.taking", Locale::Es), "Tomando…");
    m.insert(("mostro.specify_amount", Locale::Es), "Especificar Cantidad");
    m.insert(("mostro.take_order", Locale::Es), "Tomar Orden");
    m.insert(("mostro.payout_invoice_optional", Locale::Es), "Factura de Pago (opcional)");
    m.insert(("mostro.skip", Locale::Es), "Saltar");
    m.insert(("mostro.confirm_release_title", Locale::Es), "Liberar Sats");
    m.insert(
        ("mostro.confirm_release_body", Locale::Es),
        "¿Confirmar la liberación de los sats del depósito de garantía a la contraparte?",
    );
    m.insert(("mostro.release", Locale::Es), "Liberar");
    m.insert(("mostro.dont_release", Locale::Es), "No Liberar");
    m.insert(("mostro.confirm_cancel_title", Locale::Es), "Cancelar Intercambio");
    m.insert(
        ("mostro.confirm_cancel_body", Locale::Es),
        "¿Solicitar cancelación cooperativa? La contraparte debe aceptar.",
    );
    m.insert(("mostro.yes_cancel", Locale::Es), "Sí, Cancelar");
    m.insert(("mostro.keep_trade", Locale::Es), "Mantener Intercambio");
    m.insert(("mostro.switch_daemon", Locale::Es), "¿Cambiar de daemon Mostro?");
    m.insert(("mostro.switch_and_take", Locale::Es), "Cambiar y Tomar");
    m.insert(("mostro.preferences", Locale::Es), "Preferencias");
    m.insert(("mostro.default_fiat", Locale::Es), "Moneda Fiat Predeterminada");
    m.insert(("mostro.default_ln_address", Locale::Es), "Dirección Lightning Predeterminada");
    m.insert(("mostro.notifications_label", Locale::Es), "Notificaciones");
    m.insert(("mostro.trade_updates", Locale::Es), "Actualizaciones de intercambios");
    m.insert(("mostro.chat_messages", Locale::Es), "Mensajes de chat");
    m.insert(("mostro.dispute_updates", Locale::Es), "Actualizaciones de disputas");
    m.insert(("mostro.sound", Locale::Es), "Sonido");
    m.insert(("mostro.vibration", Locale::Es), "Vibración");
    m.insert(("mostro.history_expiration", Locale::Es), "Expiración del historial");
    m.insert(("mostro.save_preferences", Locale::Es), "Guardar Preferencias");
    m.insert(("mostro.enable_notifications", Locale::Es), "Activar Notificaciones");
    m.insert(("mostro.notifications_enabled", Locale::Es), "✓ Notificaciones activadas");
    m.insert(("mostro.progress", Locale::Es), "Progreso");
    m.insert(("mostro.in_dispute", Locale::Es), "En Disputa");
    m.insert(("mostro.cancel_pending", Locale::Es), "Cancelación Pendiente");
    m.insert(("mostro.canceled", Locale::Es), "Cancelado");
    m.insert(("mostro.mutual_cancel", Locale::Es), "Cancelación Mutua");
    m.insert(("mostro.admin_canceled", Locale::Es), "Cancelado por Admin");
    m.insert(("mostro.expired", Locale::Es), "Expirado");
    m.insert(("mostro.chat", Locale::Es), "Chat");
    m.insert(
        ("mostro.chat_locked", Locale::Es),
        "El chat se desbloquea cuando ambas partes confirman.",
    );
    m.insert(("mostro.no_messages", Locale::Es), "Sin mensajes");
    m.insert(("mostro.download", Locale::Es), "Descargar");
    m.insert(("mostro.downloading", Locale::Es), "Descargando…");
    m.insert(("mostro.download_encrypted", Locale::Es), "Descargar (cifrado)");
    m.insert(("mostro.no_reputation", Locale::Es), "Sin datos de reputación");
    m.insert(("mostro.counterparty", Locale::Es), "Contraparte");
    m.insert(("mostro.rate_received_title", Locale::Es), "Calificación recibida");
    m.insert(
        ("mostro.rate_received_body", Locale::Es),
        "Recibiste una calificación de {stars} estrellas de tu contraparte.",
    );

    // =========================================================================
    // Italian (It)
    // =========================================================================

    m.insert(("nav.home", Locale::It), "Home");
    m.insert(("nav.explore", Locale::It), "Esplora");
    m.insert(("nav.articles", Locale::It), "Articoli");
    m.insert(("nav.music", Locale::It), "Musica");
    m.insert(("nav.photos", Locale::It), "Foto");
    m.insert(("nav.videos", Locale::It), "Video");
    m.insert(("nav.live", Locale::It), "Dal vivo");
    m.insert(("nav.verts", Locale::It), "Verticali");
    m.insert(("nav.notifications", Locale::It), "Notifiche");
    m.insert(("nav.messages", Locale::It), "Messaggi");
    m.insert(("nav.bookmarks", Locale::It), "Segnalibri");
    m.insert(("nav.profile", Locale::It), "Profilo");
    m.insert(("nav.settings", Locale::It), "Impostazioni");
    m.insert(("nav.voice_messages", Locale::It), "Messaggi vocali");
    m.insert(("nav.polls", Locale::It), "Sondaggi");
    m.insert(("nav.workouts", Locale::It), "Allenamenti");
    m.insert(("nav.web_bookmarks", Locale::It), "Segnalibri web");
    m.insert(("nav.podcasts", Locale::It), "Podcast");
    m.insert(("nav.radio", Locale::It), "Radio");
    m.insert(("nav.cashu", Locale::It), "Cashu");
    m.insert(("nav.scruple_wallet", Locale::It), "Portafoglio Scruple");
    m.insert(("nav.bch_wallet", Locale::It), "Bitcoin Cash");
    m.insert(("nav.spark_wallet", Locale::It), "Spark Wallet");
    m.insert(("nav.mostro", Locale::It), "Mostro");
    m.insert(("nav.communities", Locale::It), "Comunità");
    m.insert(("nav.topics", Locale::It), "Argomenti");
    m.insert(("nav.events", Locale::It), "Eventi");
    m.insert(("nav.calendar", Locale::It), "Calendario");
    m.insert(("nav.recipes", Locale::It), "Ricette");
    m.insert(("nav.pinboards", Locale::It), "Bacheche");
    m.insert(("nav.trending", Locale::It), "Di tendenza");
    m.insert(("nav.nips", Locale::It), "NIPs");
    m.insert(("nav.badges", Locale::It), "Badge");
    m.insert(("nav.attestations", Locale::It), "Attestazioni");
    m.insert(("nav.citations", Locale::It), "Citazioni");
    m.insert(("nav.code", Locale::It), "Codice");
    m.insert(("nav.lists", Locale::It), "Elenchi");
    m.insert(("nav.packs", Locale::It), "Pacchetti");
    m.insert(("nav.chats", Locale::It), "Chat");
    m.insert(("nav.dvm", Locale::It), "DVM");
    m.insert(("nav.wiki", Locale::It), "Wiki");
    m.insert(("nav.groups", Locale::It), "Gruppi");
    m.insert(("nav.publications", Locale::It), "Pubblicazioni");
    m.insert(("nav.shop", Locale::It), "Mercato");
    m.insert(("nav.blossom", Locale::It), "Blossom");
    m.insert(("nav.sites", Locale::It), "Siti");
    m.insert(("nav.bible", Locale::It), "Bibbia");
    m.insert(("nav.quran", Locale::It), "Corano");
    m.insert(("nav.faith", Locale::It), "Fede");
    m.insert(("nav.highlights", Locale::It), "Evidenziazioni");
    m.insert(("nav.ai_chat", Locale::It), "Chat IA");
    m.insert(("nav.nests", Locale::It), "Nests");
    m.insert(("nav.weather", Locale::It), "Meteo");
    m.insert(("nav.games", Locale::It), "Giochi");
    m.insert(("nav.places", Locale::It), "Luoghi");
    m.insert(("nav.maps", Locale::It), "Mappe");
    m.insert(("nav.more", Locale::It), "Altro");
    m.insert(("nav.edit_sidebar", Locale::It), "Modifica barra laterale");

    m.insert(("feed.following", Locale::It), "Seguiti");
    m.insert(("feed.following_desc", Locale::It), "Solo post principali");
    m.insert(("feed.following_replies", Locale::It), "Seguiti + Risposte");
    m.insert(("feed.following_replies_desc", Locale::It), "Tutti i post incluse le risposte");
    m.insert(("feed.global", Locale::It), "Globale");
    m.insert(("feed.global_desc", Locale::It), "Post da tutti");
    m.insert(("feed.your_lists", Locale::It), "I tuoi elenchi");
    m.insert(("feed.relay_feeds", Locale::It), "Feed dei relay");
    m.insert(("feed.refresh", Locale::It), "Aggiorna feed");
    m.insert(("feed.go", Locale::It), "Vai");
    m.insert(("feed.load_more_error", Locale::It), "Impossibile caricare altro — tocca per riprovare");
    m.insert(("feed.show_new_one", Locale::It), "Mostra 1 nuovo {item}");
    m.insert(("feed.show_new_many", Locale::It), "Mostra {count} nuovi {items}");
    m.insert(("feed.show_new_99_plus", Locale::It), "Mostra 99+ nuovi {items}");

    m.insert(("common.loading", Locale::It), "Caricamento...");
    m.insert(("common.sign_in_required", Locale::It), "Accesso richiesto");
    m.insert(("common.sign_in", Locale::It), "Accedi");
    m.insert(("common.go_back", Locale::It), "Torna indietro");
    m.insert(("common.cancel", Locale::It), "Annulla");
    m.insert(("common.save", Locale::It), "Salva");
    m.insert(("common.publish", Locale::It), "Pubblica");
    m.insert(("common.retry", Locale::It), "Riprova");
    m.insert(("common.refresh", Locale::It), "Aggiorna");
    m.insert(("common.preparing", Locale::It), "Preparazione di {item}");
    m.insert(
        ("common.initializing_desc", Locale::It),
        "nostr.blue si sta ancora inizializzando{subject}. Di solito richiede un momento all'avvio dell'app.",
    );
    m.insert(
        ("common.sign_in_to_access", Locale::It),
        "Accedi con la tua identità Nostr per accedere a {item}.",
    );

    m.insert(("settings.title", Locale::It), "Impostazioni");
    m.insert(("settings.subtitle", Locale::It), "Gestisci account, relay e preferenze");
    m.insert(("settings.account", Locale::It), "Account");
    m.insert(("settings.not_logged_in", Locale::It), "Accesso non effettuato");
    m.insert(("settings.login_from_home", Locale::It), "Vai alla home page per accedere");
    m.insert(("settings.theme", Locale::It), "Tema");
    m.insert(
        ("settings.theme_synced_desc", Locale::It),
        "La tua preferenza di tema è sincronizzata tra i dispositivi tramite NIP-78",
    );
    m.insert(
        ("settings.theme_local_desc", Locale::It),
        "Accedi per sincronizzare la tua preferenza di tema tra i dispositivi",
    );
    m.insert(("settings.theme_light", Locale::It), "Chiaro");
    m.insert(("settings.theme_dark", Locale::It), "Scuro");
    m.insert(("settings.theme_system", Locale::It), "Sistema");
    m.insert(("settings.syncing", Locale::It), "Sincronizzazione...");
    m.insert(("settings.sync_failed", Locale::It), "Sincronizzazione fallita");
    m.insert(("settings.synced_nip78", Locale::It), "Sincronizzato via NIP-78");
    m.insert(("settings.language", Locale::It), "Lingua");
    m.insert(
        ("settings.language_desc", Locale::It),
        "Scegli la lingua di visualizzazione per nostr.blue. Automatico segue la lingua del browser o del dispositivo.",
    );
    m.insert(("settings.language_auto", Locale::It), "Automatico (Sistema)");
    m.insert(("settings.language_detected", Locale::It), "Attualmente in uso: {language}");
    m.insert(("settings.workout_units", Locale::It), "Unità di allenamento");
    m.insert(
        ("settings.workout_units_desc", Locale::It),
        "Unità di distanza, dislivello e peso per schede ed editor degli allenamenti. Automatico segue la tua area.",
    );
    m.insert(("settings.units_auto", Locale::It), "Automatico");
    m.insert(("settings.units_metric", Locale::It), "Metrico");
    m.insert(("settings.units_imperial", Locale::It), "Imperiale");
    m.insert(("settings.content_moderation", Locale::It), "Moderazione contenuti");
    m.insert(("settings.content_moderation_desc", Locale::It), "Gestisci utenti bloccati e post silenziati");
    m.insert(("settings.blocked_users", Locale::It), "Utenti bloccati");

    m.insert(("mostro.actions", Locale::It), "Azioni");
    m.insert(("mostro.payout_invoice", Locale::It), "Fattura di Pagamento");
    m.insert(("mostro.submit_invoice", Locale::It), "Invia Fattura");
    m.insert(("mostro.generate_nwc", Locale::It), "Genera (NWC)");
    m.insert(("mostro.fiat_sent", Locale::It), "Fiat Inviato");
    m.insert(("mostro.release_sats", Locale::It), "Rilascia Sats");
    m.insert(("mostro.cancel_trade", Locale::It), "Annulla Scambio");
    m.insert(("mostro.accept_cancel", Locale::It), "Accetta Annullamento");
    m.insert(("mostro.open_dispute", Locale::It), "Apri Disputa");
    m.insert(("mostro.rate_counterpart", Locale::It), "Valuta Controparte");
    m.insert(("mostro.submit_rating", Locale::It), "Invia Valutazione");
    m.insert(("mostro.pay_bond", Locale::It), "Paga Cauzione");
    m.insert(("mostro.claim_bond", Locale::It), "Richiedi Pagamento Cauzione");
    m.insert(("mostro.take_with_mostro", Locale::It), "Prendi con Mostro →");
    m.insert(("mostro.taking", Locale::It), "Prendendo…");
    m.insert(("mostro.specify_amount", Locale::It), "Specifica Importo");
    m.insert(("mostro.take_order", Locale::It), "Prendi Ordine");
    m.insert(("mostro.payout_invoice_optional", Locale::It), "Fattura di Pagamento (opzionale)");
    m.insert(("mostro.skip", Locale::It), "Salta");
    m.insert(("mostro.confirm_release_title", Locale::It), "Rilascia Sats");
    m.insert(
        ("mostro.confirm_release_body", Locale::It),
        "Confermi il rilascio dei sats della fattura di deposito alla controparte?",
    );
    m.insert(("mostro.release", Locale::It), "Rilascia");
    m.insert(("mostro.dont_release", Locale::It), "Non Rilasciare");
    m.insert(("mostro.confirm_cancel_title", Locale::It), "Annulla Scambio");
    m.insert(
        ("mostro.confirm_cancel_body", Locale::It),
        "Richiedere annullamento cooperativo? La controparte deve accettare.",
    );
    m.insert(("mostro.yes_cancel", Locale::It), "Sì, Annulla");
    m.insert(("mostro.keep_trade", Locale::It), "Mantieni Scambio");
    m.insert(("mostro.switch_daemon", Locale::It), "Cambiare daemon Mostro?");
    m.insert(("mostro.switch_and_take", Locale::It), "Cambia e Prendi");
    m.insert(("mostro.preferences", Locale::It), "Preferenze");
    m.insert(("mostro.default_fiat", Locale::It), "Valuta Fiat Predefinita");
    m.insert(("mostro.default_ln_address", Locale::It), "Indirizzo Lightning Predefinito");
    m.insert(("mostro.notifications_label", Locale::It), "Notifiche");
    m.insert(("mostro.trade_updates", Locale::It), "Aggiornamenti scambi");
    m.insert(("mostro.chat_messages", Locale::It), "Messaggi chat");
    m.insert(("mostro.dispute_updates", Locale::It), "Aggiornamenti dispute");
    m.insert(("mostro.sound", Locale::It), "Suono");
    m.insert(("mostro.vibration", Locale::It), "Vibrazione");
    m.insert(("mostro.history_expiration", Locale::It), "Scadenza cronologia scambi");
    m.insert(("mostro.save_preferences", Locale::It), "Salva Preferenze");
    m.insert(("mostro.enable_notifications", Locale::It), "Abilita Notifiche");
    m.insert(("mostro.notifications_enabled", Locale::It), "✓ Notifiche abilitate");
    m.insert(("mostro.progress", Locale::It), "Avanzamento");
    m.insert(("mostro.in_dispute", Locale::It), "In Disputa");
    m.insert(("mostro.cancel_pending", Locale::It), "Cancellazione in Sospeso");
    m.insert(("mostro.canceled", Locale::It), "Annullato");
    m.insert(("mostro.mutual_cancel", Locale::It), "Annullamento Reciproco");
    m.insert(("mostro.admin_canceled", Locale::It), "Annullato dall'Admin");
    m.insert(("mostro.expired", Locale::It), "Scaduto");
    m.insert(("mostro.chat", Locale::It), "Chat");
    m.insert(
        ("mostro.chat_locked", Locale::It),
        "La chat si sblocca quando entrambe le parti confermano.",
    );
    m.insert(("mostro.no_messages", Locale::It), "Nessun messaggio");
    m.insert(("mostro.download", Locale::It), "Scarica");
    m.insert(("mostro.downloading", Locale::It), "Scaricamento…");
    m.insert(("mostro.download_encrypted", Locale::It), "Scarica (crittografato)");
    m.insert(("mostro.no_reputation", Locale::It), "Nessun dato di reputazione");
    m.insert(("mostro.counterparty", Locale::It), "Controparte");
    m.insert(("mostro.rate_received_title", Locale::It), "Valutazione ricevuta");
    m.insert(
        ("mostro.rate_received_body", Locale::It),
        "Hai ricevuto una valutazione di {stars} stelle dalla controparte.",
    );

    // =========================================================================
    // German (De)
    // =========================================================================

    m.insert(("nav.home", Locale::De), "Startseite");
    m.insert(("nav.explore", Locale::De), "Entdecken");
    m.insert(("nav.articles", Locale::De), "Artikel");
    m.insert(("nav.music", Locale::De), "Musik");
    m.insert(("nav.photos", Locale::De), "Fotos");
    m.insert(("nav.videos", Locale::De), "Videos");
    m.insert(("nav.live", Locale::De), "Live");
    m.insert(("nav.verts", Locale::De), "Verts");
    m.insert(("nav.notifications", Locale::De), "Benachrichtigungen");
    m.insert(("nav.messages", Locale::De), "Nachrichten");
    m.insert(("nav.bookmarks", Locale::De), "Lesezeichen");
    m.insert(("nav.profile", Locale::De), "Profil");
    m.insert(("nav.settings", Locale::De), "Einstellungen");
    m.insert(("nav.voice_messages", Locale::De), "Sprachnachrichten");
    m.insert(("nav.polls", Locale::De), "Umfragen");
    m.insert(("nav.workouts", Locale::De), "Workouts");
    m.insert(("nav.web_bookmarks", Locale::De), "Web-Lesezeichen");
    m.insert(("nav.podcasts", Locale::De), "Podcasts");
    m.insert(("nav.radio", Locale::De), "Radio");
    m.insert(("nav.cashu", Locale::De), "Cashu");
    m.insert(("nav.scruple_wallet", Locale::De), "Scruple-Wallet");
    m.insert(("nav.bch_wallet", Locale::De), "Bitcoin Cash");
    m.insert(("nav.spark_wallet", Locale::De), "Spark Wallet");
    m.insert(("nav.mostro", Locale::De), "Mostro");
    m.insert(("nav.communities", Locale::De), "Communities");
    m.insert(("nav.topics", Locale::De), "Themen");
    m.insert(("nav.events", Locale::De), "Veranstaltungen");
    m.insert(("nav.calendar", Locale::De), "Kalender");
    m.insert(("nav.recipes", Locale::De), "Rezepte");
    m.insert(("nav.pinboards", Locale::De), "Pinnwände");
    m.insert(("nav.trending", Locale::De), "Trends");
    m.insert(("nav.nips", Locale::De), "NIPs");
    m.insert(("nav.badges", Locale::De), "Abzeichen");
    m.insert(("nav.attestations", Locale::De), "Attestierungen");
    m.insert(("nav.citations", Locale::De), "Zitate");
    m.insert(("nav.code", Locale::De), "Code");
    m.insert(("nav.lists", Locale::De), "Listen");
    m.insert(("nav.packs", Locale::De), "Pakete");
    m.insert(("nav.chats", Locale::De), "Chats");
    m.insert(("nav.dvm", Locale::De), "DVM");
    m.insert(("nav.wiki", Locale::De), "Wiki");
    m.insert(("nav.groups", Locale::De), "Gruppen");
    m.insert(("nav.publications", Locale::De), "Publikationen");
    m.insert(("nav.shop", Locale::De), "Marktplatz");
    m.insert(("nav.blossom", Locale::De), "Blossom");
    m.insert(("nav.sites", Locale::De), "Seiten");
    m.insert(("nav.bible", Locale::De), "Bibel");
    m.insert(("nav.quran", Locale::De), "Koran");
    m.insert(("nav.faith", Locale::De), "Glaube");
    m.insert(("nav.highlights", Locale::De), "Markierungen");
    m.insert(("nav.ai_chat", Locale::De), "KI-Chat");
    m.insert(("nav.nests", Locale::De), "Nests");
    m.insert(("nav.weather", Locale::De), "Wetter");
    m.insert(("nav.games", Locale::De), "Spiele");
    m.insert(("nav.places", Locale::De), "Orte");
    m.insert(("nav.maps", Locale::De), "Karten");
    m.insert(("nav.more", Locale::De), "Mehr");
    m.insert(("nav.edit_sidebar", Locale::De), "Seitenleiste bearbeiten");

    m.insert(("feed.following", Locale::De), "Folge ich");
    m.insert(("feed.following_desc", Locale::De), "Nur Hauptbeiträge");
    m.insert(("feed.following_replies", Locale::De), "Folge ich + Antworten");
    m.insert(("feed.following_replies_desc", Locale::De), "Alle Beiträge inklusive Antworten");
    m.insert(("feed.global", Locale::De), "Global");
    m.insert(("feed.global_desc", Locale::De), "Beiträge von allen");
    m.insert(("feed.your_lists", Locale::De), "Deine Listen");
    m.insert(("feed.relay_feeds", Locale::De), "Relay-Feeds");
    m.insert(("feed.refresh", Locale::De), "Feed aktualisieren");
    m.insert(("feed.go", Locale::De), "Los");
    m.insert(("feed.load_more_error", Locale::De), "Konnte nicht mehr laden — tippen zum Wiederholen");
    m.insert(("feed.show_new_one", Locale::De), "1 neues {item} anzeigen");
    m.insert(("feed.show_new_many", Locale::De), "{count} neue {items} anzeigen");
    m.insert(("feed.show_new_99_plus", Locale::De), "99+ neue {items} anzeigen");

    m.insert(("common.loading", Locale::De), "Wird geladen...");
    m.insert(("common.sign_in_required", Locale::De), "Anmeldung erforderlich");
    m.insert(("common.sign_in", Locale::De), "Anmelden");
    m.insert(("common.go_back", Locale::De), "Zurück");
    m.insert(("common.cancel", Locale::De), "Abbrechen");
    m.insert(("common.save", Locale::De), "Speichern");
    m.insert(("common.publish", Locale::De), "Veröffentlichen");
    m.insert(("common.retry", Locale::De), "Erneut versuchen");
    m.insert(("common.refresh", Locale::De), "Aktualisieren");
    m.insert(("common.preparing", Locale::De), "{item} wird vorbereitet");
    m.insert(
        ("common.initializing_desc", Locale::De),
        "nostr.blue wird noch initialisiert{subject}. Das dauert nach dem App-Start normalerweise nur einen Moment.",
    );
    m.insert(
        ("common.sign_in_to_access", Locale::De),
        "Melde dich mit deiner Nostr-Identität an, um auf {item} zuzugreifen.",
    );

    m.insert(("settings.title", Locale::De), "Einstellungen");
    m.insert(("settings.subtitle", Locale::De), "Verwalte dein Konto, Relays und Einstellungen");
    m.insert(("settings.account", Locale::De), "Konto");
    m.insert(("settings.not_logged_in", Locale::De), "Nicht angemeldet");
    m.insert(("settings.login_from_home", Locale::De), "Gehe zur Startseite, um dich anzumelden");
    m.insert(("settings.theme", Locale::De), "Design");
    m.insert(
        ("settings.theme_synced_desc", Locale::De),
        "Dein Design wird über NIP-78 geräteübergreifend synchronisiert",
    );
    m.insert(
        ("settings.theme_local_desc", Locale::De),
        "Melde dich an, um dein Design geräteübergreifend zu synchronisieren",
    );
    m.insert(("settings.theme_light", Locale::De), "Hell");
    m.insert(("settings.theme_dark", Locale::De), "Dunkel");
    m.insert(("settings.theme_system", Locale::De), "System");
    m.insert(("settings.syncing", Locale::De), "Synchronisiere...");
    m.insert(("settings.sync_failed", Locale::De), "Synchronisierung fehlgeschlagen");
    m.insert(("settings.synced_nip78", Locale::De), "Über NIP-78 synchronisiert");
    m.insert(("settings.language", Locale::De), "Sprache");
    m.insert(
        ("settings.language_desc", Locale::De),
        "Wähle die Anzeigesprache für nostr.blue. Automatisch folgt der Sprache deines Browsers oder Geräts.",
    );
    m.insert(("settings.language_auto", Locale::De), "Automatisch (System)");
    m.insert(("settings.language_detected", Locale::De), "Aktuell aktiv: {language}");
    m.insert(("settings.workout_units", Locale::De), "Workout-Einheiten");
    m.insert(
        ("settings.workout_units_desc", Locale::De),
        "Distanz-, Höhen- und Gewichtseinheiten für Workout-Karten und den Editor. Automatisch folgt deiner Region.",
    );
    m.insert(("settings.units_auto", Locale::De), "Automatisch");
    m.insert(("settings.units_metric", Locale::De), "Metrisch");
    m.insert(("settings.units_imperial", Locale::De), "Imperial");
    m.insert(("settings.content_moderation", Locale::De), "Inhaltsmoderation");
    m.insert(("settings.content_moderation_desc", Locale::De), "Blockierte Nutzer und stummgeschaltete Beiträge verwalten");
    m.insert(("settings.blocked_users", Locale::De), "Blockierte Nutzer");

    m.insert(("mostro.actions", Locale::De), "Aktionen");
    m.insert(("mostro.payout_invoice", Locale::De), "Auszahlungsrechnung");
    m.insert(("mostro.submit_invoice", Locale::De), "Rechnung einreichen");
    m.insert(("mostro.generate_nwc", Locale::De), "Erzeugen (NWC)");
    m.insert(("mostro.fiat_sent", Locale::De), "Fiat gesendet");
    m.insert(("mostro.release_sats", Locale::De), "Sats freigeben");
    m.insert(("mostro.cancel_trade", Locale::De), "Handel abbrechen");
    m.insert(("mostro.accept_cancel", Locale::De), "Abbruch akzeptieren");
    m.insert(("mostro.open_dispute", Locale::De), "Streitfall eröffnen");
    m.insert(("mostro.rate_counterpart", Locale::De), "Gegenpartei bewerten");
    m.insert(("mostro.submit_rating", Locale::De), "Bewertung absenden");
    m.insert(("mostro.pay_bond", Locale::De), "Kaution zahlen");
    m.insert(("mostro.claim_bond", Locale::De), "Kaution-Auszahlung beantragen");
    m.insert(("mostro.take_with_mostro", Locale::De), "Mit Mostro nehmen →");
    m.insert(("mostro.taking", Locale::De), "Wird genommen…");
    m.insert(("mostro.specify_amount", Locale::De), "Betrag angeben");
    m.insert(("mostro.take_order", Locale::De), "Bestellung annehmen");
    m.insert(("mostro.payout_invoice_optional", Locale::De), "Auszahlungsrechnung (optional)");
    m.insert(("mostro.skip", Locale::De), "Überspringen");
    m.insert(("mostro.confirm_release_title", Locale::De), "Sats freigeben");
    m.insert(
        ("mostro.confirm_release_body", Locale::De),
        "Freigabe der Sats aus der hinterlegten Rechnung an die Gegenpartei bestätigen?",
    );
    m.insert(("mostro.release", Locale::De), "Freigeben");
    m.insert(("mostro.dont_release", Locale::De), "Nicht freigeben");
    m.insert(("mostro.confirm_cancel_title", Locale::De), "Handel abbrechen");
    m.insert(
        ("mostro.confirm_cancel_body", Locale::De),
        "Kooperativen Abbruch anfordern? Die Gegenpartei muss zustimmen.",
    );
    m.insert(("mostro.yes_cancel", Locale::De), "Ja, abbrechen");
    m.insert(("mostro.keep_trade", Locale::De), "Handel beibehalten");
    m.insert(("mostro.switch_daemon", Locale::De), "Mostro-Daemon wechseln?");
    m.insert(("mostro.switch_and_take", Locale::De), "Wechseln & annehmen");
    m.insert(("mostro.preferences", Locale::De), "Einstellungen");
    m.insert(("mostro.default_fiat", Locale::De), "Standard-Fiatwährung");
    m.insert(("mostro.default_ln_address", Locale::De), "Standard-Lightning-Adresse");
    m.insert(("mostro.notifications_label", Locale::De), "Benachrichtigungen");
    m.insert(("mostro.trade_updates", Locale::De), "Handels-Updates");
    m.insert(("mostro.chat_messages", Locale::De), "Chat-Nachrichten");
    m.insert(("mostro.dispute_updates", Locale::De), "Streitfall-Updates");
    m.insert(("mostro.sound", Locale::De), "Ton");
    m.insert(("mostro.vibration", Locale::De), "Vibration");
    m.insert(("mostro.history_expiration", Locale::De), "Ablauf des Handelsverlaufs");
    m.insert(("mostro.save_preferences", Locale::De), "Einstellungen speichern");
    m.insert(("mostro.enable_notifications", Locale::De), "Benachrichtigungen aktivieren");
    m.insert(("mostro.notifications_enabled", Locale::De), "✓ Benachrichtigungen sind aktiviert");
    m.insert(("mostro.progress", Locale::De), "Fortschritt");
    m.insert(("mostro.in_dispute", Locale::De), "Im Streitfall");
    m.insert(("mostro.cancel_pending", Locale::De), "Abbruch ausstehend");
    m.insert(("mostro.canceled", Locale::De), "Abgebrochen");
    m.insert(("mostro.mutual_cancel", Locale::De), "Einvernehmlicher Abbruch");
    m.insert(("mostro.admin_canceled", Locale::De), "Vom Admin abgebrochen");
    m.insert(("mostro.expired", Locale::De), "Abgelaufen");
    m.insert(("mostro.chat", Locale::De), "Chat");
    m.insert(
        ("mostro.chat_locked", Locale::De),
        "Chat wird freigeschaltet, sobald beide Parteien bestätigen.",
    );
    m.insert(("mostro.no_messages", Locale::De), "Keine Nachrichten");
    m.insert(("mostro.download", Locale::De), "Herunterladen");
    m.insert(("mostro.downloading", Locale::De), "Wird heruntergeladen…");
    m.insert(("mostro.download_encrypted", Locale::De), "Herunterladen (verschlüsselt)");
    m.insert(("mostro.no_reputation", Locale::De), "Keine Reputationsdaten");
    m.insert(("mostro.counterparty", Locale::De), "Gegenpartei");
    m.insert(("mostro.rate_received_title", Locale::De), "Bewertung erhalten");
    m.insert(
        ("mostro.rate_received_body", Locale::De),
        "Du hast eine {stars}-Sterne-Bewertung von der Gegenpartei erhalten.",
    );

    // =========================================================================
    // French (Fr)
    // =========================================================================

    m.insert(("nav.home", Locale::Fr), "Accueil");
    m.insert(("nav.explore", Locale::Fr), "Explorer");
    m.insert(("nav.articles", Locale::Fr), "Articles");
    m.insert(("nav.music", Locale::Fr), "Musique");
    m.insert(("nav.photos", Locale::Fr), "Photos");
    m.insert(("nav.videos", Locale::Fr), "Vidéos");
    m.insert(("nav.live", Locale::Fr), "En direct");
    m.insert(("nav.verts", Locale::Fr), "Verticaux");
    m.insert(("nav.notifications", Locale::Fr), "Notifications");
    m.insert(("nav.messages", Locale::Fr), "Messages");
    m.insert(("nav.bookmarks", Locale::Fr), "Favoris");
    m.insert(("nav.profile", Locale::Fr), "Profil");
    m.insert(("nav.settings", Locale::Fr), "Paramètres");
    m.insert(("nav.voice_messages", Locale::Fr), "Messages vocaux");
    m.insert(("nav.polls", Locale::Fr), "Sondages");
    m.insert(("nav.workouts", Locale::Fr), "Entraînements");
    m.insert(("nav.web_bookmarks", Locale::Fr), "Favoris web");
    m.insert(("nav.podcasts", Locale::Fr), "Podcasts");
    m.insert(("nav.radio", Locale::Fr), "Radio");
    m.insert(("nav.cashu", Locale::Fr), "Cashu");
    m.insert(("nav.scruple_wallet", Locale::Fr), "Portefeuille Scruple");
    m.insert(("nav.bch_wallet", Locale::Fr), "Bitcoin Cash");
    m.insert(("nav.spark_wallet", Locale::Fr), "Spark Wallet");
    m.insert(("nav.mostro", Locale::Fr), "Mostro");
    m.insert(("nav.communities", Locale::Fr), "Communautés");
    m.insert(("nav.topics", Locale::Fr), "Sujets");
    m.insert(("nav.events", Locale::Fr), "Événements");
    m.insert(("nav.calendar", Locale::Fr), "Calendrier");
    m.insert(("nav.recipes", Locale::Fr), "Recettes");
    m.insert(("nav.pinboards", Locale::Fr), "Tableaux");
    m.insert(("nav.trending", Locale::Fr), "Tendances");
    m.insert(("nav.nips", Locale::Fr), "NIPs");
    m.insert(("nav.badges", Locale::Fr), "Badges");
    m.insert(("nav.attestations", Locale::Fr), "Attestations");
    m.insert(("nav.citations", Locale::Fr), "Citations");
    m.insert(("nav.code", Locale::Fr), "Code");
    m.insert(("nav.lists", Locale::Fr), "Listes");
    m.insert(("nav.packs", Locale::Fr), "Packs");
    m.insert(("nav.chats", Locale::Fr), "Salons");
    m.insert(("nav.dvm", Locale::Fr), "DVM");
    m.insert(("nav.wiki", Locale::Fr), "Wiki");
    m.insert(("nav.groups", Locale::Fr), "Groupes");
    m.insert(("nav.publications", Locale::Fr), "Publications");
    m.insert(("nav.shop", Locale::Fr), "Marché");
    m.insert(("nav.blossom", Locale::Fr), "Blossom");
    m.insert(("nav.sites", Locale::Fr), "Sites");
    m.insert(("nav.bible", Locale::Fr), "Bible");
    m.insert(("nav.quran", Locale::Fr), "Coran");
    m.insert(("nav.faith", Locale::Fr), "Foi");
    m.insert(("nav.highlights", Locale::Fr), "Extraits");
    m.insert(("nav.ai_chat", Locale::Fr), "Chat IA");
    m.insert(("nav.nests", Locale::Fr), "Nests");
    m.insert(("nav.weather", Locale::Fr), "Météo");
    m.insert(("nav.games", Locale::Fr), "Jeux");
    m.insert(("nav.places", Locale::Fr), "Lieux");
    m.insert(("nav.maps", Locale::Fr), "Cartes");
    m.insert(("nav.more", Locale::Fr), "Plus");
    m.insert(("nav.edit_sidebar", Locale::Fr), "Modifier la barre latérale");

    m.insert(("feed.following", Locale::Fr), "Abonnements");
    m.insert(("feed.following_desc", Locale::Fr), "Publications principales uniquement");
    m.insert(("feed.following_replies", Locale::Fr), "Abonnements + Réponses");
    m.insert(("feed.following_replies_desc", Locale::Fr), "Toutes les publications et réponses");
    m.insert(("feed.global", Locale::Fr), "Global");
    m.insert(("feed.global_desc", Locale::Fr), "Publications de tous");
    m.insert(("feed.your_lists", Locale::Fr), "Vos listes");
    m.insert(("feed.relay_feeds", Locale::Fr), "Flux de relais");
    m.insert(("feed.refresh", Locale::Fr), "Actualiser le flux");
    m.insert(("feed.go", Locale::Fr), "Aller");
    m.insert(("feed.load_more_error", Locale::Fr), "Impossible de charger plus — appuyer pour réessayer");
    m.insert(("feed.show_new_one", Locale::Fr), "Afficher 1 nouveau {item}");
    m.insert(("feed.show_new_many", Locale::Fr), "Afficher {count} nouveaux {items}");
    m.insert(("feed.show_new_99_plus", Locale::Fr), "Afficher 99+ nouveaux {items}");

    m.insert(("common.loading", Locale::Fr), "Chargement...");
    m.insert(("common.sign_in_required", Locale::Fr), "Connexion requise");
    m.insert(("common.sign_in", Locale::Fr), "Se connecter");
    m.insert(("common.go_back", Locale::Fr), "Retour");
    m.insert(("common.cancel", Locale::Fr), "Annuler");
    m.insert(("common.save", Locale::Fr), "Enregistrer");
    m.insert(("common.publish", Locale::Fr), "Publier");
    m.insert(("common.retry", Locale::Fr), "Réessayer");
    m.insert(("common.refresh", Locale::Fr), "Actualiser");
    m.insert(("common.preparing", Locale::Fr), "Préparation de {item}");
    m.insert(
        ("common.initializing_desc", Locale::Fr),
        "nostr.blue est encore en cours d'initialisation{subject}. Cela ne prend généralement qu'un instant au démarrage.",
    );
    m.insert(
        ("common.sign_in_to_access", Locale::Fr),
        "Connectez-vous avec votre identité Nostr pour accéder à {item}.",
    );

    m.insert(("settings.title", Locale::Fr), "Paramètres");
    m.insert(("settings.subtitle", Locale::Fr), "Gérez votre compte, vos relais et vos préférences");
    m.insert(("settings.account", Locale::Fr), "Compte");
    m.insert(("settings.not_logged_in", Locale::Fr), "Non connecté");
    m.insert(("settings.login_from_home", Locale::Fr), "Allez sur la page d'accueil pour vous connecter");
    m.insert(("settings.theme", Locale::Fr), "Thème");
    m.insert(
        ("settings.theme_synced_desc", Locale::Fr),
        "Votre préférence de thème est synchronisée entre vos appareils via NIP-78",
    );
    m.insert(
        ("settings.theme_local_desc", Locale::Fr),
        "Connectez-vous pour synchroniser votre préférence de thème entre vos appareils",
    );
    m.insert(("settings.theme_light", Locale::Fr), "Clair");
    m.insert(("settings.theme_dark", Locale::Fr), "Sombre");
    m.insert(("settings.theme_system", Locale::Fr), "Système");
    m.insert(("settings.syncing", Locale::Fr), "Synchronisation...");
    m.insert(("settings.sync_failed", Locale::Fr), "Échec de la synchronisation");
    m.insert(("settings.synced_nip78", Locale::Fr), "Synchronisé via NIP-78");
    m.insert(("settings.language", Locale::Fr), "Langue");
    m.insert(
        ("settings.language_desc", Locale::Fr),
        "Choisissez la langue d'affichage de nostr.blue. Automatique suit la langue de votre navigateur ou appareil.",
    );
    m.insert(("settings.language_auto", Locale::Fr), "Automatique (Système)");
    m.insert(("settings.language_detected", Locale::Fr), "Actuellement utilisé : {language}");
    m.insert(("settings.workout_units", Locale::Fr), "Unités d'entraînement");
    m.insert(
        ("settings.workout_units_desc", Locale::Fr),
        "Unités de distance, dénivelé et poids pour les fiches et l'éditeur d'entraînements. Automatique suit votre région.",
    );
    m.insert(("settings.units_auto", Locale::Fr), "Automatique");
    m.insert(("settings.units_metric", Locale::Fr), "Métrique");
    m.insert(("settings.units_imperial", Locale::Fr), "Impérial");
    m.insert(("settings.content_moderation", Locale::Fr), "Modération du contenu");
    m.insert(("settings.content_moderation_desc", Locale::Fr), "Gérez les utilisateurs bloqués et les publications masquées");
    m.insert(("settings.blocked_users", Locale::Fr), "Utilisateurs bloqués");

    m.insert(("mostro.actions", Locale::Fr), "Actions");
    m.insert(("mostro.payout_invoice", Locale::Fr), "Facture de paiement");
    m.insert(("mostro.submit_invoice", Locale::Fr), "Soumettre la facture");
    m.insert(("mostro.generate_nwc", Locale::Fr), "Générer (NWC)");
    m.insert(("mostro.fiat_sent", Locale::Fr), "Marquer fiat envoyé");
    m.insert(("mostro.release_sats", Locale::Fr), "Libérer les sats");
    m.insert(("mostro.cancel_trade", Locale::Fr), "Annuler l'échange");
    m.insert(("mostro.accept_cancel", Locale::Fr), "Accepter l'annulation");
    m.insert(("mostro.open_dispute", Locale::Fr), "Ouvrir un litige");
    m.insert(("mostro.rate_counterpart", Locale::Fr), "Évaluer la contrepartie");
    m.insert(("mostro.submit_rating", Locale::Fr), "Soumettre l'évaluation");
    m.insert(("mostro.pay_bond", Locale::Fr), "Payer la caution");
    m.insert(("mostro.claim_bond", Locale::Fr), "Réclamer le paiement de la caution");
    m.insert(("mostro.take_with_mostro", Locale::Fr), "Prendre avec Mostro →");
    m.insert(("mostro.taking", Locale::Fr), "En cours…");
    m.insert(("mostro.specify_amount", Locale::Fr), "Spécifier le montant");
    m.insert(("mostro.take_order", Locale::Fr), "Prendre l'ordre");
    m.insert(("mostro.payout_invoice_optional", Locale::Fr), "Facture de paiement (facultatif)");
    m.insert(("mostro.skip", Locale::Fr), "Passer");
    m.insert(("mostro.confirm_release_title", Locale::Fr), "Libérer les sats");
    m.insert(
        ("mostro.confirm_release_body", Locale::Fr),
        "La libération règle l'escrow Lightning et paie l'acheteur. \
         Cette action est irréversible — ne libérez qu'après avoir confirmé \
         la réception du paiement fiat.",
    );
    m.insert(("mostro.release", Locale::Fr), "Libérer");
    m.insert(("mostro.dont_release", Locale::Fr), "Ne pas libérer");
    m.insert(("mostro.confirm_cancel_title", Locale::Fr), "Annuler l'échange");
    m.insert(
        ("mostro.confirm_cancel_body", Locale::Fr),
        "Êtes-vous sûr de vouloir annuler cet échange ? La contrepartie sera notifiée.",
    );
    m.insert(("mostro.yes_cancel", Locale::Fr), "Oui, annuler");
    m.insert(("mostro.keep_trade", Locale::Fr), "Garder l'échange");
    m.insert(("mostro.switch_daemon", Locale::Fr), "Changer de daemon Mostro ?");
    m.insert(("mostro.switch_and_take", Locale::Fr), "Changer et prendre");
    m.insert(("mostro.preferences", Locale::Fr), "Préférences");
    m.insert(("mostro.default_fiat", Locale::Fr), "Monnaie fiat par défaut");
    m.insert(("mostro.default_ln_address", Locale::Fr), "Adresse Lightning par défaut");
    m.insert(("mostro.notifications_label", Locale::Fr), "Notifications");
    m.insert(("mostro.trade_updates", Locale::Fr), "Mises à jour des échanges");
    m.insert(("mostro.chat_messages", Locale::Fr), "Messages de chat");
    m.insert(("mostro.dispute_updates", Locale::Fr), "Mises à jour des litiges");
    m.insert(("mostro.sound", Locale::Fr), "Son");
    m.insert(("mostro.vibration", Locale::Fr), "Vibration");
    m.insert(("mostro.history_expiration", Locale::Fr), "Expiration de l'historique");
    m.insert(("mostro.save_preferences", Locale::Fr), "Sauvegarder les préférences");
    m.insert(("mostro.enable_notifications", Locale::Fr), "Activer les notifications");
    m.insert(("mostro.notifications_enabled", Locale::Fr), "✓ Les notifications sont activées");
    m.insert(("mostro.progress", Locale::Fr), "Progression");
    m.insert(("mostro.in_dispute", Locale::Fr), "En litige");
    m.insert(("mostro.cancel_pending", Locale::Fr), "Annulation en attente");
    m.insert(("mostro.canceled", Locale::Fr), "Annulé");
    m.insert(("mostro.mutual_cancel", Locale::Fr), "Annulation mutuelle");
    m.insert(("mostro.admin_canceled", Locale::Fr), "Annulé par l'admin");
    m.insert(("mostro.expired", Locale::Fr), "Expiré");
    m.insert(("mostro.chat", Locale::Fr), "Chat");
    m.insert(
        ("mostro.chat_locked", Locale::Fr),
        "Le chat sera disponible une fois l'échange actif et la contrepartie révélée.",
    );
    m.insert(("mostro.no_messages", Locale::Fr), "Aucun message pour le moment");
    m.insert(("mostro.download", Locale::Fr), "Télécharger");
    m.insert(("mostro.downloading", Locale::Fr), "Téléchargement…");
    m.insert(("mostro.download_encrypted", Locale::Fr), "Télécharger (chiffré)");
    m.insert(("mostro.no_reputation", Locale::Fr), "Aucune donnée de réputation");
    m.insert(("mostro.counterparty", Locale::Fr), "Contrepartie");
    m.insert(("mostro.rate_received_title", Locale::Fr), "Évaluation reçue");
    m.insert(
        ("mostro.rate_received_body", Locale::Fr),
        "Vous avez reçu une évaluation de {stars} étoiles de la contrepartie.",
    );

    m
}

/// Look up a translated string by key in the active locale.
///
/// Subscribes the calling Dioxus component to `ACTIVE_LOCALE`.
/// Falls back to English, then to the key itself.
pub fn tr(key: &str) -> String {
    let locale = *ACTIVE_LOCALE.read();
    tr_with_locale(key, locale)
}

/// Look up a translated string in the active locale and replace `{name}` placeholders.
pub fn tr_with_args(key: &str, args: &[(&str, &str)]) -> String {
    let locale = *ACTIVE_LOCALE.read();
    tr_with_locale_args(key, locale, args)
}

/// Pure translation function — no Dioxus runtime dependency. Used by `tr()` and by tests.
pub fn tr_with_locale(key: &str, locale: Locale) -> String {
    static STRINGS: std::sync::OnceLock<HashMap<(&'static str, Locale), &'static str>> =
        std::sync::OnceLock::new();
    let map = STRINGS.get_or_init(build_strings);
    map.get(&(key, locale))
        .copied()
        .or_else(|| map.get(&(key, Locale::En)).copied())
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

/// Sync `<html dir="ltr|rtl" lang="...">` on Web/WASM whenever the active locale changes.
pub fn apply_document_direction(locale: Locale) {
    #[cfg(feature = "web")]
    {
        if let Some(doc) = web_sys::window().and_then(|w| w.document())
            && let Some(root) = doc.document_element() {
                let _ = root.set_attribute("dir", locale.text_dir());
                let _ = root.set_attribute("lang", locale.code());
            }
    }
    #[cfg(not(feature = "web"))]
    let _ = locale;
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
    tr_plural_with_locale(base_key, *ACTIVE_LOCALE.read(), count, extra_args)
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
        assert_eq!(Locale::parse_code("ja-JP"), None);
        assert_eq!(Locale::from_str("ES"), Locale::Es);
        assert_eq!(Locale::from_str("unknown"), Locale::En);
        assert!(Locale::En.matches("en-US"));
        assert!(Locale::Es.matches("es"));
        assert!(!Locale::En.matches("es"));
    }

    #[test]
    fn test_resolve_locale_from_tags_priority() {
        assert_eq!(resolve_locale_from_tags(["ja-JP", "fr-CA", "en-US"]), Locale::Fr);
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
    }

    #[test]
    fn test_full_key_and_placeholder_parity_across_all_locales() {
        let m = build_strings();
        let all_keys: BTreeSet<&'static str> = m.keys().map(|(k, _)| *k).collect();
        assert!(!all_keys.is_empty());

        for key in &all_keys {
            let en = m
                .get(&(key, Locale::En))
                .unwrap_or_else(|| panic!("missing English canonical entry for key '{key}'"));
            assert!(!en.trim().is_empty(), "empty English entry for key '{key}'");
            let expected_placeholders = extract_placeholders(en);

            for locale in Locale::ALL {
                let value = m.get(&(key, locale)).unwrap_or_else(|| {
                    panic!("missing translation for key '{key}' in locale {:?}", locale)
                });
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
}
