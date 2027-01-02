pub mod crypto;
pub mod manager;
pub mod types;

#[cfg(target_family = "wasm")]
pub mod web;

#[cfg(all(target_os = "android", feature = "mobile_platform"))]
pub mod android;

pub use manager::{
    backup_to_cloud_with_passphrase, delete_cloud_backup, google_sign_in, list_cloud_backups,
    restore_from_cloud_with_passphrase, restore_from_cloud_with_passphrase_checked,
};
pub use types::{
    BackupEntry, CloudRestoreOutcome, GoogleAuthResult, GoogleBackupState, LegacyRestorePreview,
};
