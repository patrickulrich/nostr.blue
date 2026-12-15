use crate::stores::nostr_client;
use crate::stores::signer::{set_signer_with_pubkey, SignerType};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use nostr::nips::nip06::FromMnemonic;
#[cfg(target_family = "wasm")]
use nostr_browser_signer::BrowserSigner;
use nostr_connect::client::NostrConnect;
use nostr::nips::nip19::ToBech32;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
/// Authentication state
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct AuthState {
    pub pubkey: Option<String>,
    pub is_authenticated: bool,
    pub login_method: Option<LoginMethod>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LoginMethod {
    BrowserExtension,
    PrivateKey,
    ReadOnly,
    RemoteSigner,
    #[cfg(feature = "mobile_platform")]
    AndroidSigner,
}

impl LoginMethod {
    /// Whether this login method signs through a signer that has to be
    /// asked and can refuse — an extension prompt, a remote signer, the
    /// Android app — or with a key held in memory. Read-only login has no
    /// signer to wait for.
    pub fn requires_signer(&self) -> bool {
        match self {
            Self::BrowserExtension | Self::PrivateKey | Self::RemoteSigner => true,
            #[cfg(feature = "mobile_platform")]
            Self::AndroidSigner => true,
            _ => false,
        }
    }
}
/// Global authentication state
pub static AUTH_STATE: GlobalSignal<AuthState> = Signal::global(AuthState::default);

/// Non-Dioxus mirror of `AUTH_STATE.pubkey`.
///
/// Some subsystems run outside the Dioxus runtime — most notably the
/// nostr-sdk admission policy, whose `admit_event` executes on raw tokio
/// worker threads where `GlobalSignal` reads panic (`Runtime::current()`
/// is thread-local). This plain `RwLock` mirror is readable from any
/// thread and kept in sync by [`write_auth_state`] at every auth state
/// transition.
static PUBKEY_MIRROR: std::sync::OnceLock<std::sync::RwLock<Option<String>>> =
    std::sync::OnceLock::new();

fn pubkey_mirror() -> &'static std::sync::RwLock<Option<String>> {
    PUBKEY_MIRROR.get_or_init(|| std::sync::RwLock::new(None))
}

/// Write `AUTH_STATE` and sync the thread-safe pubkey mirror.
/// Use this instead of `*AUTH_STATE.write() = ...` so the mirror can never
/// drift (a drifted mirror would admit the wrong user's NIP-70 events).
fn write_auth_state(state: AuthState) {
    *pubkey_mirror().write().expect("pubkey mirror poisoned") = state.pubkey.clone();
    #[cfg(not(test))]
    if let (Some(pk), Some(method)) = (&state.pubkey, &state.login_method) {
        use crate::stores::account_roster::{self, RosterLoginMethod};
        let roster_method = match method {
            LoginMethod::PrivateKey => RosterLoginMethod::PrivateKey,
            LoginMethod::BrowserExtension => RosterLoginMethod::BrowserExtension,
            LoginMethod::RemoteSigner => RosterLoginMethod::RemoteSigner,
            LoginMethod::ReadOnly => RosterLoginMethod::ReadOnly,
            #[cfg(feature = "mobile_platform")]
            LoginMethod::AndroidSigner => RosterLoginMethod::AndroidSigner,
        };
        let display_name = crate::stores::profiles::get_profile(pk)
            .and_then(|m| m.display_name.or(m.name));
        let bunker_uri = (roster_method == RosterLoginMethod::RemoteSigner)
            .then(|| crate::platform::storage::get_string(STORAGE_KEY_BUNKER_URI))
            .flatten();
        let signer_package = (roster_method == RosterLoginMethod::AndroidSigner)
            .then(|| crate::platform::storage::get_string(STORAGE_KEY_SIGNER_PACKAGE))
            .flatten();
        account_roster::record_active_account(
            pk,
            roster_method,
            display_name,
            bunker_uri,
            signer_package,
        );
    }
    *AUTH_STATE.write() = state;
}

/// Read the current pubkey from any thread, Dioxus runtime not required.
/// Mirrors `get_pubkey()` (which is runtime-bound).
///
/// Kept as the thread-safe reader for code that runs on SDK relay threads:
/// the read-side NIP-70 check that used it moved to the publish side, so it
/// currently has no production caller.
#[cfg(test)]
pub fn mirrored_pubkey() -> Option<String> {
    pubkey_mirror()
        .read()
        .expect("pubkey mirror poisoned")
        .clone()
}

/// Global keys (if using private key login)
static KEYS: GlobalSignal<Option<Keys>> = Signal::global(|| None);
const STORAGE_KEY_NSEC: &str = "nostr_nsec";
const STORAGE_KEY_NCRYPTSEC: &str = "nostr_ncryptsec";
const STORAGE_KEY_NPUB: &str = "nostr_npub";
const STORAGE_KEY_METHOD: &str = "nostr_login_method";
const STORAGE_KEY_BUNKER_URI: &str = "nostr_bunker_uri";
const STORAGE_KEY_APP_KEYS: &str = "nostr_app_keys";
const STORAGE_KEY_SIGNER_PACKAGE: &str = "signer_package";
/// State for password prompt modal (NIP-49 decryption)
#[derive(Clone, Debug, Default)]
pub struct PasswordPromptState {
    /// Whether the password modal should be shown
    pub required: bool,
    /// The encrypted key to decrypt (None = migration from plaintext nsec)
    pub ncryptsec: Option<String>,
    /// Optional expected hex pubkey when switching to a specific roster account.
    pub expected_pubkey: Option<String>,
    /// Error message from last attempt
    pub error: Option<String>,
    /// Whether decryption is in progress
    pub loading: bool,
}
/// Global password prompt state
pub static PASSWORD_PROMPT: GlobalSignal<PasswordPromptState> =
    Signal::global(PasswordPromptState::default);

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub static GOOGLE_BACKUP_STATE: GlobalSignal<
    crate::services::cloud_backup::GoogleBackupState,
> = Signal::global(crate::services::cloud_backup::GoogleBackupState::default);
/// Initialize authentication from stored credentials
/// Note: This only loads the auth state from localStorage.
/// Actual signer restoration should be done via restore_session_async()
pub fn init_auth() {
    log::info!("Initializing authentication...");
    if let Ok(method_str) = crate::platform::storage::get::<String>(STORAGE_KEY_METHOD) {
        match method_str.as_str() {
            "extension" => {
                log::info!("Found extension login method");
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB) {
                    match crate::utils::nips::nip19::normalize_pubkey(&npub) {
                        Ok(pubkey_hex) => {
                            write_auth_state(AuthState {
                                pubkey: Some(pubkey_hex),
                                is_authenticated: true,
                                login_method: Some(LoginMethod::BrowserExtension),
                            });
                        }
                        Err(_) => {
                            log::warn!("Corrupted extension pubkey in storage, clearing");
                            let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        }
                    }
                }
            }
            "private_key" => {
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB) {
                    log::info!("Found stored private key session");
                    match crate::utils::nips::nip19::normalize_pubkey(&npub) {
                        Ok(pubkey_hex) => {
                            write_auth_state(AuthState {
                                pubkey: Some(pubkey_hex),
                                is_authenticated: true,
                                login_method: Some(LoginMethod::PrivateKey),
                            });
                        }
                        Err(_) => {
                            log::warn!("Corrupted private key pubkey in storage, clearing");
                            let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        }
                    }
                }
            }
            "read_only" => {
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB) {
                    log::info!("Found stored read-only session");
                    match crate::utils::nips::nip19::normalize_pubkey(&npub) {
                        Ok(pubkey_hex) => {
                            write_auth_state(AuthState {
                                pubkey: Some(pubkey_hex),
                                is_authenticated: false,
                                login_method: Some(LoginMethod::ReadOnly),
                            });
                        }
                        Err(_) => {
                            log::warn!("Corrupted read-only pubkey in storage, clearing");
                            let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        }
                    }
                }
            }
            "remote_signer" => {
                if let Ok(stored_pubkey) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB)
                {
                    log::info!("Found stored remote signer session");
                    match crate::utils::nips::nip19::normalize_pubkey(&stored_pubkey) {
                        Ok(pubkey_hex) => {
                            write_auth_state(AuthState {
                                pubkey: Some(pubkey_hex),
                                is_authenticated: true,
                                login_method: Some(LoginMethod::RemoteSigner),
                            });
                        }
                        Err(_) => {
                            log::warn!("Corrupted remote signer pubkey in storage, clearing");
                            let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_BUNKER_URI);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_APP_KEYS);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        }
                    }
                }
            }
            #[cfg(feature = "mobile_platform")]
            "android_signer" => {
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB) {
                    log::info!("Found stored Android signer session");
                    match crate::utils::nips::nip19::normalize_pubkey(&npub) {
                        Ok(pubkey_hex) => {
                            write_auth_state(AuthState {
                                pubkey: Some(pubkey_hex),
                                is_authenticated: true,
                                login_method: Some(LoginMethod::AndroidSigner),
                            });
                        }
                        Err(_) => {
                            log::warn!("Corrupted Android signer pubkey in storage, clearing");
                            let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                            let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
/// Restore session asynchronously (call this after app initialization)
/// Ask for the password of a stored encrypted session.
///
/// A session restored from an encrypted Google Drive backup is encrypted
/// with a generated password the user never sees, and that password is no
/// longer stored next to the ciphertext (keeping it there made the
/// encryption at rest meaningless). For such a session there is nothing to
/// answer: it is cleared so the login page — and its Google sign-in, which
/// re-fetches the key — is shown instead of a prompt that can only be
/// cancelled.
fn prompt_for_password(ncryptsec: String) {
    if crate::platform::storage::get::<String>(STORAGE_KEY_GOOGLE_BACKUP_USER).is_ok() {
        log::info!(
            "Stored session came from a Google Drive backup; sign in with Google to restore it"
        );
        clear_auth();
        return;
    }
    *PASSWORD_PROMPT.write() = PasswordPromptState {
        required: true,
        ncryptsec: Some(ncryptsec),
        expected_pubkey: None,
        error: None,
        loading: false,
    };
}

pub async fn restore_session_async() {
    log::info!("Restoring session...");
    if let Ok(method_str) = crate::platform::storage::get::<String>(STORAGE_KEY_METHOD) {
        match method_str.as_str() {
            "extension" => {
                if let Err(e) = login_with_browser_extension().await {
                    log::error!("Failed to restore browser extension session: {}", e);
                    clear_auth();
                }
            }
            "private_key" => {
                if let Ok(ncryptsec) =
                    crate::platform::storage::get::<String>(STORAGE_KEY_NCRYPTSEC)
                {
                    if crate::utils::nip49::is_ncryptsec(&ncryptsec) {
                        // Purge any legacy plaintext auto-password key left from older builds
                        // and always prompt the user to unlock their NIP-49 ciphertext.
                        let _ = crate::platform::storage::delete(STORAGE_KEY_AUTO_PASSWORD);
                        prompt_for_password(ncryptsec);
                        log::info!("Password required to restore encrypted session");
                    } else {
                        log::error!("Invalid ncryptsec format in storage");
                        clear_auth();
                        if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_NCRYPTSEC) {
                            log::error!("Failed to delete ncryptsec: {}", e);
                        }
                        if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_METHOD) {
                            log::error!("Failed to delete method: {}", e);
                        }
                    }
                } else if let Ok(_nsec) = crate::platform::storage::get::<String>(STORAGE_KEY_NSEC)
                {
                    *PASSWORD_PROMPT.write() = PasswordPromptState {
                        required: true,
                        ncryptsec: None,
                        expected_pubkey: None,
                        error: Some(
                            "Your key needs to be encrypted for security. Please set a password."
                                .to_string(),
                        ),
                        loading: false,
                    };
                    log::info!("Legacy nsec found, migration to encrypted format needed");
                }
            }
            "read_only" => {
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB)
                    && let Err(e) = login_with_npub(&npub).await {
                        log::error!("Failed to restore read-only session: {}", e);
                        clear_auth();
                    }
            }
            #[cfg(feature = "mobile_platform")]
            "android_signer" => {
                if let Ok(npub) = crate::platform::storage::get::<String>(STORAGE_KEY_NPUB) {
                    let package =
                        crate::platform::storage::get::<String>(STORAGE_KEY_SIGNER_PACKAGE)
                            .unwrap_or_else(|_| {
                                crate::platform::Nip55Signer::default_package().to_string()
                            });
                    if let Err(e) = login_with_android_signer(&npub, Some(&package)).await {
                        log::error!("Failed to restore Android signer session: {}", e);
                        clear_auth();
                    }
                }
            }
            "remote_signer" => {
                if let (Ok(bunker_uri), Some(app_keys_str)) = (
                    crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI),
                    crate::platform::secure_storage::get_or_migrate(STORAGE_KEY_APP_KEYS),
                ) {
                    match restore_nostr_connect(&bunker_uri, &app_keys_str).await {
                        Ok((nostr_connect, public_key)) => {
                            set_bunker_reconnect_error(None);
                            let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
                            match set_signer_with_pubkey(signer_type.clone(), public_key).await {
                                Ok(_) => match nostr_client::set_signer(signer_type).await {
                                    Ok(_) => {
                                        run_post_login_init();
                                        log::info!("Successfully restored remote signer session");
                                    }
                                    Err(e) => {
                                        log::error!("Failed to set remote signer on client: {}", e);
                                        set_bunker_reconnect_error(Some(format!(
                                            "Could not attach remote signer: {e}"
                                        )));
                                    }
                                },
                                Err(e) => {
                                    log::error!("Failed to restore remote signer: {}", e);
                                    set_bunker_reconnect_error(Some(format!(
                                        "Remote signer setup failed: {e}"
                                    )));
                                }
                            }
                        }
                        Err(e) => {
                            // Non-destructive recovery: keep saved bunker credentials intact
                            // and surface a Reconnect banner instead of wiping auth state.
                            log::warn!(
                                "Failed to reconnect to remote signer (keeping credentials for retry): {}",
                                e
                            );
                            if let Ok(cached_pk) =
                                crate::platform::storage::get::<String>(STORAGE_KEY_NPUB)
                                && let Ok(normalized_pk) =
                                    crate::utils::nips::nip19::normalize_pubkey(&cached_pk)
                                {
                                    write_auth_state(AuthState {
                                        pubkey: Some(normalized_pk),
                                        is_authenticated: false,
                                        login_method: Some(LoginMethod::RemoteSigner),
                                    });
                                }
                            set_bunker_reconnect_error(Some(e));
                        }
                    }
                } else {
                    log::error!(
                        "Cannot restore remote signer session: incomplete saved credentials (missing bunker URI or app keys)"
                    );
                    clear_auth();
                    let _ = crate::platform::storage::delete(STORAGE_KEY_BUNKER_URI);
                    let _ = crate::platform::secure_storage::delete_secret(STORAGE_KEY_APP_KEYS);
                    let _ = crate::platform::storage::delete(STORAGE_KEY_APP_KEYS);
                    let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                    let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                }
            }
            _ => {}
        }
    }
}

