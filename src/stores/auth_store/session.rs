#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::signer::{set_signer_with_pubkey, SignerType};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
use nostr::nips::nip06::FromMnemonic;
#[cfg(target_family = "wasm")]
use nostr_browser_signer::BrowserSigner;
use nostr::nips::nip19::ToBech32;
use nostr_connect::client::NostrConnect;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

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
pub(super) fn prompt_for_password(ncryptsec: String) {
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
                use crate::platform::secure_storage::SecretLookup;
                let bunker_uri = crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI);
                let app_keys_lookup =
                    crate::platform::secure_storage::lookup_or_migrate(STORAGE_KEY_APP_KEYS);
                match (bunker_uri, app_keys_lookup) {
                    (Ok(bunker_uri), SecretLookup::Found(app_keys_str)) => {
                        match restore_nostr_connect(&bunker_uri, &app_keys_str).await {
                            Ok((nostr_connect, public_key)) => {
                                set_bunker_reconnect_error(None);
                                let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
                                match set_signer_with_pubkey(signer_type.clone(), public_key).await
                                {
                                    Ok(_) => match nostr_client::set_signer(signer_type).await {
                                        Ok(_) => {
                                            run_post_login_init();
                                            log::info!("Successfully restored remote signer session");
                                        }
                                        Err(e) => {
                                            log::error!(
                                                "Failed to set remote signer on client: {}",
                                                e
                                            );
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
pub(super) fn supersede_session() {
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


/// Stop live session subscriptions and flush pending preference blobs within a
/// bounded timeout while the outgoing session is still current (and its signer
/// is still attached), then discard any stragglers and advance `SESSION_GENERATION`.
pub(super) async fn stop_and_flush_session_before_supersede() {
    crate::stores::notifications::stop_realtime_subscription().await;
    crate::stores::relay::stop_relay_list_subscription().await;
    // Live cross-device sync for the unified preference blobs: stop before
    // the flush so a remote blob cannot land mid-flush, and before the
    // client is rebuilt without a signer. Idempotent.
    crate::stores::user_prefs::sidecar::stop_subscriptions().await;
    // Flush pending unified preference blobs BEFORE superseding the session
    // so `save::publish`'s session_current check allows the final flush to
    // succeed while the outgoing signer is still attached. Bound to 5s so an
    // unreachable NIP-46 bunker can never hang logout/account switch.
    if crate::platform::future::with_timeout_ms(
        crate::stores::user_prefs::sidecar::flush_all(),
        5_000,
    )
    .await
    .is_err()
    {
        log::warn!("Timed out flushing user_prefs before session teardown (5s)");
        crate::stores::user_prefs::save::reset_in_flight();
    }
    // Drop anything that slipped in behind the flush so it can never be
    // published under the next account's key.
    crate::stores::user_prefs::save::discard_pending();
    // Invalidate any in-flight post-login pipeline or background tasks.
    supersede_session();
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
    #[cfg(feature = "ai_chat")]
    {
        let ai_chat_account_key = crate::stores::ai_chat_store::current_account_key();
        crate::stores::ai_chat_store::clear_chat_state(&ai_chat_account_key)
            .await
            .map_err(|e| format!("Failed to clear AI chat history during logout: {}", e))?;
    }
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
    crate::stores::nwc_store::disconnect_nwc_async(false).await;
    // The background trade/dispute monitor subscriptions must not outlive
    // their owner (S8), and they must be gone before the account-state
    // registry clears the Mostro stores below: a monitor callback still
    // queued could otherwise repopulate them for the signed-out state.
    // It is the one Mostro step that cannot live in the synchronous
    // registry, because it awaits.
    #[cfg(feature = "mostro")]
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
    // Zeroize and drop the desktop in-memory secure vault cache on logout so
    // secrets do not linger in RAM after sign-out.
    crate::platform::secure_storage::clear_memory_cache();
    // The registry's awaiting resets (the AI-provider credentials'
    // IndexedDB delete on web, and the search-relay cache).
    crate::stores::account_reset::reset_all_account_state_async().await;
    Ok(())
}
/// Clear authentication state
pub(crate) fn clear_auth() {
    write_auth_state(AuthState::default());
    *KEYS.write() = None;
    #[cfg(feature = "ai_chat")]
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
    let label = crate::stores::profiles::get_profile(&account.pubkey_hex)
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .or_else(|| account.display_name.clone())
        .unwrap_or_else(|| crate::utils::format::format_npub_short(&account.pubkey_hex));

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
                let _ = crate::platform::secure_storage::set_secret_async(STORAGE_KEY_APP_KEYS, &app_keys).await;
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
