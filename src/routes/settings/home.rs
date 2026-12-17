use super::account_section::render_account_info;
use super::bitcoin_section::BitcoinSettingsSection;
use super::cloud_backup_section::cloud_backup_section;
use super::negentropy_section::NegentropySyncSection;
use super::nwc_section::NwcSettingsSection;
use super::vanish_modal::DangerZoneSection;
use crate::components::ReactionDefaultsModal;
use crate::routes::Route;
use crate::stores::blossom_store::BlossomServersStoreStoreExt;
use crate::stores::settings_store::AppSettingsStoreExt;
use crate::stores::ui::i18n::{self, tr, tr_with_args, Locale};
use crate::stores::{
    auth_store, blossom_store, nostr_client, reactions_store, relay, settings_store, theme_store,
};
use dioxus::prelude::*;

/// Downloads management card (Android + Linux desktop only).
#[component]
fn DownloadsSettingsCard() -> Element {
    #[cfg(not(feature = "native"))]
    {
        return rsx! {};
    }
    #[cfg(feature = "native")]
    {
        rsx! {
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "📥 Downloads"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "On-device" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    "Store podcasts and music on this device for offline listening. Manage storage, auto-downloads, and sync."
                }
                Link {
                    to: Route::SettingsDownloads {},
                    class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                    div { class: "flex items-center gap-3",
                        span { class: "text-2xl", "⬇️" }
                        div {
                            span { class: "block font-medium text-gray-900 dark:text-white",
                                "Manage Downloads"
                            }
                            span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                "Storage, offline library, and auto-download"
                            }
                        }
                    }
                    span { class: "text-gray-400", "→" }
                }
            }
        }
    }
}