const STORAGE_KEY_AUTO_PASSWORD: &str = "nostr_auto_password";
const STORAGE_KEY_GOOGLE_BACKUP_USER: &str = "google_backup_user";

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn start_google_sign_in() {
    use crate::services::cloud_backup;

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::SigningIn;

    let auth = match cloud_backup::google_sign_in().await {
        Ok(a) => a,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(e);
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::CheckingDrive;

    let mut entries = match cloud_backup::list_cloud_backups(&auth).await {
        Ok(e) => e,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(e);
            return;
        }
    };

    if !entries.is_empty() {
        enrich_backup_entries(&mut entries).await;
    }

    if entries.is_empty() {
        *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::NoBackup(auth);
    } else {
        *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Choose { entries, auth };
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
async fn enrich_backup_entries(entries: &mut [crate::services::cloud_backup::BackupEntry]) {
    let npubs: Vec<String> = entries.iter().map(|e| e.npub.clone()).collect();

    let profiles = if crate::stores::nostr_client::get_client().is_some() {
        crate::stores::profiles::fetch_profiles_batch(npubs.clone())
            .await
            .ok()
    } else {
        enrich_with_temp_client(&npubs).await
    };

    if let Some(profiles) = profiles {
        for entry in entries.iter_mut() {
            if let Some(profile) = profiles.get(&entry.npub) {
                let name = profile.get_display_name();
                let pic = profile.get_avatar_url();
                if !name.starts_with("npub1") && !name.contains("...") {
                    entry.display_name = Some(name);
                }
                if !pic.contains("dicebear") {
                    entry.picture = Some(pic);
                }
            }
        }
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
async fn enrich_with_temp_client(
    npubs: &[String],
) -> Option<std::collections::HashMap<String, crate::stores::profiles::Profile>> {
    let authors: Vec<nostr::key::PublicKey> = npubs
        .iter()
        .filter_map(|npub| nostr::key::PublicKey::parse(npub).ok())
        .collect();
    if authors.is_empty() {
        return None;
    }

    let indexer_urls = crate::stores::relay::nip65::get_indexer_relay_urls();
    let relay_urls: Vec<String> = indexer_urls;

    let ephemeral_keys = nostr::key::Keys::generate();
    let Ok(client) = nostr_client::ephemeral::ephemeral_client(
        ephemeral_keys,
        &relay_urls,
        nostr_sdk::relay::RelayCapabilities::READ,
    )
    .await
    else {
        return None;
    };
    let filter = nostr::filter::Filter::new()
        .kind(nostr::event::Kind::Metadata)
        .authors(authors);

    let events = match nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Slow,
    )
    .await
    {
        Ok(events) => events,
        Err(e) => {
            log::warn!("Profile enrichment fetch failed: {}", e);
            return None;
        }
    };

    let mut profiles = std::collections::HashMap::new();
    for event in events.into_iter() {
        let pubkey_bech32 = event.pubkey.to_bech32().unwrap_or_else(|_| event.pubkey.to_hex());
        if let Ok(profile) = crate::stores::profiles::parse_profile_event(&event) {
            profiles.insert(pubkey_bech32, profile);
        }
    }

    Some(profiles)
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn restore_google_backup(file_id: &str, passphrase: &str) {
    use crate::services::cloud_backup;

    let state = GOOGLE_BACKUP_STATE.read().clone();
    let auth = match state {
        cloud_backup::GoogleBackupState::Choose { auth, .. } => auth,
        _ => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error("Invalid state for restore".to_string());
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Working;

    match cloud_backup::restore_from_cloud_with_passphrase(file_id, &auth, passphrase).await {
        Ok(restored) => {
            if restored.legacy {
                log::warn!(
                    "Restored a legacy (passphrase-less) backup; re-encrypt it from \
                     Settings → Cloud Backup"
                );
            }
            let bundle = restored.bundle;
            match store_key_from_google_restore(&bundle.nsec_hex, bundle.nwc_uri.as_deref())
                .await
            {
            Ok(()) => {
                *GOOGLE_BACKUP_STATE.write() =
                    cloud_backup::GoogleBackupState::Done { is_new_account: false };
            }
                Err(e) => {
                    *GOOGLE_BACKUP_STATE.write() =
                        cloud_backup::GoogleBackupState::Error(format!("Failed to store key: {}", e));
                }
            }
        }
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Failed to restore: {}", e));
        }
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn import_key_to_google(nsec: &str, passphrase: &str) {
    use crate::services::cloud_backup;


    let state = GOOGLE_BACKUP_STATE.read().clone();
    let auth = match state {
        cloud_backup::GoogleBackupState::ImportKey { auth, .. }
        | cloud_backup::GoogleBackupState::NoBackup(auth) => auth,
        _ => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error("Invalid state for import".to_string());
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Working;

    let keys = match nostr::key::Keys::parse(nsec) {
        Ok(k) => k,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Invalid nsec: {}", e));
            return;
        }
    };
    let nsec_hex = keys.secret_key().to_secret_hex();

    if let Err(e) =
        cloud_backup::backup_to_cloud_with_passphrase(&nsec_hex, None, None, &auth, passphrase).await
    {
        *GOOGLE_BACKUP_STATE.write() =
            cloud_backup::GoogleBackupState::Error(format!("Upload failed: {}", e));
        return;
    }

    match store_key_from_google_restore(&nsec_hex, None).await {
        Ok(()) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Done { is_new_account: false };
        }
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Failed to store key: {}", e));
        }
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn create_key_with_google(passphrase: &str) {
    use crate::services::cloud_backup;


    let state = GOOGLE_BACKUP_STATE.read().clone();
    let auth = match state {
        cloud_backup::GoogleBackupState::NoBackup(auth)
        | cloud_backup::GoogleBackupState::Choose { auth, .. } => auth,
        _ => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error("Invalid state".to_string());
            return;
        }
    };

    let (words, _keys) = match cloud_backup::crypto::generate_mnemonic_and_keys() {
        Ok(r) => r,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Mnemonic generation failed: {}", e));
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::ShowMnemonic {
        auth,
        words,
        acknowledged: false,
        passphrase: crate::utils::zeroize_string::ZeroizeString(passphrase.to_string()),
    };
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn confirm_mnemonic_and_create() {
    use crate::services::cloud_backup;


    let state = GOOGLE_BACKUP_STATE.read().clone();
    let (auth, words, passphrase) = match state {
        cloud_backup::GoogleBackupState::ShowMnemonic { auth, words, passphrase, .. } => {
            (auth, words, passphrase)
        }
        _ => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error("Invalid state".to_string());
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Working;

    let keys = match nostr::key::Keys::from_mnemonic(&words, None) {
        Ok(k) => k,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Key derivation failed: {}", e));
            return;
        }
    };
    let nsec_hex = keys.secret_key().to_secret_hex();

    if let Err(e) =
        cloud_backup::backup_to_cloud_with_passphrase(&nsec_hex, None, None, &auth, &passphrase).await
    {
        *GOOGLE_BACKUP_STATE.write() =
            cloud_backup::GoogleBackupState::Error(format!("Upload failed: {}", e));
        return;
    }

    match store_key_from_google_restore(&nsec_hex, None).await {
        Ok(()) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Done { is_new_account: true };
        }
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Failed to store key: {}", e));
        }
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub fn reset_google_backup_state() {

    *GOOGLE_BACKUP_STATE.write() = crate::services::cloud_backup::GoogleBackupState::Idle;
}


#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
async fn store_key_from_google_restore(
    nsec_hex: &str,
    nwc_uri: Option<&str>,
) -> Result<(), String> {
    let secret_key = nostr::key::SecretKey::from_hex(nsec_hex).map_err(|e| e.to_string())?;
    let keys = nostr::key::Keys::new(secret_key);
    let auto_password = crate::services::cloud_backup::crypto::generate_auto_password();

    let ncryptsec = crate::utils::nip49::encrypt_secret_key(keys.secret_key(), &auto_password)
        .map_err(|e| format!("Encryption failed: {}", e))?;

    let pubkey_str = keys.public_key().to_string();
    prepare_for_login_transition(&pubkey_str, true).await;
    crate::platform::storage::set(STORAGE_KEY_NCRYPTSEC, &ncryptsec)?;
    // S8: the auto password is deliberately NOT persisted. Stored beside
    // its ncryptsec it decrypts the key without the user — the key is then
    // effectively plaintext at rest. It lives only in this call frame: the
    // session runs on `KEYS` below, and the next boot sends a Google-backup
    // user back through "Sign in with Google" (the unlock prompt's Cancel
    // returns to the login page) instead of silently resuming.
    crate::platform::storage::set(STORAGE_KEY_GOOGLE_BACKUP_USER, "true")?;
    crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)?;
    crate::platform::storage::set(STORAGE_KEY_METHOD, "private_key")?;
    crate::platform::storage::delete(STORAGE_KEY_NSEC)?;

    if let Some(uri) = nwc_uri {
        let _ = crate::stores::nwc_store::save_nwc_uri_secure(uri);
    }

    *KEYS.write() = Some(keys.clone());
    let signer = SignerType::Keys(keys);
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| e.to_string())?;
    set_signer_with_pubkey(signer.clone(), pubkey).await?;
    nostr_client::set_signer(signer).await?;
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str),
        is_authenticated: true,
        login_method: Some(LoginMethod::PrivateKey),
    });
    run_post_login_init();
    Ok(())
}

/// Cleanly tear down a previous account session when signing into a different
/// account directly (e.g. from ReadOnly mode or `LoginModal`), and remove stale
/// unrelated auth markers such as `STORAGE_KEY_GOOGLE_BACKUP_USER`.
async fn prepare_for_login_transition(incoming_pubkey_hex: &str, preserve_google_marker: bool) {
    if !preserve_google_marker {
        let _ = crate::platform::storage::delete(STORAGE_KEY_GOOGLE_BACKUP_USER);
    }
    let prev_account = AUTH_STATE.peek().pubkey.clone();
    if let Some(ref prev) = prev_account
        && !prev.eq_ignore_ascii_case(incoming_pubkey_hex) {
            log::info!(
                "Transitioning active session from {} to {}; resetting previous account state",
                prev,
                incoming_pubkey_hex
            );
            let ai_chat_account_key = crate::stores::ai_chat_store::current_account_key();
            if let Err(e) = crate::stores::ai_chat_store::clear_chat_state(&ai_chat_account_key).await
            {
                log::warn!("Failed to clear AI chat history during account switch: {}", e);
            }
            supersede_session();
            crate::stores::notifications::stop_realtime_subscription().await;
            crate::stores::relay::stop_relay_list_subscription().await;
            crate::stores::user_prefs::sidecar::stop_subscriptions().await;
            crate::stores::user_prefs::sidecar::flush_all().await;
            crate::stores::user_prefs::save::discard_pending();
            let _ = nostr_client::set_read_only().await;
            for storage_key in [
                STORAGE_KEY_NSEC,
                STORAGE_KEY_NCRYPTSEC,
                STORAGE_KEY_NPUB,
                STORAGE_KEY_METHOD,
                STORAGE_KEY_BUNKER_URI,
                STORAGE_KEY_APP_KEYS,
                STORAGE_KEY_SIGNER_PACKAGE,
                STORAGE_KEY_AUTO_PASSWORD,
            ] {
                let _ = crate::platform::storage::delete(storage_key);
            }
            let _ = crate::platform::secure_storage::delete_secret(STORAGE_KEY_APP_KEYS);
            set_bunker_reconnect_error(None);
            clear_nip46_auth_url();
            crate::stores::nwc_store::disconnect_nwc(false);
            crate::stores::mostro::client::unregister_monitors().await;
            clear_auth();
            crate::stores::account_reset::reset_all_account_state(Some(prev.as_str()));
            crate::stores::signer::clear_signer();
            crate::stores::account_reset::reset_all_account_state_async().await;
        }
}

/// Login with private key (nsec) and encrypt with password (NIP-49)
///
/// The nsec will be encrypted with the provided password before storage.
/// On subsequent logins, the password will be required to decrypt.
pub async fn login_with_nsec(nsec: &str, password: &str) -> Result<(), String> {
    log::info!("Logging in with private key...");
    if let Some(err) = crate::utils::nip49::validate_password(password) {
        return Err(err);
    }
    let keys = Keys::parse(nsec).map_err(|e| format!("Invalid private key: {}", e))?;
    let pubkey = keys.public_key();
    let pubkey_str = pubkey.to_hex();
    let ncryptsec = crate::utils::nip49::encrypt_secret_key(keys.secret_key(), password)
        .map_err(|e| format!("Encryption failed: {}", e))?;
    prepare_for_login_transition(&pubkey_str, false).await;
    // Write credential keys BEFORE `write_auth_state` so `record_active_account`
    // mirrors this account's ncryptsec rather than missing it or copying a prior
    // account's ciphertext.
    crate::platform::storage::set(STORAGE_KEY_NCRYPTSEC, &ncryptsec)?;
    crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)?;
    crate::platform::storage::set(STORAGE_KEY_METHOD, "private_key")?;
    let _ = crate::platform::storage::delete(STORAGE_KEY_NSEC);
    *KEYS.write() = Some(keys.clone());
    let signer = SignerType::Keys(keys);
    set_signer_with_pubkey(signer.clone(), pubkey).await?;
    nostr_client::set_signer(signer).await?;
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str.clone()),
        is_authenticated: true,
        login_method: Some(LoginMethod::PrivateKey),
    });
    log::info!(
        "Successfully logged in with encrypted key, pubkey: {}",
        pubkey
    );
    run_post_login_init();
    Ok(())
}
/// Login with private key without password (internal use only for session restore)
async fn login_with_keys_internal(keys: Keys) -> Result<(), String> {
    let pubkey = keys.public_key();
    let pubkey_str = pubkey.to_string();
    *KEYS.write() = Some(keys.clone());
    let signer = SignerType::Keys(keys);
    set_signer_with_pubkey(signer.clone(), pubkey).await?;
    nostr_client::set_signer(signer).await?;
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str.clone()),
        is_authenticated: true,
        login_method: Some(LoginMethod::PrivateKey),
    });
    log::info!("Session restored with pubkey: {}", pubkey_str);
    run_post_login_init();
    Ok(())
}
/// Login with public key only (read-only mode)
pub async fn login_with_npub(npub: &str) -> Result<(), String> {
    log::info!("Logging in with public key (read-only)...");
    let pubkey = PublicKey::parse(npub).map_err(|e| format!("Invalid public key: {}", e))?;
    let pubkey_str = pubkey.to_string();
    let prev_account = AUTH_STATE.read().pubkey.clone();
    // Switching sessions (e.g. from a signed-in account to read-only):
    // invalidate any in-flight post-login pipeline, stop live subscriptions,
    // flush pending preference snapshots while the old signer is still attached,
    // clear KEYS and stored secret credentials, and reset all account-scoped
    // state so nothing from the prior session leaks into read-only mode.
    supersede_session();
    crate::stores::notifications::stop_realtime_subscription().await;
    crate::stores::relay::stop_relay_list_subscription().await;
    crate::stores::user_prefs::sidecar::stop_subscriptions().await;
    crate::stores::user_prefs::sidecar::flush_all().await;
    crate::stores::user_prefs::save::discard_pending();
    nostr_client::set_read_only().await?;
    for storage_key in [
        STORAGE_KEY_NSEC,
        STORAGE_KEY_NCRYPTSEC,
        STORAGE_KEY_BUNKER_URI,
        STORAGE_KEY_APP_KEYS,
        STORAGE_KEY_SIGNER_PACKAGE,
        STORAGE_KEY_AUTO_PASSWORD,
        STORAGE_KEY_GOOGLE_BACKUP_USER,
    ] {
        let _ = crate::platform::storage::delete(storage_key);
    }
    let _ = crate::platform::secure_storage::delete_secret(STORAGE_KEY_APP_KEYS);
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    crate::stores::nwc_store::disconnect_nwc(false);
    crate::stores::mostro::client::unregister_monitors().await;
    clear_auth();
    crate::stores::account_reset::reset_all_account_state(prev_account.as_deref());
    crate::stores::signer::clear_signer();
    crate::stores::account_reset::reset_all_account_state_async().await;
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str.clone()),
        is_authenticated: false,
        login_method: Some(LoginMethod::ReadOnly),
    });
    crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)?;
    crate::platform::storage::set(STORAGE_KEY_METHOD, "read_only")?;
    log::info!("Loaded read-only mode with pubkey: {}", pubkey_str);
    if let Some(client) = nostr_client::get_client() {
        let client_for_relays = client.clone();
        let generation = session_generation();
        dioxus::prelude::spawn(async move {
            if !session_current(generation) {
                return;
            }
            if let Err(e) = crate::stores::relay::nip65::init_read_only_relay_lists(
                pubkey,
                client_for_relays,
            )
            .await
            {
                log::debug!("Read-only: failed to load NIP-65 relay list ({})", e);
            }
        });
        match crate::utils::sdk_compat::db_contact_profiles(&client, pubkey).await {
            Ok(db_contacts) => {
                let mut inserted = 0u32;
                crate::stores::profiles::PROFILE_CACHE.with_mut(|cache| {
                    for (contact_pk, metadata, created_at) in &db_contacts {
                        let pk_hex = contact_pk.to_hex();
                        if cache.peek(&pk_hex).is_some() {
                            continue;
                        }
                        let mut profile = crate::stores::profiles::metadata_to_profile(
                            pk_hex.clone(),
                            metadata,
                        );
                        // Stamp the source event's created_at so
                        // `needs_revalidation` anchors on the snapshot's
                        // DATA age, not this insertion moment (see
                        // `warmup_profiles_from_db`).
                        profile.event_created_at = *created_at;
                        cache.put(pk_hex, profile);
                        inserted += 1;
                    }
                });
                log::info!(
                    "Read-only: loaded {}/{} profiles from SDK database",
                    inserted,
                    db_contacts.len()
                );
            }
            Err(e) => {
                log::debug!("Read-only: no contacts in SDK database ({})", e);
            }
        }
    }
    Ok(())
}
/// Login with NIP-07 browser extension (official implementation)
pub async fn login_with_browser_extension() -> Result<(), String> {
    #[cfg(target_family = "wasm")]
    {
        log::info!("Attempting browser extension login...");
        let browser_signer = BrowserSigner::new()
            .map_err(|e| format!("Failed to initialize browser signer: {}", e))?;
        let signer = SignerType::BrowserExtension(Arc::new(browser_signer));
        let pubkey = signer
            .public_key()
            .await
            .map_err(|e| format!("Failed to get public key from extension: {}", e))?;
        let pubkey_str = pubkey.to_hex();
        prepare_for_login_transition(&pubkey_str, false).await;
        crate::platform::storage::set(STORAGE_KEY_METHOD, "extension")?;
        crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)?;
        set_signer_with_pubkey(signer.clone(), pubkey).await?;
        nostr_client::set_signer(signer).await?;
        write_auth_state(AuthState {
            pubkey: Some(pubkey_str.clone()),
            is_authenticated: true,
            login_method: Some(LoginMethod::BrowserExtension),
        });
        log::info!(
            "Successfully logged in via browser extension with pubkey: {}",
            pubkey_str
        );
        run_post_login_init();
        Ok(())
    }
    #[cfg(not(target_family = "wasm"))]
    {
        Err("Browser extension login is only available in browser".to_string())
    }
}
/// Check if browser extension (NIP-07) is available
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub fn is_browser_extension_available() -> bool {
    #[cfg(target_family = "wasm")]
    {
        BrowserSigner::new().is_ok()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        false
    }
}
/// Thread-safe watch channels for NIP-46 `auth_url` challenges and non-destructive
/// bunker reconnect prompts (safe to emit from tokio worker threads).
static NIP46_AUTH_URL_WATCH: std::sync::OnceLock<tokio::sync::watch::Sender<Option<String>>> =
    std::sync::OnceLock::new();
