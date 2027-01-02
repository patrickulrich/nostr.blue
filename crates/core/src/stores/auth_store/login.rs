use super::*;
use crate::stores::nostr_client;
use crate::stores::signer::{set_signer_with_pubkey, SignerType};
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
#[cfg(target_family = "wasm")]
use nostr_browser_signer::BrowserSigner;
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use nostr::nips::nip19::ToBech32;
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use std::sync::Arc;
#[cfg(feature = "mobile_platform")]
use std::time::Duration;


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
            let hex_key = nostr::key::PublicKey::parse(&entry.npub)
                .ok()
                .map(|pk| pk.to_hex());
            let profile_opt = hex_key
                .as_deref()
                .and_then(|hex| profiles.get(hex))
                .or_else(|| profiles.get(&entry.npub));
            if let Some(profile) = profile_opt {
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

    let Ok(client) = nostr_client::ephemeral::ephemeral_client(
        None,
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
    let (auth, expected_npub) = match state {
        cloud_backup::GoogleBackupState::Choose { entries, auth } => {
            let Some(entry) = entries.into_iter().find(|e| e.file_id == file_id) else {
                *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(
                    "Selected backup entry was not found".to_string(),
                );
                return;
            };
            (auth, entry.npub)
        }
        _ => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error("Invalid state for restore".to_string());
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Working;

    match cloud_backup::restore_from_cloud_with_passphrase_checked(
        file_id,
        &expected_npub,
        &auth,
        passphrase,
    )
    .await
    {
        Ok(cloud_backup::CloudRestoreOutcome::Restored(restored)) => {
            let bundle = restored.bundle;
            match store_key_from_google_restore(&bundle.nsec_hex, bundle.nwc_uri.as_deref()).await {
                Ok(()) => {
                    *GOOGLE_BACKUP_STATE.write() =
                        cloud_backup::GoogleBackupState::Done { is_new_account: false };
                }
                Err(e) => {
                    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(format!(
                        "Failed to store key: {}",
                        e
                    ));
                }
            }
        }
        Ok(cloud_backup::CloudRestoreOutcome::LegacyConfirmationRequired(preview)) => {
            // P0-26: Never silently install a passphrase-less LegacyV1 backup;
            // require explicit user confirmation showing derived_npub and
            // never auto-import nwc_uri.
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::ConfirmLegacyRestore {
                    file_id: file_id.to_string(),
                    auth,
                    expected_npub,
                    derived_npub: preview.derived_npub,
                    had_nwc_uri: preview.had_nwc_uri,
                    bundle: preview.bundle,
                };
        }
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Failed to restore: {}", e));
        }
    }
}

/// Completes restoration of an unauthenticated LegacyV1 backup strictly after
/// explicit user confirmation. NEVER auto-imports `nwc_uri`.
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn confirm_legacy_google_restore() {
    use crate::services::cloud_backup;

    let prev = std::mem::replace(
        &mut *GOOGLE_BACKUP_STATE.write(),
        cloud_backup::GoogleBackupState::Working,
    );
    let (expected_npub, bundle) = match prev {
        cloud_backup::GoogleBackupState::ConfirmLegacyRestore {
            expected_npub,
            bundle,
            ..
        } => (expected_npub, bundle),
        other => {
            *GOOGLE_BACKUP_STATE.write() = other;
            return;
        }
    };

    if let Err(e) = cloud_backup::crypto::verify_bundle_npub(&bundle, Some(&expected_npub)) {
        *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(e);
        return;
    }

    log::warn!(
        "User explicitly confirmed restoring a legacy (passphrase-less) backup for {}; \
         nwc_uri will not be auto-imported — re-encrypt from Settings → Cloud Backup",
        expected_npub
    );
    match store_key_from_google_restore(&bundle.nsec_hex, None).await {
        Ok(()) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Done { is_new_account: false };
        }
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::Error(format!(
                "Failed to store key: {}",
                e
            ));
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
    let nsec_hex = crate::utils::zeroize_string::ZeroizeString(keys.secret_key().to_secret_hex());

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

    let prev = std::mem::replace(
        &mut *GOOGLE_BACKUP_STATE.write(),
        cloud_backup::GoogleBackupState::Working,
    );
    let auth = match prev {
        cloud_backup::GoogleBackupState::NoBackup(auth)
        | cloud_backup::GoogleBackupState::Choose { auth, .. } => auth,
        other => {
            *GOOGLE_BACKUP_STATE.write() = other;
            return;
        }
    };

    let passphrase_owned = crate::utils::zeroize_string::ZeroizeString(passphrase.to_string());
    #[cfg(target_arch = "wasm32")]
    let generated = {
        // Yield one frame so the `Working` spinner paints before synchronous scrypt KDF runs.
        crate::platform::timer::sleep_ms(0).await;
        cloud_backup::crypto::generate_recovery_key(&passphrase_owned)
    };
    #[cfg(not(target_arch = "wasm32"))]
    let generated = {
        let pass_for_kdf = passphrase_owned.clone();
        tokio::task::spawn_blocking(move || {
            cloud_backup::crypto::generate_recovery_key(&pass_for_kdf)
        })
        .await
        .map_err(|e| format!("Key generation task failed: {e}"))
        .and_then(|res| res)
    };

    let (ncryptsec, nsec_hex) = match generated {
        Ok(r) => r,
        Err(e) => {
            *GOOGLE_BACKUP_STATE.write() =
                cloud_backup::GoogleBackupState::Error(format!("Recovery key generation failed: {}", e));
            return;
        }
    };

    *GOOGLE_BACKUP_STATE.write() = cloud_backup::GoogleBackupState::ShowRecoveryKey {
        auth,
        ncryptsec,
        nsec_hex,
        passphrase: passphrase_owned,
    };
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub async fn confirm_key_and_create() {
    use crate::services::cloud_backup;

    // Atomically transition to `Working` so double-clicks cannot launch a second
    // concurrent Google Drive upload (and unlike `use_action`, never aborts an
    // already-started upload).
    let prev = std::mem::replace(
        &mut *GOOGLE_BACKUP_STATE.write(),
        cloud_backup::GoogleBackupState::Working,
    );
    let (auth, nsec_hex, passphrase) = match prev {
        cloud_backup::GoogleBackupState::ShowRecoveryKey {
            auth,
            nsec_hex,
            passphrase,
            ..
        } => (auth, nsec_hex, passphrase),
        other => {
            *GOOGLE_BACKUP_STATE.write() = other;
            return;
        }
    };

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
    let auto_password = crate::utils::zeroize_string::ZeroizeString(
        crate::services::cloud_backup::crypto::generate_auto_password(),
    );

    let ncryptsec = crate::utils::nip49::encrypt_secret_key(keys.secret_key(), &auto_password)
        .map_err(|e| format!("Encryption failed: {}", e))?;

    let pubkey_str = keys.public_key().to_string();
    prepare_for_login_transition(&pubkey_str, LoginMethod::PrivateKey, true).await;
    let login_gen = session_generation();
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
        let trimmed = uri.trim();
        if !trimmed.is_empty() {
            if <nostr::nips::nip47::NostrWalletConnectUri as std::str::FromStr>::from_str(trimmed)
                .is_ok()
            {
                let _ = crate::stores::nwc_store::save_nwc_uri_secure_for_pubkey_async(
                    &pubkey_str,
                    trimmed,
                    Some(login_gen),
                )
                .await;
                if !session_current(login_gen) {
                    return Err("Session changed during Google restore".to_string());
                }
            } else {
                log::warn!("Skipping malformed NWC URI during Google backup restore");
            }
        }
    }

    *KEYS.write() = Some(keys.clone());
    let signer = SignerType::Keys(keys);
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| e.to_string())?;
    set_signer_with_pubkey(signer.clone(), pubkey).await?;
    if !session_current(login_gen) {
        return Err("Session changed during Google restore".to_string());
    }
    nostr_client::set_signer(signer).await?;
    if !session_current(login_gen) {
        return Err("Session changed during Google restore".to_string());
    }
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str),
        is_authenticated: true,
        login_method: Some(LoginMethod::PrivateKey),
    });
    run_post_login_init();
    Ok(())
}

