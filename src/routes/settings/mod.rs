mod account_section;
pub mod catalog;
mod cloud_backup_section;
mod devtools_drawer;
mod list_backup_section;
mod negentropy_section;
mod sections_views;
pub mod shell;
mod vanish_modal;
pub mod home;
pub mod relay_explainers;
#[cfg(feature = "ai_chat")]
pub mod settings_ai;
pub mod settings_blocklist;
pub mod settings_downloads;
pub mod settings_media;
pub mod settings_messages;
pub mod settings_muted;
pub mod settings_notifications;
pub mod settings_payments;
mod settings_privacy;
pub mod settings_relays;
pub mod settings_safety;
pub mod settings_sites;
pub mod settings_trust;

pub use home::Settings;
pub use sections_views::{
    SettingsAccount, SettingsAppearance, SettingsApps, SettingsPrivacy, SettingsSystem,
};
#[cfg(feature = "ai_chat")]
pub use settings_ai::SettingsAi;
pub use settings_blocklist::SettingsBlocklist;
pub use settings_messages::SettingsMessages;
pub use settings_muted::SettingsMuted;
pub use settings_notifications::SettingsNotifications;
#[cfg(not(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
)))]
pub use settings_payments::SettingsPayments;
pub use settings_relays::SettingsRelays;
pub use settings_safety::SettingsSafety;
pub use settings_trust::SettingsTrust;