static BUNKER_RECONNECT_WATCH: std::sync::OnceLock<tokio::sync::watch::Sender<Option<String>>> =
    std::sync::OnceLock::new();

fn nip46_auth_url_tx() -> &'static tokio::sync::watch::Sender<Option<String>> {
    NIP46_AUTH_URL_WATCH.get_or_init(|| tokio::sync::watch::channel(None).0)
}

fn bunker_reconnect_tx() -> &'static tokio::sync::watch::Sender<Option<String>> {
    BUNKER_RECONNECT_WATCH.get_or_init(|| tokio::sync::watch::channel(None).0)
}

pub fn subscribe_nip46_auth_url() -> tokio::sync::watch::Receiver<Option<String>> {
    nip46_auth_url_tx().subscribe()
}

pub fn clear_nip46_auth_url() {
    let _ = nip46_auth_url_tx().send(None);
}

pub fn subscribe_bunker_reconnect_error() -> tokio::sync::watch::Receiver<Option<String>> {
    bunker_reconnect_tx().subscribe()
}

pub fn set_bunker_reconnect_error(err: Option<String>) {
    let _ = bunker_reconnect_tx().send(err);
}

/// NIP-46 `auth_url` challenge handler: validates strict `https://`/`http://`
/// scheme and surfaces the URL to the UI overlay so the user can authorize.
#[derive(Debug, Clone)]
struct BlueAuthUrlHandler;

