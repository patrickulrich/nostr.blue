//! Category views for `/settings/account`, `/settings/appearance`,
//! `/settings/privacy`, `/settings/apps`, and `/settings/system`.
//!
//! Every view wraps cleanly inside [`SettingsShell`] and composes semantic
//! [`SettingsSectionCard`], [`SettingsToggleRow`], [`SettingsSegmentedRow`],
//! and [`SettingsNavRow`] primitives with zero raw Tailwind gray chrome and
//! zero raw emoji chrome.

use super::account_section::render_account_info;
use super::catalog::SettingsCategory;
use super::cloud_backup_section::cloud_backup_section;
use super::devtools_drawer::DevToolsLauncherCard;
use super::list_backup_section::ListBackupGuardSection;
use super::negentropy_section::NegentropySyncSection;
use super::settings_media::SettingsMediaSection;
use super::settings_sites::SettingsSitesSection;
use super::shell::SettingsShell;
use super::vanish_modal::DangerZoneSection;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CpuIcon, EditIcon, ExternalLinkIcon, HeartIcon,
    InfoIcon, LockIcon, ShieldIcon, SparklesIcon, SunIcon, TagIcon, UserIcon,
};
#[cfg(any(
    feature = "cashu",
    feature = "mostro",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
))]
use crate::components::icons::KeyIcon;
#[cfg(feature = "scripture")]
use crate::components::icons::GlobeIcon;
#[cfg(feature = "native")]
use crate::components::icons::DownloadIcon;
#[cfg(feature = "nests")]
use crate::components::icons::RadioIcon;
#[cfg(feature = "code_hosting")]
use crate::components::icons::CodeBracketIcon;
use crate::components::{
    ReactionDefaultsModal, SegmentedChoice, SettingsSectionCard,
    SettingsSegmentedRow, SettingsStatusPill, SettingsToggleRow, SettingsTone,
};
#[cfg(any(
    feature = "ai_chat",
    feature = "nests",
    feature = "code_hosting",
    feature = "native"
))]
use crate::components::SettingsNavRow;
use crate::routes::Route;
#[cfg(feature = "scripture")]
use crate::stores::settings_store::AppSettingsStoreExt;
use crate::stores::ui::i18n::{self, tr, tr_with_args, Locale};
use crate::stores::{auth_store, reactions_store, settings_store, theme_store};
use dioxus::prelude::*;

/// Shared Account & Security cards rendered on `/settings/account` and as the
/// desktop default detail pane of `/settings`.
#[component]
pub(super) fn AccountCategoryContent() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    #[cfg(any(
        feature = "cashu",
        feature = "mostro",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    let funds_ready = *crate::stores::onboarding::FUNDS_KEY_READY.read();

    rsx! {
        // 1. Account, Keys, Signer, Saved Accounts & NIP-13 PoW
        SettingsSectionCard {
            title: tr("settings.account"),
            description: Some(if auth.is_authenticated {
                "Manage your Nostr keys, saved account roster, active signer, and default NIP-13 Proof of Work.".to_string()
            } else {
                tr("settings.login_from_home")
            }),
            icon: Some(rsx! { UserIcon { class: "w-5 h-5".to_string() } }),
            tone: SettingsTone::Primary,

            if auth.is_authenticated {
                render_account_info {}
            } else {
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-6 text-center space-y-2",
                    p { class: "text-sm font-medium text-foreground", "{tr(\"settings.not_logged_in\")}" }
                    p { class: "text-xs text-muted-foreground", "{tr(\"settings.login_from_home\")}" }
                }
            }
        }

        // Legacy Cashu upgrade notice when applicable
        {
            #[cfg(feature = "cashu")]
            {
                rsx! { crate::routes::wallets_split::LegacyWalletUpgradeBannerLazy {} }
            }
            #[cfg(not(feature = "cashu"))]
            {
                rsx! {}
            }
        }

        // 2. Unified BIP-39 Funds Recovery Phrase (excluded in Play Store builds)
        {
            #[cfg(any(
                feature = "cashu",
                feature = "mostro",
                feature = "scruple",
                feature = "bch",
                feature = "spark"
            ))]
            {
                if auth.is_authenticated {
                    rsx! {
                        SettingsSectionCard {
                            title: "Unified Funds Recovery Phrase".to_string(),
                            description: Some(if funds_ready {
                                let count = crate::stores::onboarding::funds_mnemonic_word_count().unwrap_or(24);
                                format!("Your {count}-word BIP-39 Funds Phrase is configured and synced encrypted to your relays.")
                            } else {
                                "Configure a 24-word post-quantum BIP-39 phrase to deterministically back up your built-in wallets.".to_string()
                            }),
                            protocol_tag: Some("BIP-39 · Encrypted".to_string()),
                            icon: Some(rsx! { KeyIcon { class: "w-5 h-5".to_string() } }),
                            tone: if funds_ready { SettingsTone::Emerald } else { SettingsTone::Amber },
                            header_action: Some(rsx! {
                                SettingsStatusPill {
                                    label: if funds_ready { "Configured".to_string() } else { "Not set".to_string() },
                                    tone: if funds_ready { SettingsTone::Emerald } else { SettingsTone::Amber },
                                }
                            }),

                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                                    },
                                    if funds_ready {
                                        "Update / Import Phrase"
                                    } else {
                                        "Set Up Funds Phrase"
                                    }
                                }
                                Link {
                                    to: Route::Welcome {},
                                    class: "px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition",
                                    "Guided Setup"
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
            #[cfg(not(any(
                feature = "cashu",
                feature = "mostro",
                feature = "scruple",
                feature = "bch",
                feature = "spark"
            )))]
            {
                rsx! {}
            }
        }

        // 3. Encrypted Cloud Backup & Browser Web Vault
        {cloud_backup_section()}
        crate::components::web_vault_modal::WebVaultSettingsCard {}
    }
}

