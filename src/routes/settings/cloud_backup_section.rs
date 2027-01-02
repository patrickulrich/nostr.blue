#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, CloudIcon, LockIcon};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::components::{ConfirmModal, SettingsSectionCard, SettingsTone};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::services::cloud_backup::manager::{
    backup_to_cloud_with_passphrase, reencrypt_cloud_backup, restore_from_cloud_with_passphrase,
};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::services::cloud_backup::types::{BackupBundle, RestoredBackup};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::services::cloud_backup::{
    delete_cloud_backup, google_sign_in, list_cloud_backups, GoogleAuthResult,
};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::stores::auth_store;
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::stores::nwc_store;
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub(super) fn cloud_backup_section() -> Element {
    if auth_store::is_google_backup_user() {
        rsx! { CloudBackupSection {} }
    } else {
        rsx! {}
    }
}

#[cfg(not(any(target_family = "wasm", feature = "mobile_platform")))]
pub(super) fn cloud_backup_section() -> Element {
    rsx! {}
}

#[cfg(not(any(target_family = "wasm", feature = "mobile_platform")))]
#[component]
fn CloudBackupSection() -> Element {
    rsx! {}
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
#[derive(Clone, Debug, PartialEq)]
enum CloudBackupSettingsState {
    Idle,
    SigningIn,
    Checking,
    HasBackup {
        file_id: String,
        auth: GoogleAuthResult,
    },
    NoBackup {
        auth: GoogleAuthResult,
    },
    /// Asking for a passphrase (twice) before writing a backup.
    BackupPrompt {
        auth: GoogleAuthResult,
    },
    /// Asking for the passphrase that unlocks the backup — or, if the file
    /// predates passphrases, the one that will be used to re-encrypt it.
    UnlockPrompt {
        file_id: String,
        auth: GoogleAuthResult,
    },
    /// A legacy file was decrypted; the UI nudges the user to re-encrypt it.
    LegacyUnlocked {
        file_id: String,
        auth: GoogleAuthResult,
        bundle: BackupBundle,
    },
    Working,
    Success(String),
    Error(String),
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
#[component]
fn CloudBackupSection() -> Element {
    let mut state = use_signal(|| CloudBackupSettingsState::Idle);
    let mut show_delete_confirm = use_signal(|| false);
    let mut unlock_gate_open = use_signal(|| false);
    let key_backup_locked = crate::stores::privacy_lock::is_scope_locked_tracked(
        crate::stores::privacy_lock::LockScope::KeyBackup,
    );
    let npub = auth_store::export_npub().unwrap_or_default();

    let check_status = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            return;
        }
        let npub = npub.clone();
        spawn(async move {
            state.set(CloudBackupSettingsState::SigningIn);
            let auth = match google_sign_in().await {
                Ok(a) => a,
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!("Sign-in failed: {}", e)));
                    return;
                }
            };

            state.set(CloudBackupSettingsState::Checking);
            match list_cloud_backups(&auth).await {
                Ok(entries) => {
                    if let Some(entry) = entries.iter().find(|e| e.npub == npub) {
                        state.set(CloudBackupSettingsState::HasBackup {
                            file_id: entry.file_id.clone(),
                            auth,
                        });
                    } else {
                        state.set(CloudBackupSettingsState::NoBackup { auth });
                    }
                }
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!(
                        "Failed to check Drive: {}",
                        e
                    )));
                }
            }
        });
    };

    // Passphrase entry — backup, unlock and re-encrypt share the fields. The
    // values are zeroized when replaced and when the component unmounts.
    let mut passphrase = use_signal(ZeroizeString::default);
    let mut passphrase_confirm = use_signal(ZeroizeString::default);
    let mut passphrase_error = use_signal(|| None::<String>);

    let mut reset_passphrase_fields = move || {
        passphrase.set(ZeroizeString::default());
        passphrase_confirm.set(ZeroizeString::default());
        passphrase_error.set(None);
    };

    use_drop(move || {
        if let Ok(mut p) = passphrase.try_write() {
            *p = ZeroizeString::default();
        }
        if let Ok(mut c) = passphrase_confirm.try_write() {
            *c = ZeroizeString::default();
        }
    });

    use_effect(use_reactive(&key_backup_locked, move |locked| {
        if locked {
            show_delete_confirm.set(false);
            reset_passphrase_fields();
            if !matches!(*state.peek(), CloudBackupSettingsState::Idle) {
                state.set(CloudBackupSettingsState::Idle);
            }
        } else if *unlock_gate_open.peek() {
            unlock_gate_open.set(false);
        }
    }));

    let prompt_backup = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            return;
        }
        let current = state.read().clone();
        let auth = match &current {
            CloudBackupSettingsState::HasBackup { auth, .. }
            | CloudBackupSettingsState::NoBackup { auth } => auth.clone(),
            _ => return,
        };
        reset_passphrase_fields();
        state.set(CloudBackupSettingsState::BackupPrompt { auth });
    };

    let prompt_unlock = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            return;
        }
        let current = state.read().clone();
        let (file_id, auth) = match &current {
            CloudBackupSettingsState::HasBackup { file_id, auth } => {
                (file_id.clone(), auth.clone())
            }
            _ => return,
        };
        reset_passphrase_fields();
        state.set(CloudBackupSettingsState::UnlockPrompt { file_id, auth });
    };

    let cancel_prompt = move |_| {
        reset_passphrase_fields();
        let current = state.read().clone();
        state.set(match current {
            CloudBackupSettingsState::UnlockPrompt { file_id, auth }
            | CloudBackupSettingsState::LegacyUnlocked { file_id, auth, .. } => {
                CloudBackupSettingsState::HasBackup { file_id, auth }
            }
            _ => CloudBackupSettingsState::Idle,
        });
    };

    let submit_backup = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            state.set(CloudBackupSettingsState::Error(
                "Key Backup is locked. Unlock Privacy Lock before exporting a backup.".to_string(),
            ));
            return;
        }
        let current = state.read().clone();
        let auth = match &current {
            CloudBackupSettingsState::BackupPrompt { auth } => auth.clone(),
            _ => return,
        };
        let pass = passphrase.read().clone();
        let confirm = passphrase_confirm.read().clone();
        if let Err(e) = check_passphrase_entry(&pass, &confirm) {
            passphrase_error.set(Some(e));
            return;
        }
        reset_passphrase_fields();
        spawn(async move {
            state.set(CloudBackupSettingsState::Working);
            let secrets = match current_account_backup_secrets().await {
                Ok(s) => s,
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!("Backup failed: {}", e)));
                    return;
                }
            };
            match backup_to_cloud_with_passphrase(
                &secrets.nsec_hex,
                secrets.nwc_uri.as_deref(),
                secrets.account_label.as_deref(),
                &auth,
                &pass,
            )
            .await
            {
                Ok(()) => {
                    state.set(CloudBackupSettingsState::Success(
                        "Backup encrypted with your passphrase".to_string(),
                    ));
                    crate::platform::timer::sleep_ms(3000).await;
                    state.set(CloudBackupSettingsState::Idle);
                }
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!("Backup failed: {}", e)));
                }
            }
        });
    };

    let submit_unlock = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            state.set(CloudBackupSettingsState::Error(
                "Key Backup is locked. Unlock Privacy Lock before restoring a backup.".to_string(),
            ));
            return;
        }
        let current = state.read().clone();
        let (file_id, auth) = match &current {
            CloudBackupSettingsState::UnlockPrompt { file_id, auth } => {
                (file_id.clone(), auth.clone())
            }
            _ => return,
        };
        let pass = passphrase.read().clone();
        let confirm = passphrase_confirm.read().clone();
        if let Err(e) = check_passphrase_entry(&pass, &confirm) {
            passphrase_error.set(Some(e));
            return;
        }
        reset_passphrase_fields();
        spawn(async move {
            state.set(CloudBackupSettingsState::Working);
            match restore_from_cloud_with_passphrase(&file_id, &auth, &pass).await {
                Ok(RestoredBackup { bundle, legacy: true }) => {
                    state.set(CloudBackupSettingsState::LegacyUnlocked { file_id, auth, bundle });
                }
                Ok(RestoredBackup { legacy: false, .. }) => {
                    state.set(CloudBackupSettingsState::Success(
                        "Backup unlocked — your passphrase is correct".to_string(),
                    ));
                    crate::platform::timer::sleep_ms(3000).await;
                    state.set(CloudBackupSettingsState::Idle);
                }
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!("Restore failed: {}", e)));
                }
            }
        });
    };

    let reencrypt_backup = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            state.set(CloudBackupSettingsState::Error(
                "Key Backup is locked. Unlock Privacy Lock before re-encrypting a backup."
                    .to_string(),
            ));
            return;
        }
        let current = state.read().clone();
        let (auth, bundle) = match &current {
            CloudBackupSettingsState::LegacyUnlocked { auth, bundle, .. } => {
                (auth.clone(), bundle.clone())
            }
            _ => return,
        };
        let pass = passphrase.read().clone();
        let confirm = passphrase_confirm.read().clone();
        if let Err(e) = check_passphrase_entry(&pass, &confirm) {
            passphrase_error.set(Some(e));
            return;
        }
        reset_passphrase_fields();
        spawn(async move {
            state.set(CloudBackupSettingsState::Working);
            match reencrypt_cloud_backup(&auth, &bundle, &pass).await {
                Ok(()) => {
                    state.set(CloudBackupSettingsState::Success(
                        "Backup re-encrypted with your passphrase".to_string(),
                    ));
                    crate::platform::timer::sleep_ms(3000).await;
                    state.set(CloudBackupSettingsState::Idle);
                }
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!(
                        "Re-encryption failed: {}",
                        e
                    )));
                }
            }
        });
    };

    let delete_backup = move |_| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            unlock_gate_open.set(true);
            return;
        }
        show_delete_confirm.set(true);
    };

    let confirm_delete_backup = move |_: ()| {
        if crate::stores::privacy_lock::is_scope_locked_sync(
            crate::stores::privacy_lock::LockScope::KeyBackup,
        ) {
            show_delete_confirm.set(false);
            unlock_gate_open.set(true);
            state.set(CloudBackupSettingsState::Error(
                "Key Backup is locked. Unlock Privacy Lock before deleting a backup.".to_string(),
            ));
            return;
        }
        let current = state.read().clone();
        let (file_id, auth) = match &current {
            CloudBackupSettingsState::HasBackup { file_id, auth } => {
                (file_id.clone(), auth.clone())
            }
            _ => return,
        };
        spawn(async move {
            state.set(CloudBackupSettingsState::Working);
            match delete_cloud_backup(&file_id, &auth).await {
                Ok(()) => {
                    state.set(CloudBackupSettingsState::Success(
                        "Backup deleted".to_string(),
                    ));
                    crate::platform::timer::sleep_ms(3000).await;
                    state.set(CloudBackupSettingsState::Idle);
                }
                Err(e) => {
                    state.set(CloudBackupSettingsState::Error(format!(
                        "Delete failed: {}",
                        e
                    )));
                }
            }
        });
    };

    let dismiss = move |_| {
        state.set(CloudBackupSettingsState::Idle);
    };

    let current_state = state.read().clone();

    rsx! {
        SettingsSectionCard {
            title: "Cloud Backup".to_string(),
            description: Some("Back up your passphrase-encrypted private key to Google Drive. Sign in to check, create, or manage your backup.".to_string()),
            protocol_tag: Some("Google Drive".to_string()),
            icon: Some(rsx! { CloudIcon { class: "w-5 h-5".to_string() } }),
            tone: SettingsTone::Cyan,
            if key_backup_locked {
                div { class: "space-y-3",
                    div { class: "p-3 bg-amber-500/10 border border-amber-500/25 rounded-xl flex items-center gap-2 text-xs text-amber-800 dark:text-amber-200",
                        LockIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Protected by Key Backup lock. Authenticate to inspect, export, restore, or delete cloud backups." }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| unlock_gate_open.set(true),
                        LockIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Unlock Key Backup" }
                    }
                }
            } else {
            match &current_state {
                CloudBackupSettingsState::Idle => rsx! {
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-xl text-xs font-semibold transition cursor-pointer",
                        onclick: check_status,
                        "Check Backup Status"
                    }
                },
                CloudBackupSettingsState::SigningIn => rsx! {
                    div { class: "flex items-center gap-2 text-xs text-blue-600 dark:text-blue-400",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        "Signing in to Google..."
                    }
                },
                CloudBackupSettingsState::Checking => rsx! {
                    div { class: "flex items-center gap-2 text-xs text-blue-600 dark:text-blue-400",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        "Checking Google Drive..."
                    }
                },
                CloudBackupSettingsState::HasBackup { .. } => rsx! {
                    div { class: "space-y-3",
                        div { class: "p-3 bg-emerald-500/10 border border-emerald-500/25 rounded-xl flex items-center gap-2 text-xs font-medium text-emerald-700 dark:text-emerald-300",
                            CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Backup exists for this account"
                        }
                        div { class: "flex flex-wrap gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded-xl font-semibold transition cursor-pointer",
                                onclick: prompt_backup,
                                "Re-backup with passphrase"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs border border-border bg-background hover:bg-accent text-foreground rounded-xl font-medium transition cursor-pointer",
                                onclick: prompt_unlock,
                                "Unlock Backup"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs bg-destructive/10 text-destructive border border-destructive/25 rounded-xl hover:bg-destructive/15 font-medium transition cursor-pointer",
                                onclick: delete_backup,
                                "Delete Backup"
                            }
                        }
                    }
                },
                CloudBackupSettingsState::NoBackup { .. } => rsx! {
                    div { class: "space-y-3",
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/25 rounded-xl text-xs font-medium text-amber-800 dark:text-amber-200",
                            "No backup found for this account"
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-xl text-xs font-semibold transition cursor-pointer",
                            onclick: prompt_backup,
                            "Create Backup"
                        }
                    }
                },
                CloudBackupSettingsState::BackupPrompt { .. } => rsx! {
                    div { class: "space-y-3",
                        p { class: "text-xs text-muted-foreground",
                            "Choose a passphrase to encrypt your backup before it leaves this device."
                        }
                        {passphrase_fields(passphrase, passphrase_confirm, passphrase_error, "new-password")}
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded-xl font-semibold transition cursor-pointer",
                                onclick: submit_backup,
                                "Back up with passphrase"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs border border-border bg-background hover:bg-accent text-foreground rounded-xl font-medium transition cursor-pointer",
                                onclick: cancel_prompt,
                                "Cancel"
                            }
                        }
                    }
                },
                CloudBackupSettingsState::UnlockPrompt { .. } => rsx! {
                    div { class: "space-y-3",
                        p { class: "text-xs text-muted-foreground",
                            "Enter the passphrase that protects this backup to unlock and verify it. If the backup predates passphrases, the one you enter here will be used to re-encrypt it."
                        }
                        {passphrase_fields(passphrase, passphrase_confirm, passphrase_error, "current-password")}
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded-xl font-semibold transition cursor-pointer",
                                onclick: submit_unlock,
                                "Unlock Backup"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs border border-border bg-background hover:bg-accent text-foreground rounded-xl font-medium transition cursor-pointer",
                                onclick: cancel_prompt,
                                "Cancel"
                            }
                        }
                    }
                },
                CloudBackupSettingsState::LegacyUnlocked { .. } => rsx! {
                    div { class: "space-y-3",
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/25 rounded-xl text-xs font-medium text-amber-800 dark:text-amber-200",
                            "This backup uses an older format — re-encrypt it with a passphrase"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "The backup was decrypted without a passphrase. Set one now to re-encrypt and re-upload it; the old file is replaced."
                        }
                        {passphrase_fields(passphrase, passphrase_confirm, passphrase_error, "new-password")}
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded-xl font-semibold transition cursor-pointer",
                                onclick: reencrypt_backup,
                                "Re-encrypt as V2"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 text-xs border border-border bg-background hover:bg-accent text-foreground rounded-xl font-medium transition cursor-pointer",
                                onclick: cancel_prompt,
                                "Later"
                            }
                        }
                    }
                },
                CloudBackupSettingsState::Working => rsx! {
                    div { class: "flex items-center gap-2 text-xs text-blue-600 dark:text-blue-400",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        "Working..."
                    }
                },
                CloudBackupSettingsState::Success(msg) => rsx! {
                    div { class: "p-3 bg-emerald-500/10 border border-emerald-500/25 rounded-xl flex items-center gap-2 text-xs text-emerald-700 dark:text-emerald-300",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{msg}" }
                    }
                },
                CloudBackupSettingsState::Error(msg) => rsx! {
                    div { class: "space-y-2",
                        div { class: "p-3 bg-destructive/10 border border-destructive/25 rounded-xl flex items-center gap-2 text-xs text-destructive",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{msg}" }
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 text-xs border border-border bg-background hover:bg-accent text-foreground rounded-xl font-medium transition cursor-pointer",
                            onclick: dismiss,
                            "Dismiss"
                        }
                    }
                },
            }
            }
            if *unlock_gate_open.read() && key_backup_locked {
                crate::components::PrivacyLockGate {
                    scope: crate::stores::privacy_lock::LockScope::KeyBackup,
                    label: Some("Cloud Backup".to_string()),
                    on_cancel: move |_| {
                        unlock_gate_open.set(false);
                    },
                    {rsx! {}}
                }
            }
            if *show_delete_confirm.read() && !key_backup_locked {
                ConfirmModal {
                    title: "Delete Cloud Backup".to_string(),
                    message: "Are you sure you want to delete your cloud backup? If you don't have your recovery key (ncryptsec / nsec) stored elsewhere, you will permanently lose access to your account.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    on_confirm: confirm_delete_backup,
                    on_cancel: move |_| show_delete_confirm.set(false),
                }
            }
        }
    }
}