impl nostr_connect::prelude::AuthUrlHandler for BlueAuthUrlHandler {
    fn on_auth_url(
        &self,
        auth_url: nostr::types::Url,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), nostr_connect::error::Error>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let url_str = auth_url.as_str();
            if crate::utils::validation::is_valid_http_url(url_str) {
                log::info!("NIP-46 remote signer requested auth_url confirmation");
                let _ = nip46_auth_url_tx().send(Some(url_str.to_string()));
                Ok(())
            } else {
                log::warn!("Rejected unsafe NIP-46 auth_url scheme");
                Err(nostr_connect::error::Error::other(
                    "Rejected non-HTTP(S) NIP-46 auth_url",
                ))
            }
        })
    }
}

/// Retry reconnecting to the saved NIP-46 bunker without discarding credentials.
pub async fn retry_bunker_reconnect() -> Result<(), String> {
    let bunker_uri = crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI)
        .map_err(|_| "No saved bunker URI found".to_string())?;
    let app_keys_str = crate::platform::secure_storage::get_or_migrate(STORAGE_KEY_APP_KEYS)
        .ok_or_else(|| "No saved bunker app keys found".to_string())?;
    set_bunker_reconnect_error(None);
    match restore_nostr_connect(&bunker_uri, &app_keys_str).await {
        Ok((nostr_connect, public_key)) => {
            let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
            set_signer_with_pubkey(signer_type.clone(), public_key).await?;
            nostr_client::set_signer(signer_type).await?;
            write_auth_state(AuthState {
                pubkey: Some(public_key.to_hex()),
                is_authenticated: true,
                login_method: Some(LoginMethod::RemoteSigner),
            });
            run_post_login_init();
            log::info!("Successfully reconnected to remote signer");
            Ok(())
        }
        Err(e) => {
            set_bunker_reconnect_error(Some(e.clone()));
            Err(e)
        }
    }
}

/// Restore NostrConnect instance from stored credentials
async fn restore_nostr_connect(
    bunker_uri: &str,
    app_keys_str: &str,
) -> Result<(NostrConnect, PublicKey), String> {
    let uri = nostr::nips::nip46::NostrConnectUri::parse(bunker_uri)
        .map_err(|e| format!("Invalid stored bunker URI: {}", e))?;
    let app_keys =
        Keys::parse(app_keys_str).map_err(|e| format!("Invalid stored app keys: {}", e))?;
    let timeout = Duration::from_secs(120);
    let relay_opts = Some(nostr_client::active_relay_options_with_proxy());
    let mut nostr_connect = NostrConnect::new(uri, app_keys, timeout, relay_opts)
        .map_err(|e| format!("Failed to reconnect: {}", e))?;
    nostr_connect.auth_url_handler(BlueAuthUrlHandler);
    use nostr::key::AsyncGetPublicKey;
    let public_key = nostr_connect
        .get_public_key_async()
        .await
        .map_err(|e| format!("Remote signer not responding: {}", e))?;
    Ok((nostr_connect, public_key))
}
/// Monotonic session counter. `run_post_login_init` captures a generation
/// at the start of its pipeline and re-checks it after every `.await`;
/// `logout` and `login_with_npub` bump it so a logout or a second login
/// during the pipeline cannot let the stale pipeline write state.
static SESSION_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `generation` is still the current session.
pub(crate) fn session_current(generation: u64) -> bool {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.load(Ordering::SeqCst) == generation
}

/// The current session generation, to be re-checked with
/// [`session_current`] after an `.await` that must not outlive its session.
pub(crate) fn session_generation() -> u64 {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.load(Ordering::SeqCst)
}

/// Invalidate any in-flight post-login pipeline (logout / session switch).
fn supersede_session() {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.fetch_add(1, Ordering::SeqCst);
}

#[cfg(test)]
mod session_generation_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// A logout / second login bumps the counter, so a pipeline that
    /// captured the previous generation observes itself superseded and
    /// bails at its next checkpoint instead of writing state.
    #[test]
    fn superseding_invalidates_the_captured_generation() {
        let captured = SESSION_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(session_current(captured));
        supersede_session();
        assert!(
            !session_current(captured),
            "the stale pipeline must see itself superseded"
        );
        assert!(session_current(
            SESSION_GENERATION.load(Ordering::SeqCst)
        ));
    }
}

