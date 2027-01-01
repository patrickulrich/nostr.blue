use super::*;
use crate::stores::nostr_client;
use crate::stores::signer::{set_signer_with_pubkey, SignerType};
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip19::ToBech32;
use std::sync::Arc;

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
                            write_auth_state_without_roster(AuthState {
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
                            write_auth_state_without_roster(AuthState {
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
                            write_auth_state_without_roster(AuthState {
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
                            write_auth_state_without_roster(AuthState {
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
                            write_auth_state_without_roster(AuthState {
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
/// Full teardown for cancelled password unlock prompts and un-unlockable
/// Google-Drive-backed sessions (`D5`), clearing all stored credentials,
/// account-scoped signals/caches, signer state, and background monitors.
fn teardown_cancelled_session() {
    let account = AUTH_STATE.peek().pubkey.clone();
    supersede_session();
    let teardown_gen = session_generation();
    clear_auth();
    for (storage_key, label) in [
        (STORAGE_KEY_NCRYPTSEC, "ncryptsec"),
        (STORAGE_KEY_NSEC, "nsec"),
        (STORAGE_KEY_NPUB, "npub"),
        (STORAGE_KEY_METHOD, "method"),
        (STORAGE_KEY_BUNKER_URI, "bunker URI"),
        (STORAGE_KEY_APP_KEYS, "app keys"),
        (STORAGE_KEY_SIGNER_PACKAGE, "signer package"),
        (STORAGE_KEY_AUTO_PASSWORD, "auto password"),
        (STORAGE_KEY_GOOGLE_BACKUP_USER, "google backup user"),
    ] {
        if let Err(e) = crate::platform::storage::delete(storage_key) {
            log::error!("Failed to delete {label}: {e}");
        }
    }
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    crate::lifecycle::run_logout_sync_hooks(account.as_deref());
    crate::stores::signer::clear_signer();
    let teardown_account = account.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("cancel_password_prompt_teardown", async move {
        if !session_current(teardown_gen) {
            return;
        }
        let _ = nostr_client::set_read_only().await;
        if !session_current(teardown_gen) {
            return;
        }
        let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_APP_KEYS).await;
        if !session_current(teardown_gen) {
            return;
        }
        crate::stores::nwc_store::disconnect_nwc_async(true).await;
        if !session_current(teardown_gen) {
            return;
        }
        crate::lifecycle::run_pre_clear_auth_hooks().await;
        if !session_current(teardown_gen) {
            return;
        }
        let _ = crate::lifecycle::run_post_logout_async_hooks(teardown_account).await;
        if !session_current(teardown_gen) {
            return;
        }
        // Clear & zeroize secure-storage memory cache AFTER async logout hooks
        // finish deleting session secrets so headless desktop fallback vaults
        // can commit deletions before wiping their in-memory master key.
        crate::platform::secure_storage::clear_memory_cache();
    });
}

pub(super) fn prompt_for_password(ncryptsec: String) {
    if crate::platform::storage::get::<String>(STORAGE_KEY_GOOGLE_BACKUP_USER).is_ok() {
        log::info!(
            "Stored session came from a Google Drive backup; sign in with Google to restore it"
        );
        teardown_cancelled_session();
        return;
    }
    *PASSWORD_PROMPT.write() = PasswordPromptState {
        required: true,
        ncryptsec: Some(ncryptsec),
        expected_pubkey: None,
        pending_switch_label: None,
        is_account_switch: false,
        error: None,
        loading: false,
    };
}

/// Boot-time NIP-07 extension timeout (`D10`): never block `AUTH_RESTORING` indefinitely.
const BOOT_NIP07_TIMEOUT_MS: u32 = 15_000;
/// Boot-time NIP-46 bunker reconnect timeout (`D10`): 20s at boot instead of 120s.
const BOOT_NIP46_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

pub async fn restore_session_async() {
    log::info!("Restoring session...");
    let boot_gen = session_generation();
    if let Ok(method_str) = crate::platform::storage::get::<String>(STORAGE_KEY_METHOD) {
        match method_str.as_str() {
            "extension" => {
                match crate::platform::future::with_timeout_ms(
                    login_with_browser_extension(),
                    BOOT_NIP07_TIMEOUT_MS,
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        if session_current(boot_gen) {
                            log::error!("Failed to restore browser extension session: {}", e);
                            clear_auth();
                        }
                    }
                    Err(_) => {
                        if session_current(boot_gen) {
                            log::warn!(
                                "Timed out restoring browser extension session after {}ms",
                                BOOT_NIP07_TIMEOUT_MS
                            );
                            clear_auth();
                        }
                    }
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
                        pending_switch_label: None,
                        is_account_switch: false,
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
                    && let Err(e) = login_with_npub(&npub).await
                    && session_current(boot_gen)
                {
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
                    if let Err(e) = login_with_android_signer(&npub, Some(&package)).await
                        && session_current(boot_gen)
                    {
                        log::error!("Failed to restore Android signer session: {}", e);
                        clear_auth();
                    }
                }
            }
            "remote_signer" => {
                use crate::platform::secure_storage::SecretLookup;
                let bunker_uri = crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI);
                let app_keys_lookup =
                    crate::platform::secure_storage::lookup_or_migrate(STORAGE_KEY_APP_KEYS);
                match (bunker_uri, app_keys_lookup) {
                    (Ok(bunker_uri), SecretLookup::Found(app_keys_str)) => {
                        let app_keys_str = crate::utils::zeroize_string::ZeroizeString(app_keys_str);
                        match restore_nostr_connect_with_timeout(
                            &bunker_uri,
                            &app_keys_str,
                            BOOT_NIP46_TIMEOUT,
                        )
                        .await
                        {
                            Ok((nostr_connect, public_key)) => {
                                if !session_current(boot_gen) {
                                    return;
                                }
                                set_bunker_reconnect_error(None);
                                let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
                                match set_signer_with_pubkey(signer_type.clone(), public_key).await
                                {
                                    Ok(_) => {
                                        if !session_current(boot_gen) {
                                            return;
                                        }
                                        match nostr_client::set_signer(signer_type).await {
                                            Ok(_) => {
                                                if !session_current(boot_gen) {
                                                    return;
                                                }
                                                run_post_login_init();
                                                log::info!("Successfully restored remote signer session");
                                            }
                                            Err(e) => {
                                                if !session_current(boot_gen) {
                                                    return;
                                                }
                                                log::error!(
                                                    "Failed to set remote signer on client: {}",
                                                    e
                                                );
                                                set_bunker_reconnect_error(Some(format!(
                                                    "Could not attach remote signer: {e}"
                                                )));
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        if !session_current(boot_gen) {
                                            return;
                                        }
                                        log::error!("Failed to restore remote signer: {}", e);
                                        set_bunker_reconnect_error(Some(format!(
                                            "Remote signer setup failed: {e}"
                                        )));
                                    }
                                }
                            }
                            Err(e) => {
                                if !session_current(boot_gen) {
                                    return;
                                }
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
                    }
                    (_, SecretLookup::Error(err)) => {
                        // Transient OS keyring / Android Keystore failure: preserve all
                        // saved bunker credentials and let the user retry once storage is
                        // unlocked/available.
                        log::warn!(
                            "Secure storage temporarily unavailable while restoring remote signer (keeping credentials): {}",
                            err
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
                        set_bunker_reconnect_error(Some(format!(
                            "Secure storage temporarily unavailable: {err}"
                        )));
                    }
                    _ => {
                        log::error!(
                            "Cannot restore remote signer session: incomplete saved credentials (missing bunker URI or app keys)"
                        );
                        clear_auth();
                        let _ = crate::platform::storage::delete(STORAGE_KEY_BUNKER_URI);
                        let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_APP_KEYS).await;
                        let _ = crate::platform::storage::delete(STORAGE_KEY_APP_KEYS);
                        let _ = crate::platform::storage::delete(STORAGE_KEY_METHOD);
                        let _ = crate::platform::storage::delete(STORAGE_KEY_NPUB);
                    }
                }
            }
            _ => {}
        }
    }
}


/// Monotonic session counter. `run_post_login_init` captures a generation
/// at the start of its pipeline and re-checks it after every `.await`;
/// `logout` and `login_with_npub` bump it so a logout or a second login
/// during the pipeline cannot let the stale pipeline write state.
pub(super) static SESSION_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `generation` is still the current session.
pub fn session_current(generation: u64) -> bool {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.load(Ordering::SeqCst) == generation
}

/// The current session generation, to be re-checked with
/// [`session_current`] after an `.await` that must not outlive its session.
pub fn session_generation() -> u64 {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.load(Ordering::SeqCst)
}

/// Invalidate any in-flight post-login pipeline (logout / session switch).
pub(super) fn supersede_session() {
    use std::sync::atomic::Ordering;
    SESSION_GENERATION.fetch_add(1, Ordering::SeqCst);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn supersede_session_for_tests() {
    supersede_session();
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


/// Stop live session subscriptions, flush pending preference blobs, and drain
/// the publish queue within a bounded timeout while the outgoing session is
/// still current (and its signer + write relays are still attached), then
/// advance `SESSION_GENERATION`.
pub(super) async fn stop_and_flush_session_before_supersede() {
    crate::stores::relay::stop_relay_list_subscription().await;
    crate::lifecycle::run_pre_supersede_hooks().await;
    // Drain the publish queue BEFORE bumping `SESSION_GENERATION` so in-flight
    // sends (including the NIP-78 preference flush just enqueued above) finish
    // cleanly without racing `supersede_session()`.
    let _ = crate::stores::publish_queue::drain_before_shutdown(
        std::time::Duration::from_secs(8),
    )
    .await;
    // Invalidate any in-flight post-login pipeline or background tasks.
    supersede_session();
}

/// On headless Linux desktop fallback vaults, logout zeroizes the in-memory
/// passphrase key and locks the vault. Before a newly signed-in or switched
/// account writes secrets, prompt to unlock the fallback vault and wait for
/// unlock (aborting cleanly if the session generation changes).
pub(super) async fn ensure_desktop_fallback_vault_unlocked(
    expected_gen: u64,
) -> Result<(), String> {
    let info = crate::platform::secure_storage::web_vault_info();
    if !info.is_desktop_fallback || !info.locked {
        return Ok(());
    }
    log::info!(
        "Desktop fallback vault is locked; awaiting passphrase unlock before continuing sign-in"
    );
    crate::platform::secure_storage::wait_for_desktop_vault_unlock().await;
    if !session_current(expected_gen) {
        return Err("Session changed while waiting for vault unlock".to_string());
    }
    Ok(())
}

/// Logout and clear credentials.
///
/// Returns an error if local AI chat history could not be cleared so the caller can
/// keep the user signed in and surface the failure.
pub async fn logout() -> Result<(), String> {
    log::info!("Logging out...");
    // Captured up front before `clear_auth` so per-pubkey storage deletes and
    // post-clear AI chat state cleanup target the outgoing account (`D9`).
    let account = AUTH_STATE.read().pubkey.clone();
    // Stop live subscriptions, flush pending preference saves while the old
    // signer & session are still active, discard stragglers, then supersede.
    stop_and_flush_session_before_supersede().await;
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
    let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_APP_KEYS).await;
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    crate::stores::nwc_store::disconnect_nwc_async(true).await;
    crate::lifecycle::run_pre_clear_auth_hooks().await;
    clear_auth();
    // Every account-scoped in-memory reset and the per-pubkey cache deletes,
    // in one place (registered by root `stores::account_reset`). Runs in this
    // sync span — after `clear_auth`, before the next `await` — so no reactive
    // effect can re-populate the reset state while the account is still signed in.
    crate::lifecycle::run_logout_sync_hooks(account.as_deref());
    crate::stores::signer::clear_signer();
    let post_logout_res = crate::lifecycle::run_post_logout_async_hooks(account).await;
    // Wipe & zeroize cached secrets and any headless desktop fallback master key
    // AFTER post-logout async hooks finish deleting session secrets.
    crate::platform::secure_storage::clear_memory_cache();
    post_logout_res
}
/// Clear authentication state
pub fn clear_auth() {
    write_auth_state(AuthState::default());
    *KEYS.write() = None;
    crate::stores::nwc_store::on_auth_cleared();
    crate::lifecycle::run_session_clear_hooks();
}
/// Restore session by decrypting stored ncryptsec with password
///
/// This function handles both:
/// - Decryption of existing ncryptsec
/// - Migration of legacy plaintext nsec to encrypted format
pub async fn restore_with_password(password: &str) -> Result<(), String> {
    use crate::stores::ui::notices::{self, UserNotice};

    let prompt_state = PASSWORD_PROMPT.read().clone();
    let pending_label = prompt_state.pending_switch_label.clone();
    PASSWORD_PROMPT.write().loading = true;
    PASSWORD_PROMPT.write().error = None;
    let fail = |err: String| -> Result<(), String> {
        let mut p = PASSWORD_PROMPT.write();
        p.loading = false;
        p.error = Some(err.clone());
        Err(err)
    };
    if let Some(ncryptsec) = prompt_state.ncryptsec {
        match crate::utils::nip49::decrypt_ncryptsec(&ncryptsec, password) {
            Ok(keys) => {
                let decrypted_hex = keys.public_key().to_hex();
                if let Some(ref expected) = prompt_state.expected_pubkey
                    && !decrypted_hex.eq_ignore_ascii_case(expected)
                {
                    return fail(format!(
                        "Decrypted key ({}) does not match selected account ({})",
                        crate::utils::format::truncate_pubkey(&decrypted_hex),
                        crate::utils::format::truncate_pubkey(expected),
                    ));
                }
                if prompt_state.is_account_switch {
                    // Detach the logout -> storage-write -> login transition into
                    // `spawn_forever_catch_unwind` so that `logout()` resetting
                    // `PASSWORD_PROMPT` and unmounting `PasswordModalInner` never
                    // cancels the in-flight account switch task.
                    let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
                    let ncryptsec_owned = ncryptsec.clone();
                    let label_owned = pending_label.clone();
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "private_key_account_switch",
                        async move {
                            let res = async {
                                logout().await?;
                                let switch_gen = session_generation();
                                ensure_desktop_fallback_vault_unlocked(switch_gen).await?;
                                crate::platform::storage::set(
                                    STORAGE_KEY_NCRYPTSEC,
                                    &ncryptsec_owned,
                                )?;
                                crate::platform::storage::set(STORAGE_KEY_NPUB, &decrypted_hex)?;
                                crate::platform::storage::set(STORAGE_KEY_METHOD, "private_key")?;
                                if !session_current(switch_gen) {
                                    return Err("Session changed during account switch".to_string());
                                }
                                login_with_keys_internal(keys).await?;
                                *PASSWORD_PROMPT.write() = PasswordPromptState::default();
                                if let Some(label) = label_owned {
                                    notices::push_notice(UserNotice::AccountSwitched { label });
                                }
                                Ok(())
                            }
                            .await;
                            let _ = tx.send(res);
                        },
                    );
                    match rx.await {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(e)) => fail(e),
                        Err(_) => fail("Account switch interrupted".to_string()),
                    }
                } else {
                    let _ = crate::platform::storage::set(STORAGE_KEY_NPUB, &decrypted_hex);
                    if let Err(e) = login_with_keys_internal(keys).await {
                        return fail(e);
                    }
                    *PASSWORD_PROMPT.write() = PasswordPromptState::default();
                    if let Some(label) = pending_label {
                        notices::push_notice(UserNotice::AccountSwitched { label });
                    }
                    Ok(())
                }
            }
            Err(e) => fail(e.to_string()),
        }
    } else if let Ok(nsec) = crate::platform::storage::get::<String>(STORAGE_KEY_NSEC) {
        let nsec = crate::utils::zeroize_string::ZeroizeString(nsec);
        if let Some(err) = crate::utils::nip49::validate_password(password) {
            return fail(err);
        }
        let keys = match Keys::parse(&nsec) {
            Ok(k) => k,
            Err(e) => return fail(format!("Invalid stored key: {}", e)),
        };
        let ncryptsec = match crate::utils::nip49::encrypt_secret_key_with_security(
            keys.secret_key(),
            password,
            nostr::nips::nip49::KeySecurity::Weak,
        ) {
            Ok(enc) => enc,
            Err(e) => return fail(format!("Encryption failed: {}", e)),
        };
        if let Err(e) = crate::platform::storage::set(STORAGE_KEY_NCRYPTSEC, &ncryptsec) {
            return fail(format!("Failed to save encrypted key: {}", e));
        }
        if let Err(e) = crate::platform::storage::delete(STORAGE_KEY_NSEC) {
            return fail(format!("Failed to remove legacy key: {}", e));
        }
        if let Err(e) = login_with_keys_internal(keys).await {
            return fail(e);
        }
        *PASSWORD_PROMPT.write() = PasswordPromptState::default();
        if let Some(label) = pending_label {
            notices::push_notice(UserNotice::AccountSwitched { label });
        }
        log::info!("Successfully migrated key to encrypted format");
        Ok(())
    } else {
        fail("No stored key found".to_string())
    }
}
/// Cancel password prompt. Performs full session teardown on cold-boot unlock
/// (`D5`), but leaves the currently signed-in account untouched when canceling
/// an in-progress account switch.
pub fn cancel_password_prompt() {
    let was_account_switch = PASSWORD_PROMPT.peek().is_account_switch;
    *PASSWORD_PROMPT.write() = PasswordPromptState::default();
    if !was_account_switch {
        teardown_cancelled_session();
    }
}

/// Switch the active session to a previously saved account from [`account_roster`].
///
/// Pre-validates target credentials, platform availability, NIP-07/NIP-46/NIP-55
/// pubkey match, and NIP-49 password unlock BEFORE calling `logout()` so a failed
/// or canceled switch never strands the user signed out (`D11`).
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

    let pk = PublicKey::from_hex(&account.pubkey_hex)
        .map_err(|e| format!("Invalid roster pubkey: {e}"))?;
    let npub = pk
        .to_bech32()
        .map_err(|e| format!("Failed to encode npub: {e}"))?;
    let label = crate::stores::profiles::get_profile(&account.pubkey_hex)
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .or_else(|| account.display_name.clone())
        .unwrap_or_else(|| crate::utils::format::format_npub_short(&account.pubkey_hex));

    let pre_gen = session_generation();

    // Pre-validate credentials, remote connections, and pubkey matches BEFORE
    // calling `logout()` so failures leave the active account untouched (`D11`).
    enum PrevalidatedTarget {
        ReadOnly,
        #[cfg(target_family = "wasm")]
        BrowserExtension,
        RemoteSigner {
            clean_bunker_uri: String,
            app_keys: crate::utils::zeroize_string::ZeroizeString,
            nostr_connect: Box<nostr_connect::client::NostrConnect>,
            public_key: PublicKey,
        },
        #[cfg(feature = "mobile_platform")]
        AndroidSigner {
            package: Option<String>,
        },
    }

    let prevalidated = match account.method {
        RosterLoginMethod::ReadOnly => PrevalidatedTarget::ReadOnly,
        RosterLoginMethod::BrowserExtension => {
            #[cfg(target_family = "wasm")]
            {
                let browser_signer = nostr_browser_signer::BrowserSigner::new()
                    .map_err(|e| format!("Browser extension unavailable: {e}"))?;
                let signer = SignerType::BrowserExtension(Arc::new(browser_signer));
                let ext_pk = crate::platform::future::with_timeout_ms(
                    signer.public_key(),
                    BOOT_NIP07_TIMEOUT_MS,
                )
                .await
                .map_err(|_| "Browser extension timed out".to_string())?
                .map_err(|e| format!("Failed to read public key from extension: {e}"))?;
                if !ext_pk.to_hex().eq_ignore_ascii_case(&account.pubkey_hex) {
                    return Err(format!(
                        "Browser extension is currently unlocked to a different account ({}); switch accounts in your extension first",
                        crate::utils::format::truncate_pubkey(&ext_pk.to_hex()),
                    ));
                }
                PrevalidatedTarget::BrowserExtension
            }
            #[cfg(not(target_family = "wasm"))]
            {
                return Err("NIP-07 browser extension is only available on web".to_string());
            }
        }
        RosterLoginMethod::RemoteSigner => {
            let uri_str = account
                .bunker_uri
                .clone()
                .ok_or_else(|| "Saved bunker URI missing; please reconnect".to_string())?;
            let parsed_uri = nostr::nips::nip46::NostrConnectUri::parse(&uri_str)
                .map_err(|e| format!("Saved bunker URI is invalid: {e}"))?;
            let saved_app_keys = crate::platform::secure_storage::get_secret(
                &account_roster::account_app_keys_key(&account.pubkey_hex),
            )
            .map(crate::utils::zeroize_string::ZeroizeString);

            let connect_res: Result<(nostr_connect::client::NostrConnect, PublicKey, String, crate::utils::zeroize_string::ZeroizeString), String> =
                if let Some(app_keys) = saved_app_keys {
                    let (nc, remote_pk) = restore_nostr_connect(&uri_str, &app_keys).await?;
                    let clean_uri = nc
                        .bunker_uri()
                        .await
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| uri_str.clone());
                    Ok((nc, remote_pk, clean_uri, app_keys))
                } else {
                    use nostr::key::AsyncGetPublicKey;
                    let fresh_keys = Keys::generate();
                    let nc = build_nostr_connect(
                        parsed_uri,
                        fresh_keys,
                        std::time::Duration::from_secs(120),
                    )
                    .map_err(|e| format!("Failed to connect remote signer: {e}"))?;
                    let remote_pk = nc
                        .get_public_key_async()
                        .await
                        .map_err(|e| format!("Remote signer not responding: {e}"))?;
                    let clean_uri = nc
                        .bunker_uri()
                        .await
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| uri_str.clone());
                    let app_keys_bech32 = crate::utils::zeroize_string::ZeroizeString(
                        nc.local_keys()
                            .secret_key()
                            .to_bech32()
                            .map_err(|e| format!("Failed to encode NIP-46 app keys: {e}"))?,
                    );
                    Ok((nc, remote_pk, clean_uri, app_keys_bech32))
                };

            let (nostr_connect, public_key, clean_bunker_uri, app_keys) = match connect_res {
                Ok(v) => v,
                Err(e) => {
                    clear_nip46_auth_url();
                    return Err(e);
                }
            };
            if !session_current(pre_gen) {
                clear_nip46_auth_url();
                return Err("Session changed during remote signer switch".to_string());
            }
            if !public_key.to_hex().eq_ignore_ascii_case(&account.pubkey_hex) {
                clear_nip46_auth_url();
                return Err("Remote signer returned a different account pubkey".to_string());
            }
            PrevalidatedTarget::RemoteSigner {
                clean_bunker_uri,
                app_keys,
                nostr_connect: Box::new(nostr_connect),
                public_key,
            }
        }
        RosterLoginMethod::PrivateKey => {
            let ncryptsec = crate::platform::secure_storage::get_secret(
                &account_roster::account_ncryptsec_key(&account.pubkey_hex),
            )
            .ok_or_else(|| {
                "No encrypted key stored for this account; please sign in with your nsec or Google backup".to_string()
            })?;
            if !crate::utils::nip49::is_ncryptsec(&ncryptsec) {
                return Err(
                    "Stored encrypted key for this account is malformed; please sign in again"
                        .to_string(),
                );
            }
            // Leave the current account signed in while prompting for the target
            // account's NIP-49 password; `restore_with_password` will atomically
            // tear down Account A and activate Account B once decryption succeeds.
            *PASSWORD_PROMPT.write() = PasswordPromptState {
                required: true,
                ncryptsec: Some(ncryptsec),
                expected_pubkey: Some(account.pubkey_hex.clone()),
                pending_switch_label: Some(label),
                is_account_switch: true,
                error: None,
                loading: false,
            };
            return Ok(());
        }
        RosterLoginMethod::AndroidSigner => {
            #[cfg(feature = "mobile_platform")]
            {
                if !crate::platform::Nip55Signer::is_signer_installed() {
                    return Err("No Android NIP-55 signer app is installed".to_string());
                }
                if let Some(ref pkg) = account.signer_package {
                    let pkg_owned = pkg.clone();
                    let resolved = tokio::task::spawn_blocking(move || {
                        crate::platform::Nip55Signer::request_public_key(&pkg_owned)
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(resolved_pk) = resolved
                        && !resolved_pk.to_hex().eq_ignore_ascii_case(&account.pubkey_hex)
                    {
                        return Err(format!(
                            "Android signer is active for a different account ({}); switch accounts in your signer app first",
                            crate::utils::format::truncate_pubkey(&resolved_pk.to_hex()),
                        ));
                    }
                }
                PrevalidatedTarget::AndroidSigner {
                    package: account.signer_package.clone(),
                }
            }
            #[cfg(not(feature = "mobile_platform"))]
            {
                return Err("Android NIP-55 signer is only available on Android".to_string());
            }
        }
    };

    if !session_current(pre_gen) {
        clear_nip46_auth_url();
        return Err("Session changed during account switch".to_string());
    }

    logout().await?;

    match prevalidated {
        PrevalidatedTarget::ReadOnly => {
            login_with_npub(&npub).await?;
            notices::push_notice(UserNotice::AccountSwitched { label });
        }
        #[cfg(target_family = "wasm")]
        PrevalidatedTarget::BrowserExtension => {
            login_with_browser_extension().await?;
            notices::push_notice(UserNotice::AccountSwitched { label });
        }
        PrevalidatedTarget::RemoteSigner {
            clean_bunker_uri,
            app_keys,
            nostr_connect,
            public_key,
        } => {
            let switch_gen = session_generation();
            ensure_desktop_fallback_vault_unlocked(switch_gen).await?;
            crate::platform::secure_storage::set_secret_async(
                STORAGE_KEY_APP_KEYS,
                &app_keys,
            )
            .await
            .map_err(|e| format!("Failed to store app keys in secure storage: {e}"))?;
            if !session_current(switch_gen) {
                return Err("Session changed during remote signer switch".to_string());
            }
            let _ = crate::platform::storage::set(STORAGE_KEY_BUNKER_URI, &clean_bunker_uri);
            let _ = crate::platform::storage::set(STORAGE_KEY_METHOD, "remote_signer");
            let _ = crate::platform::storage::set(STORAGE_KEY_NPUB, &public_key.to_hex());
            set_bunker_reconnect_error(None);
            clear_nip46_auth_url();
            let signer_type = SignerType::NostrConnect(Arc::new(*nostr_connect));
            set_signer_with_pubkey(signer_type.clone(), public_key).await?;
            if !session_current(switch_gen) {
                return Err("Session changed during remote signer switch".to_string());
            }
            nostr_client::set_signer(signer_type).await?;
            if !session_current(switch_gen) {
                return Err("Session changed during remote signer switch".to_string());
            }
            write_auth_state(AuthState {
                pubkey: Some(public_key.to_hex()),
                is_authenticated: true,
                login_method: Some(LoginMethod::RemoteSigner),
            });
            run_post_login_init();
            notices::push_notice(UserNotice::AccountSwitched { label });
        }
        #[cfg(feature = "mobile_platform")]
        PrevalidatedTarget::AndroidSigner { package } => {
            if let Some(pkg) = package {
                let _ = crate::platform::storage::set(STORAGE_KEY_SIGNER_PACKAGE, &pkg);
                login_with_android_signer(&account.pubkey_hex, Some(&pkg)).await?;
            } else {
                match login_with_android_signer_auto().await? {
                    AndroidSignerAutoResult::LoggedIn(_) => {}
                    AndroidSignerAutoResult::Error(e) => return Err(e),
                }
            }
            notices::push_notice(UserNotice::AccountSwitched { label });
        }
    }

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
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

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