/// Form-level check shared by every passphrase prompt: the service policy
/// (non-blank, minimum length) plus the two fields agreeing.
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
fn check_passphrase_entry(pass: &str, confirm: &str) -> Result<(), String> {
    crate::services::cloud_backup::crypto::validate_passphrase(pass)?;
    if pass != confirm {
        return Err("Passphrases do not match".to_string());
    }
    Ok(())
}

/// What a backup of the signed-in account holds.
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
struct AccountBackupSecrets {
    nsec_hex: ZeroizeString,
    nwc_uri: Option<ZeroizeString>,
    account_label: Option<String>,
}

/// Gathers the current account's key, wallet connection and display label —
/// the same material the login-time flow backs up.
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
async fn current_account_backup_secrets() -> Result<AccountBackupSecrets, String> {
    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::KeyBackup,
    ) {
        return Err(
            "Key Backup is locked. Unlock Privacy Lock before exporting account secrets."
                .to_string(),
        );
    }
    let keys = auth_store::get_keys().ok_or("Not logged in with a private key")?;
    let nsec_hex = ZeroizeString(keys.secret_key().to_secret_hex());
    let nwc_uri = nwc_store::current_nwc_uri().map(ZeroizeString::from);
    let account_label = auth_store::AUTH_STATE
        .read()
        .pubkey
        .as_ref()
        .and_then(|p| {
            crate::stores::profiles::get_cached_profile_tracked(p)
                .and_then(|prof| prof.display_name.or(prof.name))
        });
    Ok(AccountBackupSecrets {
        nsec_hex,
        nwc_uri,
        account_label,
    })
}