/// Run post-login initialization steps (notifications, subscriptions, emoji fetch)
/// This should be called after any successful login or session restoration
///
/// Every step is followed by a session-generation check: if a logout or a
/// newer login superseded this pipeline, the task exits instead of letting
/// a stale pipeline write auth-scoped state (relay lists, preference blobs,
/// Mostro settings) under the new session.
fn run_post_login_init() {
    use std::sync::atomic::Ordering;
    // Each call is a new generation: the most recent login wins, and every
    // older pipeline that is still running sees itself superseded.
    let generation = SESSION_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    // From this moment the preference blobs count as loading, so a route
    // that deep-links in during boot waits for them instead of answering
    // from an older source (`user_prefs::migration`).
    crate::stores::user_prefs::migration::mark_load_scheduled();
    crate::stores::onboarding::init_for_active_account();
    dioxus_core::spawn_forever(async move {
        log::info!("Running post-login initialization...");
        // Settles the preference-load states if this pipeline ends before
        // it reaches them.
        let _settle_preference_loads =
            crate::stores::user_prefs::migration::SettleOnExit::new(generation);
        crate::stores::notifications::load_checked_at();

        let Some(pubkey_str) = get_pubkey() else { return; };
        let Ok(pk) = PublicKey::from_hex(&pubkey_str) else { return; };

        // Bail out (with a log) as soon as the session this pipeline
        // belongs to is no longer the current one.
        macro_rules! superseded {
            () => {
                if !session_current(generation) {
                    log::info!("post-login init superseded");
                    return;
                }
            };
        }

        // Track A (profile warming — Phase 1: DB-only, instant paint):
        // `warmup_profiles_from_db` reads contacts + metadata from the SDK
        // local database without touching the network. It provides instant
        // profile data for any follows already cached from prior sessions.
        // `spawn_forever` pins the task to `ScopeId::ROOT` so it isn't
        // cancelled when the outer scope ends.
        dioxus_core::spawn_forever(async move {
            warmup_profiles_from_db(pk).await;
        });

        // RELAY SETUP (sequential — eliminates the race that existed when this
        // was a fire-and-forget spawn_forever in set_signer racing with a
        // wait_for_user_relays poll). Everything here must complete before the
        // NIP-78 loaders run.
        let client = match crate::stores::nostr_client::get_client() {
            Some(c) => c,
            None => {
                log::error!("run_post_login_init: no client, aborting");
                return;
            }
        };
        crate::stores::relay::apply_local_relays_to_client(client.clone()).await;
        superseded!();

        // SEED relay lists from disk (localStorage mirror + SDK DB) BEFORE the
        // first connect(). This eliminates the USER_RELAYS_APPLIED race (the
        // architectural root cause of issue #351): the user's relays are in the
        // pool and the gate can flip synchronously, rather than after a network
        // round-trip. The mirror is the durable tier (survives the SDK DB's 50k
        // eviction cap); the DB is supplemental.
        //
        // NIP-51 private lists are NOT decrypted here — decryption needs the
        // signer and runs later in `init_own_relay_lists` (below), after the
        // readiness gates. Their decrypted mirrors DO seed here (written by
        // prior sessions), so indexers get the user's list in connect wave 1.
        let seeded =
            crate::stores::relay::persistence::collect_relay_lists_from_disk(&client, pk).await;
        crate::stores::relay::persistence::apply_seeded_relays_to_pool(client.clone(), &seeded)
            .await;
        superseded!();

        // Add indexer relays as early as possible — before the first connect()
        // — so they connect in the FIRST wave (in parallel with the default
        // relays) rather than after the NIP-65 round-trip. `pool.connect()`
        // connects every pool member regardless of flags, and indexers are
        // DISCOVERY-only so they stay invisible to broadcast subscriptions.
        // This makes metadata fetches (`fetch_events_from_indexers`) usable
        // within ~1-3s on a cold start instead of after the NIP-65 fetch, and
        // widens the relay set the connect-poll below can succeed on.
        crate::stores::relay::nip65::add_indexer_relays_to_client(client.clone()).await;
        superseded!();

        // Write seeded relay lists to signals synchronously (no awaits between
        // writes — Dioxus WritableRef must not be held across a yield point).
        let user_metadata_seeded =
            crate::stores::relay::persistence::write_seeded_relay_lists_to_signals(&seeded);

        // Connect and poll for at least one connected relay before fetching
        // NIP-65. On WASM, WebSocket TLS handshakes can take 3-5s on a cold
        // start. This poll loop keeps checking every 200ms for up to 15s.
        // (Also connects the indexer relays added above.)
        client.connect().await;
        superseded!();
        let connect_start = instant::Instant::now();
        loop {
            let relays = client.relays().await;
            if relays.values().any(|r| r.status().is_connected()) {
                log::info!(
                    "Relay connected after {}ms, proceeding with NIP-65 fetch",
                    connect_start.elapsed().as_millis()
                );
                if !*crate::stores::relay::RELAY_CONNECTED.peek() {
                    *crate::stores::relay::RELAY_CONNECTED.write() = true;
                }
                break;
            }
            if connect_start.elapsed() > std::time::Duration::from_secs(15) {
                log::warn!("No relays connected after 15s, proceeding anyway");
                break;
            }
            crate::platform::timer::sleep_ms(200).await;
            superseded!();
        }

        // Flip the readiness gate synchronously when the disk seed provided the
        // user's relay list. This unblocks every `wait_for_user_relays` caller
        // (44 sites) and `USER_RELAYS_APPLIED` reader (11 sites) immediately,
        // rather than after the NIP-65 network fetch below. The network fetch
        // still runs as a refresh (last-write-wins via the existing
        // reconciliation in fetch_own_lists_from_indexers).
        if user_metadata_seeded && !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
            // The seeded relays joined the pool before the first connect()
            // (wave 1), but the "any relay connected" poll above may have
            // been satisfied by a DEFAULT relay. Hold the flip until a
            // quorum of the user's own READ relays is live: one-shot
            // `fetch_events_from` snapshots silently skip not-yet-connected
            // pool members, so flipping on a single relay yields sparse
            // first loads (proceed anyway after the 5s bound).
            let connected = crate::stores::relay::wait_for_user_read_relays_quorum(
                &client,
                std::time::Duration::from_secs(5),
                crate::stores::relay::USER_READ_RELAY_QUORUM_FRACTION,
                "post_login_init/early-flip",
            )
            .await;
            superseded!();
            *crate::stores::relay::USER_RELAYS_APPLIED.write() = true;
            log::info!(
                "User relays seeded from disk — USER_RELAYS_APPLIED flipped early ({} user read relays connected)",
                connected
            );
        }

        // Fetch the user's NIP-65 relay list from connected relays.
        // This is now a NETWORK REFRESH — the disk seed already populated the
        // pool and signals. It overwrites via last-write-wins reconciliation.
        // Mirror the result only on success: on Err the signals may hold
        // boot-seeded or default data that must not durably overwrite the
        // tier-1 localStorage mirror (which wins the next boot's seed).
        match crate::stores::relay::init_user_relay_lists(client.clone()).await {
            Ok(()) => {
                crate::stores::relay::persistence::persist_public_relay_lists();
            }
            Err(e) => {
                log::warn!("Failed to load user relay lists (skipping mirror persist): {}", e);
            }
        }
        superseded!();

        // Connect the user's NIP-65 relays that were just added.
        client.connect().await;
        superseded!();

        if !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
            // connect() is non-blocking: the NIP-65 relays above are in the
            // pool but still handshaking. Flipping immediately would let
            // gated fetches run against the DEFAULT relays only (targeted
            // streams silently skip not-yet-connected pool members),
            // yielding empty feeds on cold first logins. Hold until a quorum
            // of user READ relays is live (bounded; proceeds anyway on
            // timeout).
            let connected = crate::stores::relay::wait_for_user_read_relays_quorum(
                &client,
                std::time::Duration::from_secs(5),
                crate::stores::relay::USER_READ_RELAY_QUORUM_FRACTION,
                "post_login_init/late-flip",
            )
            .await;
            superseded!();
            *crate::stores::relay::USER_RELAYS_APPLIED.write() = true;
            log::info!(
                "User relays applied and connected ({} user read relays live), feed fetching unblocked",
                connected
            );
        }

        // Track A (profile warming — Phase 2+3: network backfill). Now that
        // the user's NIP-65 relays are in the pool, `fetch_contacts` can
        // actually reach the user's kind 3 and `fetch_profiles_batch_native`
        // can batch-fetch all follows' metadata from the indexers. This MUST
        // run after `USER_RELAYS_APPLIED` — previously it raced relay setup
        // and silently returned empty when the kind 3 wasn't on the default
        // relays, causing follow metadata to never load.
        {
            let pubkey_str_clone = pubkey_str.clone();
            dioxus_core::spawn_forever(async move {
                warmup_profiles_from_network(&pubkey_str_clone).await;
            });
        }

        // PREFERENCE LOADS — run immediately after `USER_RELAYS_APPLIED`
        // flips (above). Their only precondition is the user's NIP-65
        // relays being in the pool + connected; the NIP-51 chain below
        // (favorite/outbox/blocked lists, custom indexers) is NOT needed
        // by any of them, and previously serialized ~60s of relay-list
        // fetching ahead of prefs loading (sidebar/settings visibly late
        // on mobile). `load_preferences` self-gates via
        // `wait_for_user_relays` and decides which sources to read: the
        // unified blobs first, then only the legacy d-tags a blob did not
        // supply.
        futures::join!(
            async {
                if let Err(e) = crate::stores::blossom_store::fetch_user_servers().await {
                    log::warn!("Failed to fetch Blossom servers: {}", e);
                }
            },
            // Radio favorites (kind 30078 WaveFunc list): load detached from
            // component scopes here (root-scoped task — component spawns are
            // cancelled on unmount and used to strand the favorites loading
            // latch). UI call sites (favorites tab, hearts, viewer) coalesce
            // onto this attempt or retry after a failure.
            async {
                if let Err(e) = crate::stores::audio::radio_favorites::load().await {
                    log::warn!("Failed to load radio favorites: {}", e);
                }
            },
            // The Cashu auto-load follows the preferences: it reads
            // `cashu_wallet_auto_load` and the resolved terms acceptance.
            async {
                crate::stores::user_prefs::migration::load_preferences().await;
                #[cfg(feature = "cashu")]
                {
                    let settings = crate::stores::settings_store::SETTINGS.read().clone();
                    if settings.cashu_wallet_auto_load {
                        match crate::stores::cashu::check_terms_accepted().await {
                            Ok(true) => {
                                log::info!("Auto-loading Cashu wallet...");
                                if let Err(e) = crate::stores::cashu::init_wallet().await {
                                    log::warn!("Failed to auto-load Cashu wallet: {}", e);
                                }
                            }
                            Ok(false) => {
                                log::debug!("Cashu terms not yet accepted, skipping auto-load");
                            }
                            Err(e) => {
                                log::warn!("Failed to check Cashu terms: {}", e);
                            }
                        }
                    }
                }
                #[cfg(not(feature = "cashu"))]
                {
                    // Cashu feature disabled at compile time; nothing to do.
                }
            },
        );
        superseded!();

        // Post-relay-setup init (was previously in set_signer's spawn_forever).
        // Unified NIP-51 relay-list load: one REQ for kinds
        // 10006/10007/10012/10013/10086/10087/10088/10089 against the user's
        // relays, merging public `relay` tags with the NIP-44-encrypted
        // `.content` (community codec; replaces the old public-tags-only
        // pass and the gift-wrap query that could never reach the NIP-17
        // inbox relays). On error the disk-seeded values are kept.
        if let Err(e) = crate::stores::relay::init_own_relay_lists(client.clone()).await {
            log::warn!("Failed to load own NIP-51 relay lists (keeping seeded values): {}", e);
            crate::stores::relay::persistence::persist_public_relay_lists();
        }
        superseded!();
        // Make the user's kind 10086 indexer list authoritative in the pool
        // (adds custom indexers, removes stale defaults — see
        // `reconcile_indexer_pool`).
        crate::stores::relay::nip65::reconcile_indexer_pool(client.clone()).await;
        superseded!();
        crate::stores::relay::pool::remove_blocked_relays_from_pool(&client).await;
        superseded!();
        crate::stores::relay::nip65::fetch_own_lists_from_indexers(client.clone()).await;
        superseded!();

        crate::stores::notifications::start_realtime_subscription().await;
        superseded!();
        crate::stores::relay::start_relay_list_subscription().await;
        superseded!();
        crate::stores::emoji_store::init_emoji_fetch();
        dioxus_core::spawn_forever(async move {
            if let Err(e) = crate::stores::pinned_notes::init_pinned_notes().await {
                log::warn!("Failed to load user pinned notes: {}", e);
            }
        });
        crate::stores::mostro::client::start_background_trade_monitor().await;
        superseded!();
        // E6 invariant: `mostro::init_node_config_from_cache()` and
        // `mostro::init()` both run synchronously in `main.rs:66-67`
        // (well before this function), so the monitor can rely on
        // `try_get_node_config()` returning Some on the first poll.
        // The monitor's `dispute_status_filter` (client.rs:1720) and
        // `build_trade_key_map` (client.rs:434) both depend on this.
        dioxus_core::spawn_forever(async move {
            crate::stores::mostro::cleanup::run_all_cleanup_loops().await;
        });

        // B2: hydrate persisted Mostro notifications from local cache (for
        // instant availability on app boot), then refresh from relays in
        // the background (best-effort cross-device sync).
        crate::stores::mostro::notification_store::init_from_cache();
        dioxus_core::spawn_forever(async move {
            let _ = crate::stores::mostro::notification_store::refresh_from_relays().await;
        });

        // Phase 10.5: register push tokens for all active trades so the
        // Mostro push server can wake the user's device when trade events
        // arrive while the app is closed. Best-effort — silently fails
        // if the push server is unreachable.
        crate::services::mostro_push::register_all_active_trades().await;
        superseded!();

        // Live cross-device sync for the unified preference blobs, now that
        // the initial load has completed. Restart (stop → start) rather than
        // rely on the "already running" guards: a re-login over a live
        // session leaves the previous subscription bound to the client that
        // `set_signer` just replaced. `stop_subscriptions` is idempotent.
        crate::stores::user_prefs::sidecar::stop_subscriptions().await;
        superseded!();
        crate::stores::user_prefs::sidecar::start_subscriptions().await;
        // List changes made offline were applied to a local copy; now that
        // the relays are reachable, check they survived (see
        // `replaceable_publish`).
        crate::platform::spawn::spawn_forever_catch_unwind("rebase_reconcile", async move {
            // Inside the task: a superseded session just ends the task.
            if !session_current(generation) {
                return;
            }
            let conflicts = crate::stores::replaceable_publish::reconcile_rebased_mutations().await;
            if !conflicts.is_empty() {
                crate::stores::publish_queue::push_notice(
                    crate::stores::publish_queue::PublishNotice::Rebased { count: conflicts.len() },
                );
            }
        });
    });
}

/// Phase 1: stream DB-warm profiles into PROFILE_CACHE. `contacts()` issues
/// a kind 3 DB query plus a kind 0 DB query for the contact pubkeys and
/// returns a `BTreeSet<Profile>` (pubkey + metadata) without touching the
/// network. We insert each as the iterator yields so early NoteCards can
/// react before the full set has been iterated.
///
/// This runs early (spawned from the top of `run_post_login_init`, before
/// relay setup) because `client.database().contacts()` is a LOCAL-only
/// operation (SDK `NostrDatabaseExt::contacts` — never touches relays).
/// It provides instant paint for any profiles already in the SDK database
/// from prior sessions or prior subscriptions.
async fn warmup_profiles_from_db(pk: PublicKey) {
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    // Phase 1 attribution: SQLite contacts+metadata query and the insert
    // loop (JSON → Profile conversion per entry) run on the main thread.
    let _span = crate::platform::perf::begin("profile_bulk");
    match crate::utils::sdk_compat::db_contact_profiles(&client, pk).await {
        Ok(db_contacts) => {
            let count = db_contacts.len();
            if count > 0 {
                let mut inserted = 0u32;
                crate::stores::profiles::PROFILE_CACHE.with_mut(|cache| {
                    for (contact_pk, metadata, created_at) in &db_contacts {
                        let pk_hex = contact_pk.to_hex();
                        if cache.peek(&pk_hex).is_some() {
                            continue;
                        }
                        let mut p = crate::stores::profiles::metadata_to_profile(
                            pk_hex.clone(),
                            metadata,
                        );
                        // Stamp the source event's created_at so
                        // `needs_revalidation` anchors on the snapshot's
                        // DATA age instead of this insertion moment.
                        // `fetched_at` stays = now (insertion time) for the
                        // hourly eviction scheduler. Without this stamp, a
                        // followed user's kind 0 that changed on the
                        // network while this client was away (e.g. a Ditto
                        // account deletion later restored) suppresses every
                        // revalidation path for a full TTL — the warmup
                        // cache hit looks freshly-checked when it was only
                        // freshly-READ from possibly months-old local data.
                        p.event_created_at = *created_at;
                        cache.put(pk_hex, p);
                        inserted += 1;
                    }
                });
                if inserted > 0 {
                    log::info!(
                        "Loaded {inserted}/{count} followed profiles into PROFILE_CACHE from SDK database"
                    );
                    crate::stores::profiles::bump_cache_version();
                }
                // Pre-populate CONTACTS_CACHE so is_following is instant on
                // the first profile view. Without this, the first
                // fetch_contacts for the current user blocks up to 5s.
                let contact_pubkeys: Vec<String> = db_contacts
                    .iter()
                    .map(|(contact_pk, _, _)| contact_pk.to_hex())
                    .collect();
                nostr_client::warm_contacts_cache(&pk.to_hex(), contact_pubkeys);
            }
        }
        Err(e) => {
            log::warn!("Failed to load contacts from SDK database: {}", e);
        }
    }
}