#[component]
pub fn SettingsAccount() -> Element {
    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Account,
            page_title: "Account & Security".to_string(),
            page_subtitle: Some("Identity, keys, saved accounts, vault, and recovery".to_string()),
            AccountCategoryContent {}
        }
    }
}

#[component]
pub fn SettingsAppearance() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let theme = *theme_store::THEME.read();
    let locale_override = *i18n::LOCALE_OVERRIDE.read();
    let active_locale = *i18n::ACTIVE_LOCALE.read();
    let reactions_guard = reactions_store::PREFERRED_REACTIONS.read();
    let mut show_reactions_modal = use_signal(|| false);

    let theme_val = match theme {
        theme_store::Theme::Light => "light",
        theme_store::Theme::Dark => "dark",
        theme_store::Theme::System => "system",
    };

    let current_units = settings_store::SETTINGS.read().workout_units.clone();
    let units_val = if current_units.is_empty() {
        "auto".to_string()
    } else {
        current_units
    };

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Appearance,
            page_title: tr("settings.appearance_title"),
            page_subtitle: Some("Theme, language, + launcher, sidebar, reactions, and units".to_string()),

            // 1. Theme & Language
            SettingsSectionCard {
                title: tr("settings.theme"),
                description: Some(if auth.is_authenticated {
                    tr("settings.theme_synced_desc")
                } else {
                    tr("settings.theme_local_desc")
                }),
                icon: Some(rsx! { SunIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Violet,

                SettingsSegmentedRow {
                    title: tr("settings.color_mode"),
                    options: vec![
                        SegmentedChoice::new("light", tr("settings.theme_light")),
                        SegmentedChoice::new("dark", tr("settings.theme_dark")),
                        SegmentedChoice::new("system", tr("settings.theme_system")),
                    ],
                    selected: theme_val.to_string(),
                    on_select: move |val: String| {
                        let next = match val.as_str() {
                            "light" => theme_store::Theme::Light,
                            "dark" => theme_store::Theme::Dark,
                            _ => theme_store::Theme::System,
                        };
                        theme_store::set_theme(next);
                    },
                }

                // Language / Locale
                div { class: "pt-4 border-t border-border/60 space-y-3",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div {
                            div { class: "text-sm font-medium text-foreground",
                                "{tr(\"settings.language\")}"
                            }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "{tr(\"settings.language_desc\")}"
                            }
                        }
                        SettingsStatusPill {
                            label: tr_with_args(
                                "settings.language_detected",
                                &[("language", active_locale.display_name())],
                            ),
                            tone: SettingsTone::Neutral,
                        }
                    }
                    div { class: "flex flex-wrap gap-2",
                        button {
                            r#type: "button",
                            class: if locale_override.is_none() {
                                "px-3.5 py-1.5 rounded-xl border border-blue-500/40 bg-blue-500/12 text-blue-600 dark:text-blue-400 font-semibold text-xs transition cursor-pointer"
                            } else {
                                "px-3.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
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
                                        r#type: "button",
                                        class: if is_selected {
                                            "px-3.5 py-1.5 rounded-xl border border-blue-500/40 bg-blue-500/12 text-blue-600 dark:text-blue-400 font-semibold text-xs transition cursor-pointer"
                                        } else {
                                            "px-3.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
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

            // 2. Navigation, Sidebar & + Create Launcher
            SettingsSectionCard {
                title: "Navigation & + Create Launcher".to_string(),
                description: Some("Customize your global + post launcher, pinned sidebar rail, and Fast Pass quick-access shortcuts. Changes sync encrypted across devices.".to_string()),
                protocol_tag: Some("NIP-78".to_string()),
                icon: Some(rsx! { SparklesIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Primary,

                SettingsToggleRow {
                    title: "Context-aware center button on +".to_string(),
                    description: Some("Adapts the center keystone orb to match the section you're viewing (e.g., Recipe, Nest, Article).".to_string()),
                    checked: crate::stores::create_menu_store::CREATE_MENU_PREFS.read().context_aware,
                    on_change: move |enabled| {
                        spawn(async move {
                            crate::stores::create_menu_store::set_context_aware(enabled).await;
                        });
                    },
                }

                div { class: "flex flex-wrap gap-2.5",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            *crate::stores::back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                        },
                        "Customize + Create Menu"
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            *crate::stores::back_navigation::SIDEBAR_CUSTOMIZER_OPEN.write() = true;
                        },
                        "Customize Sidebar"
                    }
                }
            }

            // 3. Default Reactions
            SettingsSectionCard {
                title: "Default Reactions".to_string(),
                description: Some(if auth.is_authenticated {
                    "Customize your preferred reaction emojis. The first reaction is used when you tap the heart button.".to_string()
                } else {
                    "Sign in to customize and sync your reaction preferences across devices.".to_string()
                }),
                protocol_tag: Some("NIP-78".to_string()),
                icon: Some(rsx! { HeartIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Destructive,
                header_action: Some(rsx! {
                    button {
                        r#type: "button",
                        title: "{tr(\"common.edit\")}",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition disabled:opacity-45 cursor-pointer",
                        disabled: !auth.is_authenticated,
                        onclick: move |_| show_reactions_modal.set(true),
                        EditIcon { class: "w-3.5 h-3.5".to_string() }
                        "Edit Defaults"
                    }
                }),

                div { class: "flex flex-wrap gap-2 p-3 rounded-xl bg-muted/40 border border-border/60",
                    for reaction in reactions_guard.iter().take(10) {
                        match reaction {
                            reactions_store::PreferredReaction::Standard { emoji } => rsx! {
                                span { class: "text-xl px-1", "{emoji}" }
                            },
                            reactions_store::PreferredReaction::Custom { shortcode, url } => rsx! {
                                if url.is_empty() {
                                    span { class: "text-xs text-muted-foreground", ":{shortcode}:" }
                                } else {
                                    img {
                                        class: "w-6 h-6 object-contain",
                                        src: "{url}",
                                        alt: ":{shortcode}:",
                                        loading: "lazy",
                                    }
                                }
                            },
                        }
                    }
                }
                if auth.is_authenticated {
                    div { class: "text-xs text-muted-foreground",
                        if reactions_store::REACTIONS_STATE.read().is_loading() {
                            "Syncing preferred reactions..."
                        } else if reactions_store::REACTIONS_STATE.read().is_ready() {
                            "{tr(\"settings.synced_nip78\")}"
                        }
                    }
                }
            }

            // 4. Faith & Scripture (feature-gated)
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
                    rsx! {
                        SettingsSectionCard {
                            title: "Faith & Scripture".to_string(),
                            description: Some("Enable the unified scripture reader, study tools, Verse of the Day, and public/private NIP-84 highlights.".to_string()),
                            protocol_tag: Some("NIP-84".to_string()),
                            icon: Some(rsx! { GlobeIcon { class: "w-5 h-5".to_string() } }),
                            tone: SettingsTone::Emerald,

                            SettingsToggleRow {
                                title: "Enable Faith section".to_string(),
                                description: Some(format!("Sidebar shows as {sidebar_preview_label}.")),
                                checked: faith_enabled,
                                on_change: move |checked| {
                                    let mut next = settings_store::SETTINGS.peek().faith.clone();
                                    next.enabled = checked;
                                    if next.enabled && next.traditions.is_empty() {
                                        next.traditions.push(settings_store::FaithTradition::Bible);
                                    }
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "settings_update_faith",
                                        async move {
                                            settings_store::update_faith_settings(next).await;
                                        },
                                    );
                                },
                            }

                            if faith_enabled {
                                div { class: "space-y-3 pt-2",
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                        for trad in settings_store::FaithTradition::ALL.iter().copied() {
                                            {
                                                let selected = faith.has(trad);
                                                let can_disable = !selected || faith.traditions.len() > 1;
                                                rsx! {
                                                    button {
                                                        key: "{trad.id()}",
                                                        r#type: "button",
                                                        disabled: !can_disable,
                                                        class: if selected {
                                                            "p-3.5 rounded-xl border-2 border-blue-500/60 bg-blue-500/[0.06] text-left transition cursor-pointer"
                                                        } else {
                                                            "p-3.5 rounded-xl border border-border hover:border-blue-500/40 text-left transition cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            let mut next = settings_store::SETTINGS.peek().faith.clone();
                                                            if let Some(pos) = next.traditions.iter().position(|t| *t == trad) {
                                                                if next.traditions.len() > 1 {
                                                                    next.traditions.remove(pos);
                                                                }
                                                            } else {
                                                                next.traditions.push(trad);
                                                            }
                                                            next.enabled = true;
                                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                                "settings_update_faith_tradition",
                                                                async move {
                                                                    settings_store::update_faith_settings(next).await;
                                                                },
                                                            );
                                                        },
                                                        div { class: "flex items-center justify-between gap-2",
                                                            span { class: "font-semibold text-sm text-foreground", "{trad.display_name()}" }
                                                            if selected {
                                                                SettingsStatusPill {
                                                                    label: "Enabled".to_string(),
                                                                    tone: SettingsTone::Emerald,
                                                                }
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
                                    if faith.has_both() {
                                        div { class: "flex items-center justify-between gap-3 flex-wrap pt-1",
                                            span { class: "text-xs font-medium text-muted-foreground", "Default landing tab:" }
                                            div { class: "flex gap-1.5",
                                                for trad in settings_store::FaithTradition::ALL.iter().copied() {
                                                    {
                                                        let is_primary = faith.effective_primary() == trad;
                                                        rsx! {
                                                            button {
                                                                key: "primary-{trad.id()}",
                                                                r#type: "button",
                                                                class: if is_primary {
                                                                    "px-3 py-1 rounded-lg bg-blue-600 text-white text-xs font-semibold cursor-pointer"
                                                                } else {
                                                                    "px-3 py-1 rounded-lg border border-border text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                                                                },
                                                                onclick: move |_| {
                                                                    let mut next = settings_store::SETTINGS.peek().faith.clone();
                                                                    next.primary_tradition = Some(trad);
                                                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                                                        "settings_update_faith_primary",
                                                                        async move {
                                                                            settings_store::update_faith_settings(next).await;
                                                                        },
                                                                    );
                                                                },
                                                                "{trad.display_name()}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-end",
                                        Link {
                                            to: Route::FaithHome { tab: None },
                                            class: "text-xs font-semibold text-blue-600 dark:text-blue-400 hover:underline",
                                            "Open {sidebar_preview_label}"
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

            // 5. Workout & Measurement Units
            SettingsSectionCard {
                title: tr("settings.workout_units"),
                description: Some(tr("settings.workout_units_desc")),
                icon: Some(rsx! { TagIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Neutral,

                SettingsSegmentedRow {
                    title: "Measurement System".to_string(),
                    options: vec![
                        SegmentedChoice::new("auto", tr("settings.units_auto")),
                        SegmentedChoice::new("metric", tr("settings.units_metric")),
                        SegmentedChoice::new("imperial", tr("settings.units_imperial")),
                    ],
                    selected: units_val,
                    on_select: move |value: String| {
                        spawn(async move {
                            settings_store::update_workout_units(value).await;
                        });
                    },
                }
            }

            // 6. Linux Desktop Integration & Updates (Desktop only)
            {
                #[cfg(feature = "desktop")]
                {
                    rsx! { DesktopLinuxIntegrationCard {} }
                }
                #[cfg(not(feature = "desktop"))]
                {
                    rsx! {}
                }
            }
        }

        if *show_reactions_modal.read() {
            ReactionDefaultsModal { on_close: move |_| show_reactions_modal.set(false) }
        }
    }
}

#[cfg(feature = "desktop")]
#[component]
fn DesktopLinuxIntegrationCard() -> Element {
    let mut entry_installed =
        use_signal(crate::platform::desktop_linux::is_linux_desktop_entry_installed);
    let mut entry_status = use_signal(|| Option::<String>::None);
    let mut update_checking = use_signal(|| false);
    let mut update_result =
        use_signal(|| Option::<Result<crate::platform::desktop_linux::ReleaseUpdateInfo, String>>::None);

    rsx! {
        SettingsSectionCard {
            title: "Linux Desktop Integration".to_string(),
            description: Some(
                "Register nostr:// URI links for AppImage or local installs and check for new releases."
                    .to_string(),
            ),
            icon: Some(rsx! { GlobeIcon { class: "w-5 h-5".to_string() } }),
            tone: SettingsTone::Primary,

            div { class: "flex items-center justify-between gap-3 flex-wrap",
                div {
                    div { class: "text-sm font-medium text-foreground",
                        "Register nostr:// Protocol Handler"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Writes ~/.local/share/applications/nostrblue.desktop so clicking nostr: links opens this window."
                    }
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 transition cursor-pointer",
                    onclick: move |_| {
                        match crate::platform::desktop_linux::install_linux_desktop_entry() {
                            Ok(path) => {
                                entry_installed.set(true);
                                entry_status.set(Some(format!("Installed handler at {path}")));
                            }
                            Err(err) => {
                                entry_status.set(Some(format!("Install failed: {err}")));
                            }
                        }
                    },
                    if *entry_installed.read() {
                        "Reinstall Handler"
                    } else {
                        "Install Handler"
                    }
                }
            }
            if let Some(msg) = entry_status.read().as_ref() {
                p { class: "text-xs text-muted-foreground", "{msg}" }
            }

            div { class: "pt-4 border-t border-border/60 flex items-center justify-between gap-3 flex-wrap",
                div {
                    div { class: "text-sm font-medium text-foreground",
                        "Application Updates (v{env!(\"CARGO_PKG_VERSION\")})"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Check GitHub Releases for a newer nostr.blue desktop version."
                    }
                }
                button {
                    r#type: "button",
                    disabled: *update_checking.read(),
                    class: "px-3.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition disabled:opacity-50 cursor-pointer",
                    onclick: move |_| {
                        update_checking.set(true);
                        spawn(async move {
                            let res = crate::platform::desktop_linux::check_latest_release(
                                env!("CARGO_PKG_VERSION"),
                            )
                            .await;
                            update_result.set(Some(res));
                            update_checking.set(false);
                        });
                    },
                    if *update_checking.read() {
                        "Checking..."
                    } else {
                        "Check for Updates"
                    }
                }
            }
            if let Some(res) = update_result.read().as_ref() {
                match res {
                    Ok(info) if info.update_available => rsx! {
                        div { class: "text-xs text-emerald-600 dark:text-emerald-400 flex items-center gap-2 flex-wrap",
                            span { "Update available: v{info.latest_version}" }
                            a {
                                href: "{info.release_url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "underline font-semibold",
                                "Open Release Page"
                            }
                        }
                    },
                    Ok(info) => rsx! {
                        p { class: "text-xs text-muted-foreground",
                            "You are up to date (latest: v{info.latest_version})."
                        }
                    },
                    Err(err) => rsx! {
                        p { class: "text-xs text-destructive", "{err}" }
                    },
                }
            }
        }
    }
}

#[component]
pub fn SettingsPrivacy() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let settings = settings_store::SETTINGS.read().clone();
    let mut proxy_input = use_signal(|| {
        settings_store::SETTINGS
            .peek()
            .proxy_url
            .clone()
            .unwrap_or_default()
    });
    let mut proxy_status = use_signal(|| None::<(bool, String)>);

    let preview_val = match settings.link_preview_policy {
        settings_store::LinkPreviewPolicy::Never => "never",
        settings_store::LinkPreviewPolicy::FollowsOnly => "follows",
        settings_store::LinkPreviewPolicy::Always => "always",
    };

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::RelaysPrivacy,
            page_title: tr("settings.privacy"),
            page_subtitle: Some("Link previews, Tor/SOCKS5 proxy, client tags, and story receipts".to_string()),

            // Sub-navigation tabs between Relays & Privacy
            div { class: "inline-flex p-1 rounded-xl bg-muted/60 border border-border/60 gap-1",
                Link {
                    to: Route::SettingsRelays {},
                    class: "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition",
                    "{tr(\"settings.relays\")}"
                }
                Link {
                    to: Route::SettingsPrivacy {},
                    class: "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold transition",
                    "{tr(\"settings.privacy\")}"
                }
            }

            // 1. Device-Local Privacy Lock (PIN / Passphrase & Biometrics)
            super::settings_privacy::PrivacyLockSettingsCard {}

            // 2. Network Privacy & Link Previews + Tor / SOCKS5 Proxy
            SettingsSectionCard {
                title: "Network & IP Protection".to_string(),
                description: Some("Minimize direct connections to external servers and optionally route relay and HTTP traffic through SOCKS5 / Tor.".to_string()),
                protocol_tag: Some("IP Protection".to_string()),
                icon: Some(rsx! { LockIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Cyan,

                SettingsSegmentedRow {
                    title: "Link Preview Auto-Loading".to_string(),
                    description: Some("Fetching OpenGraph previews contacts external websites directly. Restrict automatic fetches to accounts you follow or load previews only on click.".to_string()),
                    options: vec![
                        SegmentedChoice::new("never", "Never (Click to load)"),
                        SegmentedChoice::new("follows", "Follows Only"),
                        SegmentedChoice::new("always", "Always"),
                    ],
                    selected: preview_val.to_string(),
                    on_select: move |val: String| {
                        let policy = match val.as_str() {
                            "follows" => settings_store::LinkPreviewPolicy::FollowsOnly,
                            "always" => settings_store::LinkPreviewPolicy::Always,
                            _ => settings_store::LinkPreviewPolicy::Never,
                        };
                        spawn(async move {
                            settings_store::update_link_preview_policy(policy).await;
                        });
                    },
                }

                if cfg!(not(target_arch = "wasm32")) {
                    div { class: "pt-4 border-t border-border/60 space-y-3",
                        div {
                            div { class: "text-sm font-medium text-foreground", "SOCKS5 / Tor Proxy" }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "Route relays and HTTP requests through a SOCKS5 proxy (e.g. socks5h://127.0.0.1:9050 for all traffic or onion://127.0.0.1:9050 for .onion relays only)."
                            }
                        }
                        div { class: "flex flex-wrap gap-2",
                            input {
                                class: "flex-1 min-w-56 px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                r#type: "text",
                                placeholder: "socks5h://127.0.0.1:9050",
                                value: "{proxy_input}",
                                oninput: move |evt| proxy_input.set(evt.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition cursor-pointer",
                                onclick: move |_| {
                                    let val = proxy_input.read().trim().to_string();
                                    spawn(async move {
                                        proxy_status.set(Some((true, "Applying proxy...".to_string())));
                                        let arg = if val.is_empty() { None } else { Some(val) };
                                        match settings_store::update_proxy_url(arg).await {
                                            Ok(()) => proxy_status.set(Some((true, "Proxy updated and reconnected".to_string()))),
                                            Err(e) => proxy_status.set(Some((false, e))),
                                        }
                                    });
                                },
                                "Save & Reconnect"
                            }
                            if settings.proxy_url.is_some() {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        proxy_input.set(String::new());
                                        spawn(async move {
                                            match settings_store::update_proxy_url(None).await {
                                                Ok(()) => proxy_status.set(Some((true, "Proxy cleared".to_string()))),
                                                Err(e) => proxy_status.set(Some((false, e))),
                                            }
                                        });
                                    },
                                    "Clear"
                                }
                            }
                        }
                        if let Some((ok, ref msg)) = *proxy_status.read() {
                            div { class: if ok { "flex items-center gap-1.5 text-xs text-emerald-600 dark:text-emerald-400" } else { "flex items-center gap-1.5 text-xs text-destructive" },
                                if ok {
                                    CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                } else {
                                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                }
                                span { "{msg}" }
                            }
                        }
                        if settings.proxy_url.is_some() {
                            div { class: "rounded-xl border border-cyan-500/35 bg-cyan-500/10 p-3.5 text-xs text-cyan-900 dark:text-cyan-200 space-y-2",
                                div { class: "font-semibold flex items-center gap-1.5",
                                    LockIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    "Proxy coverage active"
                                }
                                {
                                    #[cfg(feature = "cashu")]
                                    const PROXY_COVERAGE_COPY: &str = "Relay WebSockets, HTTP APIs, NWC, NIP-46, Cashu mints, Git clones, and inline WebView media (images, audio, video) are routed through your SOCKS5/Tor proxy via a local loopback SOCKS5h bridge (remote DNS). Localhost relays bypass the proxy automatically; in onion:// mode, only .onion hosts are proxied.";
                                    #[cfg(not(feature = "cashu"))]
                                    const PROXY_COVERAGE_COPY: &str = "Relay WebSockets, HTTP APIs, NWC, NIP-46, Git clones, and inline WebView media (images, audio, video) are routed through your SOCKS5/Tor proxy via a local loopback SOCKS5h bridge (remote DNS). Localhost relays bypass the proxy automatically; in onion:// mode, only .onion hosts are proxied.";
                                    rsx! {
                                        p { class: "leading-relaxed", "{PROXY_COVERAGE_COPY}" }
                                    }
                                }
                                if settings.link_preview_policy != settings_store::LinkPreviewPolicy::Never {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg bg-amber-700 hover:bg-amber-800 text-white text-xs font-semibold transition cursor-pointer",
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

            // 2. Metadata & Protocol Privacy (NIP-89 Client Tag & Story View Receipts)
            SettingsSectionCard {
                title: "Event Metadata & Receipts".to_string(),
                description: Some("Control optional metadata published with your events and encrypted read receipts.".to_string()),
                protocol_tag: Some("NIP-89".to_string()),
                icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Neutral,

                div { class: "space-y-2.5",
                    SettingsToggleRow {
                        title: "Publish NIP-89 client tag".to_string(),
                        description: Some(if auth.is_authenticated {
                            "Attach a standardized nostr.blue client tag to published events for cross-client interoperability.".to_string()
                        } else {
                            "Sign in to control whether nostr.blue adds a client tag to events you publish.".to_string()
                        }),
                        badge: Some("NIP-89".to_string()),
                        checked: settings.publish_client_tag,
                        disabled: !auth.is_authenticated || *settings_store::SETTINGS_LOADING.read(),
                        on_change: move |enabled| {
                            if *settings_store::SETTINGS_LOADING.read() {
                                return;
                            }
                            spawn(async move {
                                settings_store::update_publish_client_tag(enabled).await;
                            });
                        },
                    }

                    SettingsToggleRow {
                        title: "Send story view receipts".to_string(),
                        description: Some(if auth.is_authenticated {
                            "Sends an encrypted view receipt to each story's author when you watch their stories. Your write relays can see that you sent one. Off by default.".to_string()
                        } else {
                            "Sign in to choose whether story authors are told that you watched their stories.".to_string()
                        }),
                        checked: settings.story_view_receipts,
                        disabled: !auth.is_authenticated || *settings_store::SETTINGS_LOADING.read(),
                        on_change: move |enabled| {
                            if *settings_store::SETTINGS_LOADING.read() {
                                return;
                            }
                            spawn(async move {
                                settings_store::update_story_view_receipts(enabled).await;
                            });
                        },
                    }
                }

                if *crate::stores::stories_store::receipts::DROPPED_BATCHES.read() > 0 {
                    p { class: "text-xs text-muted-foreground",
                        "Some view receipts could not be sent and were dropped. Nothing is retried automatically."
                    }
                }
            }
        }
    }
}

#[component]
pub fn SettingsApps() -> Element {
    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Apps,
            page_title: "Media, Sites & Apps".to_string(),
            page_subtitle: Some("Blossom storage, Sites sandbox, AI providers, Maps, and Nests".to_string()),

            // Modular Media & Blossom Storage (already modernized)
            SettingsMediaSection {}

            // Modular Sites & Napplets Sandbox (already modernized)
            SettingsSitesSection {}

            // Maps preferences
            crate::components::map::MapPreferences {}

            // Connected Services & App Sub-Pages
            SettingsSectionCard {
                title: "App Services & Extensions".to_string(),
                description: Some("Configure AI providers, live audio infrastructure, and developer hosting tools.".to_string()),
                icon: Some(rsx! { SparklesIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Violet,

                div { class: "space-y-2.5",
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            rsx! {
                                SettingsNavRow {
                                    to: Route::SettingsAi {},
                                    title: "AI Providers & Models".to_string(),
                                    subtitle: Some("BYOK providers, API keys, local models, and chat persistence".to_string()),
                                    icon: Some(rsx! { SparklesIcon { class: "w-4 h-4".to_string() } }),
                                    tone: SettingsTone::Violet,
                                    badge: Some("Local".to_string()),
                                    badge_tone: SettingsTone::Neutral,
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                    {
                        #[cfg(feature = "nests")]
                        {
                            rsx! {
                                SettingsNavRow {
                                    to: Route::NestServers {},
                                    title: "Audio & Nests Servers".to_string(),
                                    subtitle: Some("MoQ audio relays and auth servers for NIP-53 Nests live rooms".to_string()),
                                    icon: Some(rsx! { RadioIcon { class: "w-4 h-4".to_string() } }),
                                    tone: SettingsTone::Primary,
                                    badge: Some("Kind 10112".to_string()),
                                    badge_tone: SettingsTone::Neutral,
                                }
                            }
                        }
                        #[cfg(not(feature = "nests"))]
                        {
                            rsx! {}
                        }
                    }
                    {
                        #[cfg(feature = "code_hosting")]
                        {
                            rsx! {
                                SettingsNavRow {
                                    to: Route::CodeSettings {},
                                    title: "Code & Git Hosting Preferences".to_string(),
                                    subtitle: Some("NIP-34 repository relays and developer workflow defaults".to_string()),
                                    icon: Some(rsx! { CodeBracketIcon { class: "w-4 h-4".to_string() } }),
                                    tone: SettingsTone::Cyan,
                                }
                            }
                        }
                        #[cfg(not(feature = "code_hosting"))]
                        {
                            rsx! {}
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn SettingsSystem() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let app_version = env!("CARGO_PKG_VERSION");
    let platform_label = if cfg!(feature = "playstore") {
        "Android (Google Play)"
    } else if cfg!(feature = "mobile_platform") {
        "Android (FOSS)"
    } else if cfg!(feature = "desktop") {
        "Linux Desktop"
    } else {
        "Web (WASM)"
    };

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::System,
            page_title: "Storage, Sync & System".to_string(),
            page_subtitle: Some("Negentropy sync, offline downloads, build diagnostics, and account removal".to_string()),

            // 1. Negentropy Background Sync (NIP-77), Relay Move, Local Sync & JSONL Export
            NegentropySyncSection {}

            // 1b. BackupConflictGuard — Replaceable List Snapshots & Conflict Restore
            ListBackupGuardSection {}

            // 1c. Lightweight Protocol DevTools Drawer Launcher
            DevToolsLauncherCard {}

            // 2. On-Device Downloads (native only)
            {
                #[cfg(feature = "native")]
                {
                    rsx! {
                        SettingsSectionCard {
                            title: "Offline Downloads".to_string(),
                            description: Some("Store podcasts and music on this device for offline playback, manage cache limits, and configure auto-downloads.".to_string()),
                            protocol_tag: Some("On-device".to_string()),
                            icon: Some(rsx! { DownloadIcon { class: "w-5 h-5".to_string() } }),
                            tone: SettingsTone::Cyan,

                            SettingsNavRow {
                                to: Route::SettingsDownloads {},
                                title: "Manage Offline Downloads".to_string(),
                                subtitle: Some("Storage usage, offline library, and auto-download rules".to_string()),
                                icon: Some(rsx! { DownloadIcon { class: "w-4 h-4".to_string() } }),
                                tone: SettingsTone::Cyan,
                            }
                        }
                    }
                }
                #[cfg(not(feature = "native"))]
                {
                    rsx! {}
                }
            }

            // 3. About & Diagnostics
            SettingsSectionCard {
                title: "About nostr.blue".to_string(),
                description: Some("Built with Rust, Dioxus, and rust-nostr using the NIP-65 Outbox Model.".to_string()),
                icon: Some(rsx! { InfoIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Neutral,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: format!("v{app_version} · {platform_label}"),
                        tone: SettingsTone::Neutral,
                    }
                }),

                div { class: "flex flex-wrap gap-2 text-xs",
                    Link {
                        to: Route::NipsHome {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/60 hover:bg-accent text-foreground font-medium transition",
                        CpuIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        "Supported NIPs & Specs"
                    }
                    Link {
                        to: Route::About {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/60 hover:bg-accent text-foreground font-medium transition",
                        "About & Changelog"
                    }
                    Link {
                        to: Route::Terms {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/60 hover:bg-accent text-foreground font-medium transition",
                        "Terms"
                    }
                    Link {
                        to: Route::Privacy {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/60 hover:bg-accent text-foreground font-medium transition",
                        "Privacy Policy"
                    }
                    a {
                        href: "https://github.com/rust-nostr/nostr",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/60 hover:bg-accent text-blue-600 dark:text-blue-400 font-medium transition",
                        "rust-nostr"
                        ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            // 4. Danger Zone (NIP-62 Vanish Request)
            if auth.is_authenticated {
                DangerZoneSection {}
            }
        }
    }
}