/// The passphrase + confirmation inputs, with any validation error.
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
fn passphrase_fields(
    mut pass: Signal<ZeroizeString>,
    mut confirm: Signal<ZeroizeString>,
    error: Signal<Option<String>>,
    autocomplete: &'static str,
) -> Element {
    rsx! {
        div { class: "space-y-2",
            label { class: "block text-xs font-medium text-foreground",
                "Passphrase"
            }
            input {
                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-card text-foreground",
                r#type: "password",
                autocomplete: autocomplete,
                value: "{pass}",
                oninput: move |evt| pass.set(ZeroizeString(evt.value())),
            }
            label { class: "block text-xs font-medium text-foreground",
                "Confirm passphrase"
            }
            input {
                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-card text-foreground",
                r#type: "password",
                autocomplete: autocomplete,
                value: "{confirm}",
                oninput: move |evt| confirm.set(ZeroizeString(evt.value())),
            }
            p { class: "text-xs text-muted-foreground",
                "Never stored or uploaded — without it the backup cannot be decrypted."
            }
            if let Some(msg) = error.read().clone() {
                p { class: "text-xs text-destructive", "{msg}" }
            }
        }
    }
}

#[cfg(all(
    test,
    any(target_family = "wasm", feature = "mobile_platform")
))]
mod cloud_backup_tests {
    use super::*;

    #[test]
    fn passphrase_entry_requires_matching_non_blank_fields() {
        assert!(check_passphrase_entry("correct horse battery", "correct horse battery").is_ok());
        let mismatch = check_passphrase_entry("correct horse battery", "correct horse batterY").unwrap_err();
        assert!(mismatch.contains("do not match"), "{mismatch}");
        let blank = check_passphrase_entry("", "").unwrap_err();
        assert!(blank.contains("required"), "{blank}");
        let short = check_passphrase_entry("short", "short").unwrap_err();
        assert!(short.contains("at least"), "{short}");
        // Whitespace is never trimmed: the fields must match byte for byte.
        assert!(check_passphrase_entry("passphrase ", "passphrase").is_err());
    }
}