/// Phase 2+3: network backfill for follow metadata. MUST be called after
/// `USER_RELAYS_APPLIED` is true — otherwise `fetch_contacts` targets only
/// the default relays (which rarely have the user's kind 3), returns empty,
/// and the entire metadata warmup is skipped.
///
/// A single `fetch_contacts` (OnceCell-deduped with any concurrent caller)
/// feeds the batched `fetch_profiles_batch_native` for the missing authors.
/// `fetch_profiles_batch_native` internally re-checks the cache and the local
/// DB before issuing the relay REQ, so profiles already loaded by Phase 1
/// are skipped.
async fn warmup_profiles_from_network(pubkey_str: &str) {
    // Defense-in-depth: ensure user relays are applied before fetching
    // contacts. `run_post_login_init` calls this AFTER setting
    // `USER_RELAYS_APPLIED`, but the gate is cheap and protects against
    // future refactor regressions.
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(10),
        "warmup_profiles_from_network",
    )
    .await;

    let pubkeys = match nostr_client::fetch_contacts(pubkey_str.to_string()).await {
        Ok(p) => p,
        Err(e) => {
            log::warn!("Cannot warm profiles, no contacts: {e}");
            return;
        }
    };
    let contact_pubkeys: std::collections::HashSet<PublicKey> = pubkeys
        .into_iter()
        .filter_map(|p| PublicKey::from_hex(&p).ok())
        .collect();
    if contact_pubkeys.is_empty() {
        log::info!("warmup_profiles_from_network: no contacts to warm");
        return;
    }
    // Wait for an indexer to actually connect before fetching. The indexers
    // are added at boot and connect via `pool.connect()` (boot + login), but on
    // a cold WASM start the TLS handshakes take 3-5s each. Fetching before any
    // indexer is connected yields nothing (and `fetch_events_from_indexers`
    // returns Err so those pubkeys stay retryable instead of being exhausted).
    if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::nip65::wait_for_indexer_connected(
            &client,
            std::time::Duration::from_secs(15),
        )
        .await;
    }
    match crate::stores::profiles::fetch_profiles_batch_native(contact_pubkeys).await {
        Ok(loaded) => {
            log::info!("warmup_profiles_from_network: loaded {} profiles", loaded.len());
        }
        Err(e) => log::warn!("Profile warmup failed: {e}"),
    }
    crate::stores::profiles::bump_cache_version();

    // Prefetch relay lists for all followed users to warm the coverage map.
    crate::stores::relay::coverage::prefetch_relay_lists_for_follows().await;

    // Start the periodic profile sweep safety net (catches profiles missed
    // by the event-driven queue due to races, timeouts, or component
    // unmounts). It runs at 5s/15s/30s/120s after startup.
    crate::stores::profiles::start_profile_sweep();
}
/// Default NIP-46 relay for client-initiated `nostrconnect://` QR pairing.
pub const DEFAULT_NIP46_RELAY: &str = "wss://relay.nsec.app";

/// Begin a client-initiated NIP-46 (`nostrconnect://`) pairing session.
///
/// Generates fresh ephemeral transport keys and a random secret, returning the
/// shareable `nostrconnect://` URI (for QR code display) and the live
/// `NostrConnect` handle to pass to [`complete_nostr_connect_pairing`].
pub fn start_nostr_connect_qr_pairing(
    relay_url: Option<&str>,
) -> Result<(String, NostrConnect), String> {
    let app_keys = Keys::generate();
    let relay = nostr::types::url::RelayUrl::parse(relay_url.unwrap_or(DEFAULT_NIP46_RELAY))
        .map_err(|e| format!("Invalid NIP-46 relay URL: {e}"))?;
    let mut secret_bytes = [0u8; 16];
    getrandom::getrandom(&mut secret_bytes)
        .map_err(|e| format!("Failed to generate NIP-46 secret: {e}"))?;
    let secret = hex::encode(secret_bytes);
    let app_url = nostr::types::Url::parse("https://nostr.blue").ok();
    let uri = nostr::nips::nip46::NostrConnectUri::Client {
        public_key: app_keys.public_key(),
        relays: vec![relay],
        metadata: nostr::nips::nip46::NostrConnectMetadata {
            name: "nostr.blue".to_string(),
            url: app_url,
            description: None,
            icons: None,
        },
        secret,
    };
    let uri_string = uri.to_string();
    let relay_opts = Some(nostr_client::active_relay_options_with_proxy());
    let mut nostr_connect = NostrConnect::new(uri, app_keys, Duration::from_secs(180), relay_opts)
        .map_err(|e| format!("Failed to initialize NIP-46 client pairing: {e}"))?;
    nostr_connect.auth_url_handler(BlueAuthUrlHandler);
    Ok((uri_string, nostr_connect))
}

/// Finalize any NIP-46 pairing (`bunker://` or `nostrconnect://`), persisting
/// only the secret-stripped bunker URI and storing the fresh transport key in
/// platform secure storage.
pub async fn complete_nostr_connect_pairing(nostr_connect: NostrConnect) -> Result<(), String> {
    complete_nostr_connect_pairing_with_cancel(nostr_connect, || false).await
}

/// Same as [`complete_nostr_connect_pairing`], but polls `is_cancelled` before
/// mutating credentials or active auth state so a cancelled QR pairing never
/// hijacks the session after the user closes the modal or logs in another way.
pub async fn complete_nostr_connect_pairing_with_cancel(
    nostr_connect: NostrConnect,
    is_cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    use nostr::key::AsyncGetPublicKey;
    let public_key = nostr_connect
        .get_public_key_async()
        .await
        .map_err(|e| format!("Failed to get public key from remote signer: {e}"))?;
    if is_cancelled() {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    let pubkey_str = public_key.to_hex();
    // Always persist the secret-stripped bunker URI so one-time pairing
    // secrets are never written to disk or replayed on reconnect.
    let clean_bunker_uri = nostr_connect
        .bunker_uri()
        .await
        .map(|u| u.to_string())
        .map_err(|e| format!("Failed to construct clean bunker URI: {e}"))?;
    if is_cancelled() {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    prepare_for_login_transition(&pubkey_str, false).await;
    if is_cancelled() {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    crate::platform::storage::set(STORAGE_KEY_BUNKER_URI, &clean_bunker_uri)
        .map_err(|e| format!("Failed to store bunker URI: {e}"))?;
    let app_keys_bech32 = nostr_connect
        .local_keys()
        .secret_key()
        .to_bech32()
        .map_err(|e| format!("Failed to convert app keys: {e}"))?;
    crate::platform::secure_storage::set_secret(STORAGE_KEY_APP_KEYS, &app_keys_bech32)
        .map_err(|e| format!("Failed to store app keys in secure storage: {e}"))?;
    let _ = crate::platform::storage::delete(STORAGE_KEY_APP_KEYS);
    crate::platform::storage::set(STORAGE_KEY_METHOD, "remote_signer")
        .map_err(|e| format!("Failed to store login method: {e}"))?;
    crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)
        .map_err(|e| format!("Failed to store public key: {e}"))?;
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
    set_signer_with_pubkey(signer_type.clone(), public_key).await?;
    nostr_client::set_signer(signer_type).await?;
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str.clone()),
        is_authenticated: true,
        login_method: Some(LoginMethod::RemoteSigner),
    });
    log::info!(
        "Successfully logged in via remote signer with pubkey: {}",
        pubkey_str
    );
    run_post_login_init();
    Ok(())
}

/// Login with NIP-46 remote signer (`bunker://` URI)
pub async fn login_with_nostr_connect(bunker_uri: &str) -> Result<(), String> {
    log::info!("Logging in with remote signer (NIP-46)...");
    let uri = nostr::nips::nip46::NostrConnectUri::parse(bunker_uri)
        .map_err(|e| format!("Invalid bunker URI: {}", e))?;
    // Fresh transport keypair per pairing (never reuse across accounts/pairings).
    let app_keys = Keys::generate();
    let timeout = Duration::from_secs(120);
    let relay_opts = Some(nostr_client::active_relay_options_with_proxy());
    let mut nostr_connect = NostrConnect::new(uri, app_keys, timeout, relay_opts)
        .map_err(|e| format!("Failed to create connection: {}", e))?;
    nostr_connect.auth_url_handler(BlueAuthUrlHandler);
    complete_nostr_connect_pairing(nostr_connect).await
}