static PRESERVE_STAGED_SHARE_DEPTH: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// True while a same-pubkey Read-Only (`npub`) -> authenticated sign-in upgrade
/// or an active `/share` inline sign-in modal is running, telling `account_reset`
/// to keep staged incoming share payloads and backing files intact.
pub fn should_preserve_staged_share_on_reset() -> bool {
    PRESERVE_STAGED_SHARE_DEPTH.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// RAII guard that preserves staged incoming share payloads and backing files
/// across a Read-Only -> signed-in upgrade or inline `/share` sign-in flow.
pub struct PreserveStagedShareGuard(());

impl PreserveStagedShareGuard {
    pub fn acquire() -> Self {
        PRESERVE_STAGED_SHARE_DEPTH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(())
    }
}

impl Drop for PreserveStagedShareGuard {
    fn drop(&mut self) {
        PRESERVE_STAGED_SHARE_DEPTH.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Cleanly tear down a previous account session when signing into a different
/// account OR switching login methods for the same account (`D9`), reset Guest
/// session state on Guest -> Account transitions (`W3-P1-01`), and remove stale
/// unrelated auth markers such as `STORAGE_KEY_GOOGLE_BACKUP_USER`.
pub(super) async fn prepare_for_login_transition(
    incoming_pubkey_hex: &str,
    incoming_method: LoginMethod,
    preserve_google_marker: bool,
) {
    // Immediately invalidate any in-flight teardown (such as
    // `cancel_password_prompt_teardown`) or stale async task BEFORE mutating
    // credentials, storage, or attaching a signer (`W3-P1-01` / `W3-P1-02`).
    supersede_session();
    let transition_gen = session_generation();
    if !preserve_google_marker {
        let _ = crate::platform::storage::delete(STORAGE_KEY_GOOGLE_BACKUP_USER);
    }
    // Scrub any orphaned legacy unscoped NWC URI before `STORAGE_KEY_NPUB` can be
    // overwritten by a different incoming account (e.g. after a boot-restore failure
    // that called `clear_auth()` without logging out).
    crate::stores::nwc_store::scrub_legacy_nwc_uri_if_owner_mismatch(incoming_pubkey_hex).await;
    if !session_current(transition_gen) {
        return;
    }
    let (prev_account, prev_method) = {
        let auth = AUTH_STATE.peek();
        (auth.pubkey.clone(), auth.login_method.clone())
    };
    let pubkey_changed = prev_account
        .as_deref()
        .is_some_and(|prev| !prev.eq_ignore_ascii_case(incoming_pubkey_hex));
    let method_changed = prev_account.is_some() && prev_method.as_ref() != Some(&incoming_method);
    let is_read_only_upgrade = !pubkey_changed
        && matches!(prev_method, Some(LoginMethod::ReadOnly))
        && incoming_method.requires_signer();
    if let Some(ref prev) = prev_account
        && (pubkey_changed || method_changed)
    {
        let _preserve_share = if is_read_only_upgrade {
            Some(PreserveStagedShareGuard::acquire())
        } else {
            None
        };
        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
        let saved_google_state =
            preserve_google_marker.then(|| GOOGLE_BACKUP_STATE.peek().clone());
        log::info!(
            "Transitioning active session from {} ({:?}) to {} ({:?}); resetting previous account state",
            prev,
            prev_method,
            incoming_pubkey_hex,
            incoming_method
        );
        stop_and_flush_session_before_supersede().await;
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
        let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_APP_KEYS).await;
        set_bunker_reconnect_error(None);
        clear_nip46_auth_url();
        crate::stores::nwc_store::disconnect_nwc_async(true).await;
        crate::lifecycle::run_pre_clear_auth_hooks().await;
        clear_auth();
        crate::lifecycle::run_logout_sync_hooks(Some(prev.as_str()));
        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
        if let Some(state) = saved_google_state {
            *GOOGLE_BACKUP_STATE.write() = state;
        }
        crate::stores::signer::clear_signer();
        if let Err(e) = crate::lifecycle::run_post_logout_async_hooks(Some(prev.clone())).await {
            log::warn!("Post-logout async cleanup warning during account switch: {}", e);
        }
        // Wipe & zeroize secure-storage memory cache AFTER async hooks finish
        // deleting outgoing session secrets.
        crate::platform::secure_storage::clear_memory_cache();
    } else if prev_account.is_none() {
        // Guest -> Account transition (`W3-P1-01`): run synchronous account &
        // vertical resets and clear legacy unscoped NIP-78 cache keys via
        // `run_logout_sync_hooks(None)` (which invokes `account_reset::reset_all_account_state(None)`
        // while honoring `PreserveStagedShareGuard` for inline `/share` sign-in).
        // Cold-boot same-account restores populate `AUTH_STATE.pubkey = Some(...)`
        // synchronously in `init_auth()` and never enter this branch.
        log::info!(
            "Transitioning from Guest session to {} ({:?}); resetting guest state",
            incoming_pubkey_hex,
            incoming_method
        );
        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
        let saved_google_state =
            preserve_google_marker.then(|| GOOGLE_BACKUP_STATE.peek().clone());
        set_bunker_reconnect_error(None);
        clear_nip46_auth_url();
        crate::lifecycle::run_logout_sync_hooks(None);
        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
        if let Some(state) = saved_google_state {
            *GOOGLE_BACKUP_STATE.write() = state;
        }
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
    prepare_for_login_transition(&pubkey_str, LoginMethod::PrivateKey, false).await;
    let login_gen = session_generation();
    ensure_desktop_fallback_vault_unlocked(login_gen).await?;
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
    if !session_current(login_gen) {
        return Err("Session changed during login".to_string());
    }
    nostr_client::set_signer(signer).await?;
    if !session_current(login_gen) {
        return Err("Session changed during login".to_string());
    }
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
pub(super) async fn login_with_keys_internal(keys: Keys) -> Result<(), String> {
    supersede_session();
    let login_gen = session_generation();
    let pubkey = keys.public_key();
    let pubkey_str = pubkey.to_string();
    *KEYS.write() = Some(keys.clone());
    let signer = SignerType::Keys(keys);
    set_signer_with_pubkey(signer.clone(), pubkey).await?;
    if !session_current(login_gen) {
        return Err("Session changed during key unlock".to_string());
    }
    nostr_client::set_signer(signer).await?;
    if !session_current(login_gen) {
        return Err("Session changed during key unlock".to_string());
    }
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
    let prev_account = AUTH_STATE.peek().pubkey.clone();
    // Immediately invalidate any in-flight cancelled-session teardown before
    // awaiting flush/read-only transitions (`W3-P1-01` / `W3-P1-02`).
    supersede_session();
    // Switching sessions (e.g. from a signed-in account to read-only):
    // stop live subscriptions, flush pending preference snapshots while the old
    // signer & session are still active, discard stragglers, supersede session,
    // clear KEYS and stored secret credentials, and reset all account-scoped
    // state so nothing from the prior session leaks into read-only mode.
    stop_and_flush_session_before_supersede().await;
    let login_gen = session_generation();
    nostr_client::set_read_only().await?;
    if !session_current(login_gen) {
        return Err("Session changed during read-only login".to_string());
    }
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
    let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_APP_KEYS).await;
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    crate::stores::nwc_store::scrub_legacy_nwc_uri_if_owner_mismatch(&pubkey_str).await;
    crate::stores::nwc_store::disconnect_nwc_async(true).await;
    crate::lifecycle::run_pre_clear_auth_hooks().await;
    if !session_current(login_gen) {
        return Err("Session changed during read-only login".to_string());
    }
    clear_auth();
    crate::lifecycle::run_logout_sync_hooks(prev_account.as_deref());
    crate::stores::signer::clear_signer();
    if let Err(e) = crate::lifecycle::run_post_logout_async_hooks(prev_account.clone()).await {
        log::warn!("Post-logout async cleanup warning during read-only login: {}", e);
    }
    crate::platform::secure_storage::clear_memory_cache();
    if !session_current(login_gen) {
        return Err("Session changed during read-only login".to_string());
    }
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
        crate::platform::spawn::spawn_forever_catch_unwind("ro_nip65_init", async move {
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
        // Warm the signed-in read-only user's own Kind-0 immediately from DB.
        let _ = crate::stores::profiles::warm_profile_from_db(pubkey).await;
        if !session_current(generation) {
            return Ok(());
        }
        match crate::utils::sdk_compat::db_contact_profiles(&client, pubkey).await {
            Ok(db_contacts) => {
                if !session_current(generation) {
                    return Ok(());
                }
                let inserted =
                    crate::stores::profiles::insert_db_warmed_profiles(&db_contacts);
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
        let pre_gen = session_generation();
        let browser_signer = BrowserSigner::new()
            .map_err(|e| format!("Failed to initialize browser signer: {}", e))?;
        let signer = SignerType::BrowserExtension(Arc::new(browser_signer));
        let pubkey = crate::platform::future::with_timeout_ms(signer.public_key(), 15_000)
            .await
            .map_err(|_| "Browser extension did not respond within 15 seconds".to_string())?
            .map_err(|e| format!("Failed to get public key from extension: {}", e))?;
        if !session_current(pre_gen) {
            return Err("Session changed during browser extension login".to_string());
        }
        let pubkey_str = pubkey.to_hex();
        prepare_for_login_transition(&pubkey_str, LoginMethod::BrowserExtension, false).await;
        let login_gen = session_generation();
        crate::platform::storage::set(STORAGE_KEY_METHOD, "extension")?;
        crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)?;
        set_signer_with_pubkey(signer.clone(), pubkey).await?;
        if !session_current(login_gen) {
            return Err("Session changed during browser extension login".to_string());
        }
        nostr_client::set_signer(signer).await?;
        if !session_current(login_gen) {
            return Err("Session changed during browser extension login".to_string());
        }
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
/// Read the active NIP-07 browser extension public key (hex) without mutating
/// the current session — used by `Add Account` to reject re-adding the active key.
pub async fn peek_browser_extension_pubkey() -> Result<String, String> {
    #[cfg(target_family = "wasm")]
    {
        let browser_signer = BrowserSigner::new()
            .map_err(|e| format!("Failed to initialize browser signer: {}", e))?;
        let signer = SignerType::BrowserExtension(Arc::new(browser_signer));
        let pubkey = crate::platform::future::with_timeout_ms(signer.public_key(), 10_000)
            .await
            .map_err(|_| "Browser extension did not respond within 10 seconds".to_string())?
            .map_err(|e| format!("Failed to get public key from extension: {}", e))?;
        Ok(pubkey.to_hex())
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
        prepare_for_login_transition(&pubkey_hex, LoginMethod::AndroidSigner, false).await;
        let login_gen = session_generation();
        // Write signer package & storage keys BEFORE `write_auth_state` so
        // `record_active_account` snapshots the right package for this account.
        crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_hex)?;
        crate::platform::storage::set(STORAGE_KEY_METHOD, "android_signer")?;
        crate::platform::storage::set(STORAGE_KEY_SIGNER_PACKAGE, &package)?;

        let signer = Nip55Signer::new(public_key, package.clone());
        let signer_type = SignerType::AndroidSigner(Arc::new(signer));

        set_signer_with_pubkey(signer_type.clone(), public_key).await?;
        if !session_current(login_gen) {
            return Err("Session changed during Android signer login".to_string());
        }
        nostr_client::set_signer(signer_type).await?;
        if !session_current(login_gen) {
            return Err("Session changed during Android signer login".to_string());
        }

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

        let start = universal_time::Instant::now();
        let poll_gen = session_generation();
        loop {
            crate::platform::timer::sleep(LOGIN_POLL_INTERVAL).await;
            if !session_current(poll_gen) {
                return Ok(AndroidSignerAutoResult::Error(
                    "Session changed while waiting for Android signer".to_string(),
                ));
            }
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