#[component]
pub fn Settings() -> Element {
    let theme = theme_store::THEME.read();
    let blossom_servers = blossom_store::BLOSSOM_SERVERS.resolve();
    let mut new_server_input = use_signal(String::new);
    let mut server_error = use_signal(|| None::<String>);
    let mut show_reactions_modal = use_signal(|| false);
    use_effect(move || {
        let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if is_authenticated && client_initialized {
            spawn(async move {
                log::info!("Loading settings from Nostr (NIP-78)...");
                if let Err(e) = settings_store::load_settings().await {
                    log::error!("Failed to load settings: {}", e);
                }
            });
        }
    });
    let auth = auth_store::AUTH_STATE.read();
    let reactions_guard = reactions_store::PREFERRED_REACTIONS.read();
    let mut blossom_save_status = use_signal(|| None::<String>);
    let mut proxy_input = use_signal(|| {
        settings_store::SETTINGS
            .peek()
            .proxy_url
            .clone()
            .unwrap_or_default()
    });
    let mut proxy_status = use_signal(|| None::<String>);
    let add_blossom_server = move |_| {
        let server_url = new_server_input.read().clone();
        if server_url.is_empty() {
            server_error.set(Some("Please enter a server URL".to_string()));
            return;
        }
        match blossom_store::add_server(server_url) {
            Ok(_) => {
                new_server_input.set(String::new());
                server_error.set(None);
            }
            Err(e) => {
                server_error.set(Some(e));
            }
        }
    };
    let remove_blossom_server = move |url: String| {
        blossom_store::remove_server(&url);
    };
    let publish_blossom_servers = move |_| {
        spawn(async move {
            blossom_save_status.set(Some("Publishing...".to_string()));
            match blossom_store::publish_user_servers().await {
                Ok(_) => {
                    blossom_save_status.set(Some("✅ Blossom servers published!".to_string()));
                    crate::platform::timer::sleep_ms(3000).await;
                    blossom_save_status.set(None);
                }
                Err(e) => {
                    blossom_save_status.set(Some(format!("❌ Failed: {}", e)));
                    crate::platform::timer::sleep_ms(7000).await;
                    blossom_save_status.set(None);
                }
            }
        });
    };
    rsx! {
        div { class: "space-y-6",
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                h2 { class: "text-2xl font-semibold text-gray-900 dark:text-white flex items-center gap-2",
                    crate::components::icons::SettingsIcon { class: "w-7 h-7" }
                    "{tr(\"settings.title\")}"
                }
                p { class: "text-gray-600 dark:text-gray-400 mt-2",
                    "{tr(\"settings.subtitle\")}"
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                h3 { class: "text-xl font-semibold mb-4 text-gray-900 dark:text-white flex items-center gap-2",
                    crate::components::icons::UserIcon { class: "w-6 h-6" }
                    "{tr(\"settings.account\")}"
                }
                if auth.is_authenticated {
                    render_account_info {}
                } else {
                    div { class: "text-center p-6 text-gray-500 dark:text-gray-400",
                        p { "{tr(\"settings.not_logged_in\")}" }
                        p { class: "mt-2 text-sm", "{tr(\"settings.login_from_home\")}" }
                    }
                }
            }
            {
                #[cfg(feature = "cashu")]
                {
                    rsx! { crate::components::cashu::LegacyWalletUpgradeBanner {} }
                }
                #[cfg(not(feature = "cashu"))]
                {
                    rsx! {}
                }
            }
            if auth.is_authenticated {
                div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                    div { class: "flex items-center justify-between gap-3 flex-wrap",
                        div {
                            h3 { class: "text-lg font-semibold text-gray-900 dark:text-white",
                                "🔑 Unified Funds Recovery Phrase"
                            }
                            p { class: "text-xs text-gray-600 dark:text-gray-400 mt-1",
                                if *crate::stores::onboarding::FUNDS_KEY_READY.read() {
                                    "Your 12-word BIP-39 Funds Phrase is configured and synced encrypted to your relays."
                                } else {
                                    "Configure a 12-word BIP-39 phrase to deterministically back up your Cashu wallet and Mostro P2P trades."
                                }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition",
                                onclick: move |_| {
                                    *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                                },
                                if *crate::stores::onboarding::FUNDS_KEY_READY.read() {
                                    "Update / Import Phrase"
                                } else {
                                    "Set Up Funds Phrase"
                                }
                            }
                            Link {
                                to: Route::Welcome {},
                                class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                "Guided Setup"
                            }
                        }
                    }
                }
            }
            {cloud_backup_section()}
            crate::components::web_vault_modal::WebVaultSettingsCard {}
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "🎨 {tr(\"settings.theme\")}"
                    }
                    if auth.is_authenticated {
                        div { class: "flex items-center gap-2 text-sm",
                            if *settings_store::SETTINGS_LOADING.read() {
                                span { class: "text-gray-500 dark:text-gray-400", "⏳ {tr(\"settings.syncing\")}" }
                            } else if let Some(err) = settings_store::SETTINGS_ERROR.read().as_ref() {
                                span { class: "text-red-500", title: "{err}", "⚠️ {tr(\"settings.sync_failed\")}" }
                            } else {
                                span { class: "text-green-500", "✓ {tr(\"settings.synced_nip78\")}" }
                            }
                        }
                    }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    if auth.is_authenticated {
                        "{tr(\"settings.theme_synced_desc\")}"
                    } else {
                        "{tr(\"settings.theme_local_desc\")}"
                    }
                }
                div { class: "flex gap-3",
                    button {
                        class: if matches!(*theme, theme_store::Theme::Light) { "flex-1 px-4 py-3 bg-blue-600 text-white rounded-lg font-medium" } else { "flex-1 px-4 py-3 bg-gray-200 dark:bg-gray-700 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-300 dark:hover:bg-gray-600 transition" },
                        onclick: move |_| theme_store::set_theme(theme_store::Theme::Light),
                        "☀️ {tr(\"settings.theme_light\")}"
                    }
                    button {
                        class: if matches!(*theme, theme_store::Theme::Dark) { "flex-1 px-4 py-3 bg-blue-600 text-white rounded-lg font-medium" } else { "flex-1 px-4 py-3 bg-gray-200 dark:bg-gray-700 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-300 dark:hover:bg-gray-600 transition" },
                        onclick: move |_| theme_store::set_theme(theme_store::Theme::Dark),
                        "🌙 {tr(\"settings.theme_dark\")}"
                    }
                    button {
                        class: if matches!(*theme, theme_store::Theme::System) { "flex-1 px-4 py-3 bg-blue-600 text-white rounded-lg font-medium" } else { "flex-1 px-4 py-3 bg-gray-200 dark:bg-gray-700 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-300 dark:hover:bg-gray-600 transition" },
                        onclick: move |_| theme_store::set_theme(theme_store::Theme::System),
                        "💻 {tr(\"settings.theme_system\")}"
                    }
                }
            }
            {
                let locale_override = *i18n::LOCALE_OVERRIDE.read();
                let active_locale = *i18n::ACTIVE_LOCALE.read();
                rsx! {
                    div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                        div { class: "flex items-center justify-between mb-4",
                            h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                                "🌐 {tr(\"settings.language\")}"
                            }
                            span { class: "text-xs text-gray-500 dark:text-gray-400",
                                "{tr_with_args(\"settings.language_detected\", &[(\"language\", active_locale.display_name())])}"
                            }
                        }
                        p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                            "{tr(\"settings.language_desc\")}"
                        }
                        div { class: "flex flex-wrap gap-2",
                            button {
                                class: if locale_override.is_none() {
                                    "px-4 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary font-medium text-sm transition"
                                } else {
                                    "px-4 py-2 rounded-lg border border-border hover:border-primary/50 text-sm transition"
                                },
                                onclick: move |_| i18n::set_locale_preference(None),
                                "{tr(\"settings.language_auto\")}"
                            }
                            for loc in Locale::ALL {
                                {
                                    let is_selected = locale_override == Some(loc);
                                    rsx! {
                                        button {
                                            key: "{loc.code()}",
                                            class: if is_selected {
                                                "px-4 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary font-medium text-sm transition"
                                            } else {
                                                "px-4 py-2 rounded-lg border border-border hover:border-primary/50 text-sm transition"
                                            },
                                            onclick: move |_| i18n::set_locale_preference(Some(loc)),
                                            "{loc.display_name()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            {
                #[cfg(feature = "ai_chat")]
                {
                    rsx! {
                        div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                            div { class: "flex items-center justify-between mb-4",
                                h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                                    "✨ AI"
                                }
                                span { class: "text-xs text-gray-500 dark:text-gray-400", "Local" }
                            }
                            p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                                "Manage AI providers, local model preferences, and chat persistence settings for this device."
                            }
                            Link {
                                to: Route::SettingsAi {},
                                class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                                div { class: "flex items-center gap-3",
                                    span { class: "text-2xl", "🤖" }
                                    div {
                                        span { class: "block font-medium text-gray-900 dark:text-white",
                                            "Manage AI Settings"
                                        }
                                        span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                            "Providers, API keys, and model defaults"
                                        }
                                    }
                                }
                                span { class: "text-gray-400", "→" }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "ai_chat"))]
                {
                    rsx! {}
                }
            }
            crate::components::map::MapPreferences {}
            {
                #[cfg(feature = "scripture")]
                {
                    let faith = settings_store::SETTINGS.resolve().faith().read().clone();
                    let faith_enabled = faith.is_active();
                    let sidebar_preview_label = if faith.is_bible_only() {
                        "Bible"
                    } else if faith.is_quran_only() {
                        "Quran"
                    } else {
                        "Faith"
                    };
                    let faith_for_toggle = faith.clone();
                    rsx! {
                        div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6 space-y-4",
                            div { class: "flex items-center justify-between gap-3",
                                div {
                                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white flex items-center gap-2",
                                        "📖 Faith & Scripture"
                                    }
                                    p { class: "text-sm text-gray-600 dark:text-gray-400 mt-1",
                                        "Enable the unified scripture reader, study tools, Verse of the Day, and public/private NIP-84 highlights. Tailors the sidebar and feel to your selection."
                                    }
                                }
                                label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                                    input {
                                        r#type: "checkbox",
                                        class: "sr-only peer",
                                        aria_label: "Enable Faith section",
                                        checked: faith_enabled,
                                        onchange: move |evt| {
                                            let mut next = faith_for_toggle.clone();
                                            next.enabled = evt.checked();
                                            if next.enabled && next.traditions.is_empty() {
                                                next.traditions.push(settings_store::FaithTradition::Bible);
                                            }
                                            spawn(async move {
                                                settings_store::update_faith_settings(next).await;
                                            });
                                        },
                                    }
                                    div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                                }
                            }
                            if faith_enabled {
                                div { class: "space-y-3 pt-3 border-t border-gray-200 dark:border-gray-700",
                                    div {
                                        p { class: "text-sm font-medium text-gray-900 dark:text-white mb-2",
                                            "Select Your Scripture(s)"
                                        }
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                            for trad in settings_store::FaithTradition::ALL.iter().copied() {
                                                {
                                                    let selected = faith.has(trad);
                                                    let faith_clone = faith.clone();
                                                    let can_disable = !selected || faith.traditions.len() > 1;
                                                    rsx! {
                                                        button {
                                                            key: "{trad.id()}",
                                                            r#type: "button",
                                                            disabled: !can_disable,
                                                            class: if selected {
                                                                "p-3.5 rounded-xl border-2 border-primary bg-primary/10 text-left transition"
                                                            } else {
                                                                "p-3.5 rounded-xl border border-border hover:border-primary/50 text-left transition"
                                                            },
                                                            onclick: move |_| {
                                                                let mut next = faith_clone.clone();
                                                                if let Some(pos) = next.traditions.iter().position(|t| *t == trad) {
                                                                    if next.traditions.len() > 1 {
                                                                        next.traditions.remove(pos);
                                                                    }
                                                                } else {
                                                                    next.traditions.push(trad);
                                                                }
                                                                next.enabled = true;
                                                                spawn(async move {
                                                                    settings_store::update_faith_settings(next).await;
                                                                });
                                                            },
                                                            div { class: "flex items-center justify-between gap-2",
                                                                span { class: "font-semibold text-sm text-foreground", "{trad.display_name()}" }
                                                                if selected {
                                                                    span { class: "text-xs font-medium text-primary", "✓ Enabled" }
                                                                } else {
                                                                    span { class: "text-xs text-muted-foreground", "Add" }
                                                                }
                                                            }
                                                            p { class: "text-xs text-muted-foreground mt-1", "{trad.subtitle()}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if faith.has_both() {
                                        div { class: "flex items-center justify-between gap-3 flex-wrap pt-2",
                                            span { class: "text-xs font-medium text-gray-600 dark:text-gray-400",
                                                "Default landing tab:"
                                            }
                                            div { class: "flex gap-2",
                                                for trad in settings_store::FaithTradition::ALL.iter().copied() {
                                                    {
                                                        let is_primary = faith.effective_primary() == trad;
                                                        let faith_clone = faith.clone();
                                                        rsx! {
                                                            button {
                                                                key: "primary-{trad.id()}",
                                                                r#type: "button",
                                                                class: if is_primary {
                                                                    "px-3 py-1 rounded-lg bg-primary text-primary-foreground text-xs font-semibold"
                                                                } else {
                                                                    "px-3 py-1 rounded-lg border border-border text-xs text-muted-foreground hover:text-foreground"
                                                                },
                                                                onclick: move |_| {
                                                                    let mut next = faith_clone.clone();
                                                                    next.primary_tradition = Some(trad);
                                                                    spawn(async move {
                                                                        settings_store::update_faith_settings(next).await;
                                                                    });
                                                                },
                                                                "{trad.display_name()}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 pt-2 text-xs text-gray-500 dark:text-gray-400 flex-wrap",
                                        span {
                                            "Sidebar shows as "
                                            strong { class: "text-foreground", "{sidebar_preview_label}" }
                                            if auth.is_authenticated { " · Synced encrypted via NIP-78" } else { " · Saved on this device" }
                                        }
                                        Link {
                                            to: Route::FaithHome { tab: None },
                                            class: "text-primary hover:underline font-medium",
                                            "Open {sidebar_preview_label} →"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "scripture"))]
                {
                    rsx! {}
                }
            }
            DownloadsSettingsCard {}
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "😊 Default Reactions"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-78" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    if auth.is_authenticated {
                        "Customize your preferred reaction emojis. The first emoji is used when you click the heart button."
                    } else {
                        "Login to customize and sync your reaction preferences across devices."
                    }
                }
                div { class: "flex flex-wrap gap-2 p-3 bg-muted rounded-lg mb-4",
                    for reaction in reactions_guard.iter().take(10) {
                        match reaction {
                            reactions_store::PreferredReaction::Standard { emoji } => rsx! {
                                span { class: "text-2xl", "{emoji}" }
                            },
                            reactions_store::PreferredReaction::Custom { shortcode, url } => rsx! {
                                if url.is_empty() {
                                    span { class: "text-sm text-gray-500", ":{shortcode}:" }
                                } else {
                                    img {
                                        class: "w-7 h-7 object-contain",
                                        src: "{url}",
                                        alt: ":{shortcode}:",
                                        loading: "lazy",
                                    }
                                }
                            },
                        }
                    }
                }
                button {
                    class: "px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-lg font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                    disabled: !auth.is_authenticated,
                    onclick: move |_| show_reactions_modal.set(true),
                    "✏️ Edit Defaults"
                }
                if auth.is_authenticated {
                    div { class: "mt-3 text-xs text-gray-500 dark:text-gray-400",
                        if reactions_store::REACTIONS_STATE.read().is_loading() {
                            "⏳ Loading..."
                        } else if reactions_store::REACTIONS_STATE.read().is_ready() {
                            "✓ Synced via NIP-78"
                        } else {
                            ""
                        }
                    }
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "🔔 Notification Sync"
                    }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    if auth.is_authenticated {
                        "Sync notification read status across devices using NIP-78. "
                        span { class: "text-gray-500 dark:text-gray-500 italic",
                            "Note: Sync data is public on Nostr relays."
                        }
                    } else {
                        "Login to sync notification read status across devices"
                    }
                }
                div { class: "flex items-center justify-between",
                    div { class: "flex items-center gap-3",
                        label { class: "relative inline-flex items-center cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: settings_store::SETTINGS.read().sync_notifications,
                                disabled: !auth.is_authenticated,
                                onchange: move |evt| {
                                    let enabled = evt.checked();
                                    spawn(async move {
                                        settings_store::update_notification_sync(enabled).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                        }
                        span { class: "text-sm font-medium text-gray-900 dark:text-white",
                            {
                                let is_enabled = settings_store::SETTINGS.read().sync_notifications;
                                if is_enabled { "Enabled" } else { "Disabled" }
                            }
                        }
                    }
                    {
                        let sync_enabled = settings_store::SETTINGS.read().sync_notifications;
                        if auth.is_authenticated && sync_enabled {
                            rsx! {
                                span { class: "text-xs text-green-500", "✓ Syncing" }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }
            }
            NegentropySyncSection {}
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "🏷️ Client Tag"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-89" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    if auth.is_authenticated {
                        "Add a standardized client tag to events published by nostr.blue for interoperability with other clients."
                    } else {
                        "Login to control whether nostr.blue adds a client tag to events you publish."
                    }
                }
                div { class: "flex items-center justify-between",
                    div { class: "flex items-center gap-3",
                        label { class: "relative inline-flex items-center cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                aria_label: "Publish client tag",
                                checked: settings_store::SETTINGS.read().publish_client_tag,
                                disabled: !auth.is_authenticated || *settings_store::SETTINGS_LOADING.read(),
                                onchange: move |evt| {
                                    if *settings_store::SETTINGS_LOADING.read() {
                                        return;
                                    }
                                    let enabled = evt.checked();
                                    spawn(async move {
                                        settings_store::update_publish_client_tag(enabled).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                        }
                        span { class: "text-sm font-medium text-gray-900 dark:text-white",
                            "Publish client tag"
                        }
                        span { class: "text-sm text-gray-500 dark:text-gray-400",
                            if settings_store::SETTINGS.read().publish_client_tag {
                                "Enabled"
                            } else {
                                "Disabled"
                            }
                        }
                    }
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "📖 Stories"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "View receipts" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    if auth.is_authenticated {
                        "Sends an encrypted view receipt to each story's author when you watch their stories. Your write relays can see that you sent one. Off by default."
                    } else {
                        "Login to choose whether story authors are told that you watched their stories."
                    }
                }
                div { class: "flex items-center justify-between",
                    div { class: "flex items-center gap-3",
                        label { class: "relative inline-flex items-center cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                aria_label: "Let people see that I viewed their stories",
                                checked: settings_store::SETTINGS.read().story_view_receipts,
                                disabled: !auth.is_authenticated || *settings_store::SETTINGS_LOADING.read(),
                                onchange: move |evt| {
                                    if *settings_store::SETTINGS_LOADING.read() {
                                        return;
                                    }
                                    let enabled = evt.checked();
                                    spawn(async move {
                                        settings_store::update_story_view_receipts(enabled).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                        }
                        span { class: "text-sm font-medium text-gray-900 dark:text-white",
                            "Let people see that I viewed their stories"
                        }
                        span { class: "text-sm text-gray-500 dark:text-gray-400",
                            if settings_store::SETTINGS.read().story_view_receipts {
                                "Enabled"
                            } else {
                                "Disabled"
                            }
                        }
                    }
                }
                if *crate::stores::stories_store::receipts::DROPPED_BATCHES.read() > 0 {
                    p { class: "mt-3 text-xs text-gray-500 dark:text-gray-400",
                        "Some view receipts could not be sent and were dropped. Nothing is retried automatically."
                    }
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6 space-y-5",
                div { class: "flex items-center justify-between",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "🔒 Privacy & Network"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "IP Protection" }
                }
                div {
                    p { class: "text-sm font-medium text-gray-900 dark:text-white mb-1",
                        "Link Preview Auto-Loading"
                    }
                    p { class: "text-sm text-gray-600 dark:text-gray-400 mb-3",
                        "Fetching OpenGraph previews contacts external websites directly. Restrict automatic fetches to accounts you follow or load previews only when clicked."
                    }
                    div { class: "flex flex-wrap gap-2",
                        for (policy, label) in [
                            (settings_store::LinkPreviewPolicy::Never, "Never (Click to load)"),
                            (settings_store::LinkPreviewPolicy::FollowsOnly, "Follows Only"),
                            (settings_store::LinkPreviewPolicy::Always, "Always"),
                        ] {
                            {
                                let selected = settings_store::SETTINGS.read().link_preview_policy == policy;
                                rsx! {
                                    button {
                                        key: "{label}",
                                        class: if selected {
                                            "px-4 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary font-medium text-sm transition"
                                        } else {
                                            "px-4 py-2 rounded-lg border border-border hover:border-primary/50 text-sm transition"
                                        },
                                        onclick: move |_| {
                                            spawn(async move {
                                                settings_store::update_link_preview_policy(policy).await;
                                            });
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "pt-4 border-t border-gray-200 dark:border-gray-700",
                    div { class: "flex items-center justify-between gap-4",
                        div {
                            p { class: "text-sm font-medium text-gray-900 dark:text-white mb-1",
                                "Brainstorm Web-of-Trust Search"
                            }
                            p { class: "text-xs text-gray-600 dark:text-gray-400",
                                "Rank search results and Marketplace Trusted Sellers through Brainstorm's GrapeRank Web of Trust (api.brainstorm.world & wss://search.brainstorm.world). Disable to stop all Brainstorm API requests."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                aria_label: "Enable Brainstorm Web-of-Trust search",
                                checked: settings_store::SETTINGS.read().enable_brainstorm_wot,
                                disabled: *settings_store::SETTINGS_LOADING.read(),
                                onchange: move |evt| {
                                    if *settings_store::SETTINGS_LOADING.read() {
                                        return;
                                    }
                                    let enabled = evt.checked();
                                    spawn(async move {
                                        settings_store::update_brainstorm_wot_enabled(enabled).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                        }
                    }
                }
                if cfg!(not(target_arch = "wasm32")) {
                    div { class: "pt-4 border-t border-gray-200 dark:border-gray-700 space-y-2",
                        p { class: "text-sm font-medium text-gray-900 dark:text-white",
                            "SOCKS5 / Tor Proxy"
                        }
                        p { class: "text-xs text-gray-600 dark:text-gray-400",
                            "Route relays and HTTP requests through a SOCKS5 proxy (e.g. socks5h://127.0.0.1:9050 for all traffic or onion://127.0.0.1:9050 for .onion relays only)."
                        }
                        div { class: "flex flex-wrap gap-2",
                            input {
                                class: "flex-1 min-w-56 px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-lg bg-white dark:bg-gray-700 text-gray-900 dark:text-white font-mono text-sm",
                                r#type: "text",
                                placeholder: "socks5h://127.0.0.1:9050",
                                value: "{proxy_input}",
                                oninput: move |evt| proxy_input.set(evt.value()),
                            }
                            button {
                                class: "px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-lg text-sm font-medium transition",
                                onclick: move |_| {
                                    let val = proxy_input.read().trim().to_string();
                                    spawn(async move {
                                        proxy_status.set(Some("Applying proxy...".to_string()));
                                        let arg = if val.is_empty() { None } else { Some(val) };
                                        match settings_store::update_proxy_url(arg).await {
                                            Ok(()) => proxy_status.set(Some("✓ Proxy updated and reconnected".to_string())),
                                            Err(e) => proxy_status.set(Some(format!("❌ {e}"))),
                                        }
                                    });
                                },
                                "Save & Reconnect"
                            }
                            if settings_store::SETTINGS.read().proxy_url.is_some() {
                                button {
                                    class: "px-3 py-2 border border-border rounded-lg text-sm hover:bg-accent transition",
                                    onclick: move |_| {
                                        proxy_input.set(String::new());
                                        spawn(async move {
                                            match settings_store::update_proxy_url(None).await {
                                                Ok(()) => proxy_status.set(Some("✓ Proxy cleared".to_string())),
                                                Err(e) => proxy_status.set(Some(format!("❌ {e}"))),
                                            }
                                        });
                                    },
                                    "Clear"
                                }
                            }
                        }
                        if let Some(status) = proxy_status.read().as_ref() {
                            p { class: "text-xs text-gray-600 dark:text-gray-400", "{status}" }
                        }
                        if settings_store::SETTINGS.read().proxy_url.is_some() {
                            div { class: "mt-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-200 space-y-2",
                                p { class: "font-medium",
                                    "WebView media privacy notice"
                                }
                                p {
                                    "Relay WebSockets, HTTP APIs, NWC, NIP-46, Cashu mints, and Git clones are routed through your SOCKS5/Tor proxy (and silent background NIP-05, LNURL, third-party stats, and UDP Nests audio are disabled). However, inline images, audio, and video loaded directly by the system WebView bypass app-level SOCKS5 unless your OS routes all traffic via Tor/Orbot or a VPN."
                                }
                                if settings_store::SETTINGS.read().link_preview_policy
                                    != settings_store::LinkPreviewPolicy::Never
                                {
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 rounded bg-amber-600 hover:bg-amber-700 text-white font-medium transition",
                                        onclick: move |_| {
                                            spawn(async move {
                                                settings_store::update_link_preview_policy(
                                                    settings_store::LinkPreviewPolicy::Never,
                                                )
                                                .await;
                                            });
                                        },
                                        "Disable Link Previews for Maximum Privacy"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                h3 { class: "text-lg font-semibold text-gray-900 dark:text-white mb-2", "{tr(\"settings.workout_units\")}" }
                p { class: "text-sm text-gray-500 dark:text-gray-400 mb-4",
                    "{tr(\"settings.workout_units_desc\")}"
                }
                div { class: "flex gap-2",
                    for (value, label) in [
                        ("auto", tr("settings.units_auto")),
                        ("metric", tr("settings.units_metric")),
                        ("imperial", tr("settings.units_imperial")),
                    ] {
                        {
                            let current = settings_store::SETTINGS.read().workout_units.clone();
                            let selected =
                                if current.is_empty() { value == "auto" } else { current == value };
                            rsx! {
                                button {
                                    key: "{value}",
                                    class: if selected {
                                        "px-4 py-2 rounded-lg border-2 border-primary bg-primary/10 text-primary font-medium text-sm transition"
                                    } else {
                                        "px-4 py-2 rounded-lg border border-border hover:border-primary/50 text-sm transition"
                                    },
                                    onclick: move |_| {
                                        let value = value.to_string();
                                        spawn(async move {
                                            settings_store::update_workout_units(value).await;
                                        });
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }
            NwcSettingsSection {}
            if auth.is_authenticated {
                div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                    div { class: "flex items-center justify-between mb-4",
                        h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                            "🛡️ {tr(\"settings.content_moderation\")}"
                        }
                        span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-36 & NIP-51 & NIP-56" }
                    }
                    p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                        "{tr(\"settings.content_moderation_desc\")}"
                    }
                    div { class: "space-y-2",
                        Link {
                            to: Route::SettingsBlocklist {},
                            class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                            div { class: "flex items-center gap-3",
                                span { class: "text-lg", "🚫" }
                                div {
                                    span { class: "block font-medium text-gray-900 dark:text-white",
                                        "{tr(\"settings.blocked_users\")}"
                                    }
                                    span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                        "Manage users you've blocked"
                                    }
                                }
                            }
                            span { class: "text-gray-400", "→" }
                        }
                        Link {
                            to: Route::SettingsMuted {},
                            class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                            div { class: "flex items-center gap-3",
                                span { class: "text-lg", "🔇" }
                                div {
                                    span { class: "block font-medium text-gray-900 dark:text-white",
                                        "Muted Posts"
                                    }
                                    span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                        "Manage posts you've muted or reported"
                                    }
                                }
                            }
                            span { class: "text-gray-400", "→" }
                        }
                        div { class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg",
                            div { class: "flex items-center gap-3",
                                span { class: "text-lg", "👁️" }
                                div {
                                    span { class: "block font-medium text-gray-900 dark:text-white",
                                        "Sensitive Content"
                                    }
                                    span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                        "Always show content warnings without blurring"
                                    }
                                }
                            }
                            div { class: "flex items-center gap-3",
                                label { class: "relative inline-flex items-center cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "sr-only peer",
                                        checked: settings_store::SETTINGS.read().show_sensitive_content,
                                        disabled: !auth.is_authenticated,
                                        onchange: move |evt| {
                                            let enabled = evt.checked();
                                            spawn(async move {
                                                settings_store::update_show_sensitive_content(enabled).await;
                                            });
                                        },
                                    }
                                    div { class: "w-11 h-6 bg-gray-300 dark:bg-gray-700 peer-focus:outline-hidden peer-focus:ring-4 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-800 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-blue-600" }
                                }
                                span { class: "text-sm font-medium text-gray-900 dark:text-white",
                                    {
                                        let is_enabled = settings_store::SETTINGS.read().show_sensitive_content;
                                        if is_enabled { "Enabled" } else { "Disabled" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if auth.is_authenticated {
                div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                    div { class: "flex items-center justify-between mb-4",
                        h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                            "Relay Management"
                        }
                        span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-65 & NIP-17" }
                    }
                    p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                        "Nostr relays are servers that store and distribute your posts. Configure which relays to use for reading content and publishing your notes."
                    }
                    Link {
                        to: Route::SettingsRelays {},
                        class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                        div { class: "flex items-center gap-3",
                            span { class: "text-2xl", "📡" }
                            div {
                                span { class: "block font-medium text-gray-900 dark:text-white",
                                    "Manage Relays"
                                }
                                span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                    {
                                        let general_count = relay::USER_RELAY_METADATA
                                            .read()
                                            .as_ref()
                                            .map(|m| m.relays.len())
                                            .unwrap_or(0);
                                        let dm_count = relay::USER_RELAY_METADATA
                                            .read()
                                            .as_ref()
                                            .map(|m| m.dm_relays.len())
                                            .unwrap_or(0);
                                        format!("{} general, {} DM relays configured", general_count, dm_count)
                                    }
                                }
                            }
                        }
                        span { class: "text-gray-400 text-xl", "→" }
                    }
                }
            }
            {
                #[cfg(feature = "mostro")]
                {
                    rsx! {
                        div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                            div { class: "flex items-center justify-between mb-4",
                                h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                                    "🤝 Mostro"
                                }
                            }
                            p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                                "Manage your Mostro P2P exchange keys, privacy mode, and mnemonic backup."
                            }
                            Link {
                                to: Route::SettingsMostro {},
                                class: "flex items-center justify-between p-4 bg-gray-50 dark:bg-gray-700 rounded-lg hover:bg-gray-100 dark:hover:bg-gray-600 transition",
                                div { class: "flex items-center gap-3",
                                    span { class: "text-2xl", "🔑" }
                                    div {
                                        span { class: "block font-medium text-gray-900 dark:text-white",
                                            "Manage P2P Keys"
                                        }
                                        span { class: "block text-xs text-gray-500 dark:text-gray-400",
                                            "Privacy mode, mnemonic export, and reset"
                                        }
                                    }
                                }
                                span { class: "text-gray-400 text-xl", "→" }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "mostro"))]
                {
                    rsx! {}
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "🌸 Blossom Servers"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-B7 (kind 10063)" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    "Configure servers for image and media uploads. The first server in the list is used for uploads. "
                    if auth.is_authenticated {
                        "Your server list is synced across devices via Nostr."
                    } else {
                        "Login to sync your server list across devices."
                    }
                }
                div { class: "space-y-2 mb-4",
                    for (index , server) in blossom_servers.data().read().iter().enumerate() {
                        div {
                            key: "{server}",
                            class: "flex items-center justify-between p-3 bg-gray-50 dark:bg-gray-700 rounded-lg",
                            div { class: "flex items-center gap-2 flex-wrap",
                                if server == blossom_store::DEFAULT_SERVER {
                                    span { class: "px-2 py-1 bg-blue-100 dark:bg-blue-900 text-blue-800 dark:text-blue-200 text-xs font-medium rounded",
                                        "Default"
                                    }
                                }
                                if index == 0 {
                                    span { class: "px-2 py-1 bg-purple-100 dark:bg-purple-900 text-purple-800 dark:text-purple-200 text-xs font-medium rounded",
                                        "⭐ Preferred"
                                    }
                                }
                                span { class: "text-gray-900 dark:text-white font-mono text-sm",
                                    "{server}"
                                }
                            }
                            div { class: "flex items-center gap-2",
                                if index != 0 {
                                    button {
                                        class: "px-3 py-1 bg-gray-100 hover:bg-purple-100 dark:bg-gray-600 dark:hover:bg-purple-800 text-gray-700 dark:text-gray-200 rounded-lg text-sm transition",
                                        onclick: {
                                            let server = server.clone();
                                            move |_| blossom_store::set_as_preferred(&server)
                                        },
                                        "Set as Preferred"
                                    }
                                }
                                if blossom_servers.data().read().len() > 1 {
                                    button {
                                        class: "px-3 py-1 bg-red-100 hover:bg-red-200 dark:bg-red-900 dark:hover:bg-red-800 text-red-800 dark:text-red-200 rounded-lg text-sm transition",
                                        onclick: {
                                            let server = server.clone();
                                            move |_| remove_blossom_server(server.clone())
                                        },
                                        "Remove"
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-2",
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-4 py-2 border border-gray-300 dark:border-gray-600 rounded-lg bg-white dark:bg-gray-700 text-gray-900 dark:text-white focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://your-blossom-server.com",
                            value: "{new_server_input}",
                            oninput: move |evt| new_server_input.set(evt.value()),
                        }
                        button {
                            class: "px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-lg font-medium transition",
                            onclick: add_blossom_server,
                            "Add Server"
                        }
                    }
                    if let Some(err) = server_error.read().as_ref() {
                        div { class: "p-2 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded text-sm",
                            "❌ {err}"
                        }
                    }
                }
                div { class: "flex items-center justify-between gap-4 pt-4 mt-4 border-t border-gray-200 dark:border-gray-700",
                    div {
                        p { class: "text-sm font-medium text-gray-900 dark:text-white",
                            "Auto-mirror uploads to backup servers"
                        }
                        p { class: "text-xs text-gray-500 dark:text-gray-400",
                            "Automatically mirror public media to up to 2 backup servers in your list (BUD-04, local signers only; encrypted DM attachments are never mirrored)."
                        }
                    }
                    input {
                        r#type: "checkbox",
                        class: "h-5 w-5 rounded border-gray-300 text-blue-600 focus:ring-blue-500 shrink-0",
                        checked: *settings_store::SETTINGS.resolve().blossom_auto_mirror().read(),
                        onchange: move |evt| {
                            let enabled = evt.checked();
                            spawn(async move {
                                settings_store::update_blossom_auto_mirror(enabled).await;
                            });
                        },
                    }
                }
                if auth.is_authenticated {
                    div { class: "pt-4 border-t border-gray-200 dark:border-gray-700 mt-4",
                        button {
                            class: "w-full px-6 py-3 bg-green-600 hover:bg-green-700 text-white rounded-lg font-medium transition",
                            onclick: publish_blossom_servers,
                            "📤 Publish Server List to Nostr"
                        }
                        if let Some(status) = blossom_save_status.read().as_ref() {
                            div { class: "mt-3 p-3 bg-blue-100 dark:bg-blue-900 text-blue-800 dark:text-blue-200 rounded text-sm text-center",
                                "{status}"
                            }
                        }
                    }
                }
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "text-xl font-semibold text-gray-900 dark:text-white",
                        "₿ Bitcoin Settings"
                    }
                    span { class: "text-xs text-gray-500 dark:text-gray-400", "NIP-73 Content" }
                }
                p { class: "text-sm text-gray-600 dark:text-gray-400 mb-4",
                    "Configure how Bitcoin transactions and addresses are displayed. "
                    "Uses mempool.space API for transaction data. You can use your own self-hosted instance for privacy."
                }
                BitcoinSettingsSection {}
            }
            div { class: "bg-white dark:bg-gray-800 rounded-lg shadow-lg p-6",
                h3 { class: "text-xl font-semibold mb-4 text-gray-900 dark:text-white",
                    "ℹ️ About"
                }
                div { class: "space-y-2 text-sm text-gray-600 dark:text-gray-400",
                    p { "nostr.blue (Rust Edition) with NIP-65 Outbox Model" }
                    p { "Built with ❤️ using Rust, Dioxus, and rust-nostr" }
                    p { class: "pt-2",
                        a {
                            href: "https://github.com/rust-nostr/nostr",
                            target: "_blank",
                            class: "text-blue-600 dark:text-blue-400 hover:underline",
                            "rust-nostr on GitHub →"
                        }
                    }
                }
            }
            if auth.is_authenticated {
                DangerZoneSection {}
            }
        }
        if *show_reactions_modal.read() {
            ReactionDefaultsModal { on_close: move |_| show_reactions_modal.set(false) }
        }
    }
}