/// Rebuild the active NIP-46 remote signer transport so an updated native
/// SOCKS5/Tor proxy takes effect immediately on the bunker relay connection.
pub async fn reapply_proxy_to_remote_signer() -> Result<(), String> {
    if AUTH_STATE.peek().login_method != Some(LoginMethod::RemoteSigner) {
        return Ok(());
    }
    let bunker_uri = crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI)
        .map_err(|e| format!("Missing stored bunker URI: {e}"))?;
    let app_keys_str = crate::platform::secure_storage::get_secret(STORAGE_KEY_APP_KEYS)
        .or_else(|| crate::platform::storage::get::<String>(STORAGE_KEY_APP_KEYS).ok())
        .ok_or_else(|| "Missing stored NIP-46 app keys".to_string())?;
    let (nostr_connect, public_key) = restore_nostr_connect(&bunker_uri, &app_keys_str).await?;
    let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
    set_signer_with_pubkey(signer_type.clone(), public_key).await?;
    nostr_client::set_signer(signer_type).await?;
    Ok(())
}
/// Generate new keypair
pub fn generate_keys() -> Keys {
    let keys = Keys::generate();
    log::info!("Generated new keypair: {}", keys.public_key());
    keys
}
/// Get current keys (if logged in with private key)
pub fn get_keys() -> Option<Keys> {
    KEYS.read().clone()
}
/// Get current public key (hex format)
pub fn get_pubkey() -> Option<String> {
    let p = AUTH_STATE.read().pubkey.clone();
    if let Some(ref s) = p {
        debug_assert!(
            !s.starts_with("npub"),
            "get_pubkey returned bech32 instead of hex"
        );
    }
    p
}
/// Check if user is authenticated (can sign events)
pub fn is_authenticated() -> bool {
    AUTH_STATE.read().is_authenticated
}
/// Synchronous storage probe indicating whether a previous login method is
/// persisted on disk/localStorage and still being restored on cold boot.
pub fn has_stored_session_hint() -> bool {
    crate::platform::storage::get::<String>(STORAGE_KEY_METHOD)
        .ok()
        .is_some_and(|m| !m.trim().is_empty())
}
/// Get login method
pub fn get_login_method() -> Option<LoginMethod> {
    AUTH_STATE.read().login_method.clone()
}
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub fn is_google_backup_user() -> bool {
    crate::platform::storage::get::<String>(STORAGE_KEY_GOOGLE_BACKUP_USER).is_ok()
}
/// Logout and clear credentials.
///
/// Returns an error if local AI chat history could not be cleared so the caller can
/// keep the user signed in and surface the failure.
pub async fn logout() -> Result<(), String> {
    log::info!("Logging out...");
    // Captured up front: the account-state registry (called after
    // `clear_auth` below) needs the pubkey for its per-pubkey cache deletes.
    let account = AUTH_STATE.read().pubkey.clone();
    let ai_chat_account_key = crate::stores::ai_chat_store::current_account_key();
    crate::stores::ai_chat_store::clear_chat_state(&ai_chat_account_key)
        .await
        .map_err(|e| format!("Failed to clear AI chat history during logout: {}", e))?;
    // Invalidate any in-flight post-login pipeline first, so a load that is
    // mid-fetch cannot apply the previous account's state after this point.
    // (After the fallible step above: a failed clear keeps the user signed
    // in, and that session's pipeline must keep running.)
    supersede_session();
    crate::stores::notifications::stop_realtime_subscription().await;
    crate::stores::relay::stop_relay_list_subscription().await;
    // Live cross-device sync for the unified preference blobs: stop before
    // the flush so a remote blob cannot land mid-flush, and before the
    // client is rebuilt without a signer. Idempotent.
    crate::stores::user_prefs::sidecar::stop_subscriptions().await;
    // Flush any pending unified blob save before clearing auth state (also
    // resets the queues' in_flight flags), then drop anything that slipped
    // in behind the flush: it belongs to the account being logged out and
    // must not be published under the next account's key.
    crate::stores::user_prefs::sidecar::flush_all().await;
    crate::stores::user_prefs::save::discard_pending();
    nostr_client::set_read_only()
        .await
        .map_err(|e| format!("Failed to set client to read-only during logout: {}", e))?;
    for (storage_key, label) in [
        (STORAGE_KEY_NSEC, "nsec"),
        (STORAGE_KEY_NCRYPTSEC, "ncryptsec"),
        (STORAGE_KEY_NPUB, "npub"),
        (STORAGE_KEY_METHOD, "method"),
        (STORAGE_KEY_BUNKER_URI, "bunker URI"),
        (STORAGE_KEY_APP_KEYS, "app keys"),
        (STORAGE_KEY_SIGNER_PACKAGE, "signer package"),
        (STORAGE_KEY_AUTO_PASSWORD, "auto password"),
        (STORAGE_KEY_GOOGLE_BACKUP_USER, "google backup user"),
    ] {
        crate::platform::storage::delete(storage_key)
            .map_err(|e| format!("Failed to delete {} during logout: {}", label, e))?;
    }
    let _ = crate::platform::secure_storage::delete_secret(STORAGE_KEY_APP_KEYS);
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    crate::stores::nwc_store::disconnect_nwc(false);
    // The background trade/dispute monitor subscriptions must not outlive
    // their owner (S8), and they must be gone before the account-state
    // registry clears the Mostro stores below: a monitor callback still
    // queued could otherwise repopulate them for the signed-out state.
    // It is the one Mostro step that cannot live in the synchronous
    // registry, because it awaits.
    crate::stores::mostro::client::unregister_monitors().await;
    clear_auth();
    // Every account-scoped in-memory reset and the per-pubkey cache deletes,
    // in one place (`stores::account_reset`). Runs in this sync span — after
    // `clear_auth`, before the next `await` — so no reactive effect can
    // re-populate the reset state while the account is still signed in. It
    // must also stay after the publish-queue drain (inside `set_read_only`):
    // the relay admission policy reads the relay-list signals this resets
    // while a signer is attached.
    crate::stores::account_reset::reset_all_account_state(account.as_deref());
    // Drop the app-level signer (`signer::CURRENT_SIGNER` / `SIGNER_INFO`)
    // and its persisted `signer_info`. `set_read_only` above only cleared
    // the nostr-sdk copy; until now the stale signer stayed reachable via
    // `signer::get_signer()` for the whole logged-out window, so a
    // preference-blob save or list decrypt could still prompt / sign with
    // the previous account.
    crate::stores::signer::clear_signer();
    // The registry's awaiting resets (the AI-provider credentials'
    // IndexedDB delete on web, and the search-relay cache).
    crate::stores::account_reset::reset_all_account_state_async().await;
    Ok(())
}
/// Clear authentication state
fn clear_auth() {
    write_auth_state(AuthState::default());
    *KEYS.write() = None;
    crate::stores::ai_provider_store::clear_relay_state();
}
/// Restore session by decrypting stored ncryptsec with password
///
/// This function handles both:
/// - Decryption of existing ncryptsec
/// - Migration of legacy plaintext nsec to encrypted format
pub async fn restore_with_password(password: &str) -> Result<(), String> {
    let prompt_state = PASSWORD_PROMPT.read().clone();
    PASSWORD_PROMPT.write().loading = true;
    PASSWORD_PROMPT.write().error = None;
    if let Some(ncryptsec) = prompt_state.ncryptsec {
        match crate::utils::nip49::decrypt_ncryptsec(&ncryptsec, password) {
            Ok(keys) => {
                if let Some(ref expected) = prompt_state.expected_pubkey {
                    let decrypted_hex = keys.public_key().to_hex();
                    if !decrypted_hex.eq_ignore_ascii_case(expected) {
                        let err = format!(
                            "Decrypted key ({}) does not match selected account ({})",
                            crate::utils::format::truncate_pubkey(&decrypted_hex),
                            crate::utils::format::truncate_pubkey(expected),
                        );
                        PASSWORD_PROMPT.write().loading = false;
                        PASSWORD_PROMPT.write().error = Some(err.clone());
                        return Err(err);
                    }
                }
                let _ = crate::platform::storage::set(STORAGE_KEY_NPUB, &keys.public_key().to_hex());
                if let Err(e) = login_with_keys_internal(keys).await {
                    PASSWORD_PROMPT.write().loading = false;
                    PASSWORD_PROMPT.write().error = Some(e.clone());
                    return Err(e);
                }
                *PASSWORD_PROMPT.write() = PasswordPromptState::default();
                Ok(())
            }
            Err(e) => {
                PASSWORD_PROMPT.write().loading = false;
                PASSWORD_PROMPT.write().error = Some(e.to_string());
                Err(e.to_string())
            }
        }
    } else if let Ok(nsec) = crate::platform::storage::get::<String>(STORAGE_KEY_NSEC) {
        if let Some(err) = crate::utils::nip49::validate_password(password) {
            PASSWORD_PROMPT.write().loading = false;
            PASSWORD_PROMPT.write().error = Some(err.clone());
            return Err(err);
        }
        let keys = match Keys::parse(&nsec) {
            Ok(k) => k,
            Err(e) => {
                let err = format!("Invalid stored key: {}", e);
                PASSWORD_PROMPT.write().loading = false;
                PASSWORD_PROMPT.write().error = Some(err.clone());
                return Err(err);
            }
        };
        let ncryptsec = match crate::utils::nip49::encrypt_secret_key_with_security(
            keys.secret_key(),
            password,
            nostr::nips::nip49::KeySecurity::Weak,
        ) {
            Ok(enc) => enc,
            Err(e) => {
                let err = format!("Encryption failed: {}", e);
                PASSWORD_PROMPT.write().loading = false;
                PASSWORD_PROMPT.write().error = Some(err.clone());
                return Err(err);
            }
        };
        crate::platform::storage::set(STORAGE_KEY_NCRYPTSEC, &ncryptsec)?;
        crate::platform::storage::delete(STORAGE_KEY_NSEC)?;
        if let Err(e) = login_with_keys_internal(keys).await {
            PASSWORD_PROMPT.write().loading = false;
            PASSWORD_PROMPT.write().error = Some(e.clone());
            return Err(e);
        }
        *PASSWORD_PROMPT.write() = PasswordPromptState::default();
        log::info!("Successfully migrated key to encrypted format");
        Ok(())
    } else {
        PASSWORD_PROMPT.write().loading = false;
        let err = "No stored key found".to_string();
        PASSWORD_PROMPT.write().error = Some(err.clone());
        Err(err)
    }
}
/// Cancel password prompt and clear auth state
pub fn cancel_password_prompt() {
    *PASSWORD_PROMPT.write() = PasswordPromptState::default();
    clear_auth();
    if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_NCRYPTSEC) {
        log::error!("Failed to delete ncryptsec: {}", e);
    }
    if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_NSEC) {
        log::error!("Failed to delete nsec: {}", e);
    }
    if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_NPUB) {
        log::error!("Failed to delete npub: {}", e);
    }
    if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_METHOD) {
        log::error!("Failed to delete method: {}", e);
    }
    // S8: an auto password stored beside its ncryptsec decrypts it without
    // the user, so it is a credential in its own right and must not
    // outlive the prompt it was stored for (e.g. a legacy build that
    // persisted one, or a restore that did).
    if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_AUTO_PASSWORD) {
        log::error!("Failed to delete auto password: {}", e);
    }
}
/// Export private key as nsec
pub fn export_nsec() -> Result<String, String> {
    let keys = get_keys().ok_or("Not logged in with private key")?;
    keys.secret_key().to_bech32().map_err(|e| e.to_string())
}
/// Export public key as npub
pub fn export_npub() -> Result<String, String> {
    let pubkey_hex = get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| e.to_string())?;
    pubkey.to_bech32().map_err(|e| e.to_string())
}
/// Result of the auto-detection flow for Android signer login.
#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum AndroidSignerAutoResult {
    /// Successfully logged in; contains the signer package name.
    LoggedIn(String),
    /// An error occurred during auto-detection.
    Error(String),
}

/// Check if an Android signer (NIP-55) is available
#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
pub fn is_android_signer_available() -> bool {
    #[cfg(feature = "mobile_platform")]
    {
        crate::platform::Nip55Signer::is_signer_installed()
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        false
    }
}
/// Login with Android signer (NIP-55)
///
/// `npub` can be bech32 npub or hex public key.
/// `signer_package` overrides the default Amber package if provided.
#[cfg(feature = "mobile_platform")]
pub async fn login_with_android_signer(
    npub: &str,
    signer_package: Option<&str>,
) -> Result<(), String> {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::platform::Nip55Signer;

        log::info!("Attempting Android signer login...");

        let public_key =
            PublicKey::parse(npub).map_err(|e| format!("Invalid public key: {}", e))?;
        let pubkey_hex = public_key.to_hex();

        let package = signer_package
            .unwrap_or_else(|| Nip55Signer::default_package())
            .to_string();
        prepare_for_login_transition(&pubkey_hex, false).await;
        // Write signer package & storage keys BEFORE `write_auth_state` so
        // `record_active_account` snapshots the right package for this account.
        crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_hex)?;
        crate::platform::storage::set(STORAGE_KEY_METHOD, "android_signer")?;
        crate::platform::storage::set(STORAGE_KEY_SIGNER_PACKAGE, &package)?;

        let signer = Nip55Signer::new(public_key, package.clone());
        let signer_type = SignerType::AndroidSigner(Arc::new(signer));

        set_signer_with_pubkey(signer_type.clone(), public_key).await?;
        nostr_client::set_signer(signer_type).await?;

        write_auth_state(AuthState {
            pubkey: Some(pubkey_hex.clone()),
            is_authenticated: true,
            login_method: Some(LoginMethod::AndroidSigner),
        });

        log::info!(
            "Successfully logged in via Android signer with pubkey: {}",
            pubkey_hex
        );
        run_post_login_init();
        Ok(())
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = (npub, signer_package);
        Err("Android signer is only available on mobile".to_string())
    }
}

/// Auto-detect and login with Android signer (NIP-55)
///
/// Implements a 3-phase detection flow with automatic polling:
/// 1. **Poll**: Check for pending Intent result from a previous launch
/// 2. **ContentResolver**: Try to get pubkey from already-approved signers
/// 3. **Intent**: Launch get_public_key Intent, then auto-poll until the user
///    approves in the signer app and returns. No manual confirmation needed.
#[cfg(feature = "mobile_platform")]
pub async fn login_with_android_signer_auto() -> Result<AndroidSignerAutoResult, String> {
    use crate::platform::{IntentPollResult, Nip55Signer};

    async fn poll_until_login() -> Result<AndroidSignerAutoResult, String> {
        use crate::platform::{IntentPollResult, Nip55Signer};

        const LOGIN_POLL_INTERVAL: Duration = Duration::from_millis(500);
        const LOGIN_POLL_TIMEOUT: Duration = Duration::from_secs(120);

        let start = instant::Instant::now();
        loop {
            crate::platform::timer::sleep(LOGIN_POLL_INTERVAL).await;
            match Nip55Signer::poll_intent_result() {
                IntentPollResult::Ready { pubkey, package } => {
                    let pubkey_hex = pubkey.to_hex();
                    log::info!("NIP-55 auto-poll: got result from {}: {}", package, pubkey_hex);
                    Nip55Signer::clear_pending_result();
                    login_with_android_signer(&pubkey_hex, Some(&package)).await?;
                    return Ok(AndroidSignerAutoResult::LoggedIn(package));
                }
                IntentPollResult::Error(e) => {
                    log::warn!("NIP-55 auto-poll: error: {}", e);
                    Nip55Signer::clear_pending_result();
                    return Ok(AndroidSignerAutoResult::Error(e));
                }
                IntentPollResult::InFlight | IntentPollResult::None => {
                    if start.elapsed() >= LOGIN_POLL_TIMEOUT {
                        log::warn!("NIP-55 auto-poll: timed out after {:?}", LOGIN_POLL_TIMEOUT);
                        Nip55Signer::clear_pending_result();
                        return Ok(AndroidSignerAutoResult::Error(
                            "Timed out waiting for signer approval".to_string(),
                        ));
                    }
                }
            }
        }
    }

    log::info!("NIP-55 auto-detect: starting 3-phase flow");

    // Phase 1: Poll for pending Intent result from previous launch
    log::info!("NIP-55 auto-detect: phase 1 — polling for pending Intent result");
    match Nip55Signer::poll_intent_result() {
        IntentPollResult::Ready { pubkey, package } => {
            let pubkey_hex = pubkey.to_hex();
            log::info!(
                "NIP-55 auto-detect: found pending result from {}: {}",
                package,
                pubkey_hex
            );
            Nip55Signer::clear_pending_result();
            login_with_android_signer(&pubkey_hex, Some(&package)).await?;
            return Ok(AndroidSignerAutoResult::LoggedIn(package));
        }
        IntentPollResult::InFlight => {
            log::info!("NIP-55 auto-detect: Intent still in flight, auto-polling");
            return poll_until_login().await;
        }
        IntentPollResult::Error(e) => {
            log::warn!("NIP-55 auto-detect: previous Intent error: {}", e);
            Nip55Signer::clear_pending_result();
        }
        IntentPollResult::None => {
            log::debug!("NIP-55 auto-detect: no pending Intent result");
        }
    }

    // Phase 2: Try ContentResolver for already-approved signers
    log::info!("NIP-55 auto-detect: phase 2 — trying ContentResolver");
    let packages = Nip55Signer::get_signer_packages();
    if packages.is_empty() {
        return Err("No NIP-55 signer apps installed".to_string());
    }

    for package in &packages {
        log::info!("NIP-55 auto-detect: trying ContentResolver for {}", package);
        if let Some(pubkey) = Nip55Signer::request_public_key(package) {
            let pubkey_hex = pubkey.to_hex();
            log::info!(
                "NIP-55 auto-detect: ContentResolver success from {}: {}",
                package,
                pubkey_hex
            );
            login_with_android_signer(&pubkey_hex, Some(package)).await?;
            return Ok(AndroidSignerAutoResult::LoggedIn(package.clone()));
        }
    }

    // Phase 3: Launch Intent for first-time approval, then auto-poll
    log::info!("NIP-55 auto-detect: phase 3 — launching get_public_key Intent");
    match Nip55Signer::launch_get_public_key() {
        Ok(_) => {
            log::info!("NIP-55 auto-detect: Intent launched, auto-polling for result");
            poll_until_login().await
        }
        Err(e) => {
            log::error!("NIP-55 auto-detect: failed to launch Intent: {}", e);
            Ok(AndroidSignerAutoResult::Error(e))
        }
    }
}

/// Auto-detect and login with Android signer (NIP-55) — non-mobile stub.
#[cfg(not(feature = "mobile_platform"))]
#[allow(dead_code)]
pub async fn login_with_android_signer_auto() -> Result<AndroidSignerAutoResult, String> {
    Err("Android signer is only available on mobile".to_string())
}

/// Switch the active session to a previously saved account from [`account_roster`].
///
/// Runs full `logout()` state isolation first so zero secrets, relay lists, or
/// caches leak across accounts, then restores the target account's login method
/// (including per-account encrypted `ncryptsec` or NIP-46 bunker credentials).
pub async fn switch_to_account(target_pubkey_hex: &str) -> Result<(), String> {
    use crate::stores::account_roster::{self, RosterLoginMethod};
    use crate::stores::ui::notices::{self, UserNotice};

    let target_hex = target_pubkey_hex.trim().to_ascii_lowercase();
    let roster = account_roster::load_roster();
    let account = roster
        .into_iter()
        .find(|a| a.pubkey_hex.eq_ignore_ascii_case(&target_hex))
        .ok_or_else(|| "Account not found in roster".to_string())?;

    if get_pubkey().as_deref() == Some(account.pubkey_hex.as_str()) {
        return Ok(());
    }

    logout().await?;

    let pk = PublicKey::from_hex(&account.pubkey_hex)
        .map_err(|e| format!("Invalid roster pubkey: {e}"))?;
    let npub = pk
        .to_bech32()
        .map_err(|e| format!("Failed to encode npub: {e}"))?;
    let label = account
        .display_name
        .clone()
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&account.pubkey_hex));

    match account.method {
        RosterLoginMethod::ReadOnly => {
            login_with_npub(&npub).await?;
        }
        RosterLoginMethod::BrowserExtension => {
            #[cfg(target_family = "wasm")]
            {
                login_with_browser_extension().await?;
            }
            #[cfg(not(target_family = "wasm"))]
            {
                return Err("NIP-07 browser extension is only available on web".to_string());
            }
        }
        RosterLoginMethod::RemoteSigner => {
            let uri = account
                .bunker_uri
                .ok_or_else(|| "Saved bunker URI missing; please reconnect".to_string())?;
            if let Some(app_keys) = crate::platform::secure_storage::get_secret(
                &account_roster::account_app_keys_key(&account.pubkey_hex),
            ) {
                let (nostr_connect, public_key) = restore_nostr_connect(&uri, &app_keys).await?;
                if !public_key.to_hex().eq_ignore_ascii_case(&account.pubkey_hex) {
                    return Err("Remote signer returned a different account pubkey".to_string());
                }
                let _ = crate::platform::secure_storage::set_secret(STORAGE_KEY_APP_KEYS, &app_keys);
                let _ = crate::platform::storage::set(STORAGE_KEY_BUNKER_URI, &uri);
                let _ = crate::platform::storage::set(STORAGE_KEY_METHOD, "remote_signer");
                let _ = crate::platform::storage::set(STORAGE_KEY_NPUB, &public_key.to_hex());
                set_bunker_reconnect_error(None);
                clear_nip46_auth_url();
                let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
                set_signer_with_pubkey(signer_type.clone(), public_key).await?;
                nostr_client::set_signer(signer_type).await?;
                write_auth_state(AuthState {
                    pubkey: Some(public_key.to_hex()),
                    is_authenticated: true,
                    login_method: Some(LoginMethod::RemoteSigner),
                });
                run_post_login_init();
            } else {
                login_with_nostr_connect(&uri).await?;
            }
        }
        RosterLoginMethod::PrivateKey => {
            let ncryptsec = crate::platform::secure_storage::get_secret(
                &account_roster::account_ncryptsec_key(&account.pubkey_hex),
            )
            .ok_or_else(|| {
                "No encrypted key stored for this account; please sign in with your nsec or Google backup".to_string()
            })?;
            let _ = crate::platform::storage::set(STORAGE_KEY_NCRYPTSEC, &ncryptsec);
            let _ = crate::platform::storage::set(STORAGE_KEY_NPUB, &account.pubkey_hex);
            let _ = crate::platform::storage::set(STORAGE_KEY_METHOD, "private_key");
            *PASSWORD_PROMPT.write() = PasswordPromptState {
                required: true,
                ncryptsec: Some(ncryptsec),
                expected_pubkey: Some(account.pubkey_hex.clone()),
                error: None,
                loading: false,
            };
        }
        RosterLoginMethod::AndroidSigner => {
            #[cfg(feature = "mobile_platform")]
            {
                if let Some(pkg) = account.signer_package.clone() {
                    let _ = crate::platform::storage::set(STORAGE_KEY_SIGNER_PACKAGE, &pkg);
                    login_with_android_signer(&account.pubkey_hex, Some(&pkg)).await?;
                } else {
                    match login_with_android_signer_auto().await? {
                        AndroidSignerAutoResult::LoggedIn(_) => {}
                        AndroidSignerAutoResult::Error(e) => return Err(e),
                    }
                }
            }
            #[cfg(not(feature = "mobile_platform"))]
            {
                return Err("Android NIP-55 signer is only available on Android".to_string());
            }
        }
    }

    notices::push_notice(UserNotice::AccountSwitched { label });
    Ok(())
}

#[cfg(test)]
mod mirror_tests {
    use super::*;

    /// `write_auth_state` must keep the thread-safe pubkey mirror in sync
    /// with `AUTH_STATE.pubkey` across login transitions, and `clear_auth`
    /// must clear both — a stale mirror would admit the previous user's
    /// NIP-70 protected events as "own" after logout. The mirror read is
    /// also what the admission policy uses on non-Dioxus (tokio) threads.
    #[test]
    fn pubkey_mirror_tracks_auth_state() {
        // GlobalSignal access needs a Dioxus runtime on this thread; borrow
        // the one owned by a throwaway VirtualDom.
        let vdom = dioxus::prelude::VirtualDom::new(|| {
            dioxus::prelude::rsx! { div {} }
        });
        let _rt_guard = dioxus_core::RuntimeGuard::new(vdom.runtime());

        let test_pk = "0f563fe2cfdf180cb104586b95873379a0c1fdcfbc301a80c8255f33d15f039d";

        write_auth_state(AuthState {
            pubkey: Some(test_pk.to_string()),
            is_authenticated: true,
            login_method: Some(LoginMethod::PrivateKey),
        });
        assert_eq!(mirrored_pubkey().as_deref(), Some(test_pk));
        assert_eq!(AUTH_STATE.read().pubkey.as_deref(), Some(test_pk));

        // Simulated logout via clear_auth.
        clear_auth();
        assert_eq!(mirrored_pubkey(), None);
        assert_eq!(AUTH_STATE.read().pubkey, None);

        // Read-only login (is_authenticated=false) still mirrors the pubkey.
        write_auth_state(AuthState {
            pubkey: Some(test_pk.to_string()),
            is_authenticated: false,
            login_method: Some(LoginMethod::ReadOnly),
        });
        assert_eq!(mirrored_pubkey().as_deref(), Some(test_pk));
        clear_auth();
    }
}
