//! Encrypted Web Vault unlock modal & optional Passphrase / PIN Lock settings card.
//!
//! On Web WASM, `secure_storage` encrypts credentials (`nostr_app_keys`, `nwc_uri`,
//! recovery mnemonics, AI API keys) and MLS group state inside IndexedDB using a
//! non-extractable WebCrypto AES-GCM-256 `CryptoKey`.
//!
//! By default this works transparently via an automatic non-extractable device key.
//! Users who want an extra layer of browser-profile protection can optionally enable
//! a passphrase or PIN in Settings, which derives the AES-GCM-256 key via
//! PBKDF2-HMAC-SHA256 and deletes the unguarded device key from IndexedDB.

use crate::components::icons::{EyeIcon, EyeOffIcon, LockIcon};
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::platform::secure_storage;
use crate::stores::{auth_store, nostr_client, nwc_store};
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// True when the user enabled optional passphrase/PIN protection on the Web
/// vault and the vault is currently locked.
pub static WEB_VAULT_LOCKED: GlobalSignal<bool> = Signal::global(|| false);

/// True when optional passphrase/PIN protection is currently enabled on the
/// Web vault.
pub static WEB_VAULT_PASSPHRASE_ENABLED: GlobalSignal<bool> = Signal::global(|| false);

static BOOT_RESTORE_DEFERRED: AtomicBool = AtomicBool::new(false);

/// Record that startup session restoration was deferred because the Web vault
/// booted in the locked state.
pub fn mark_boot_restore_deferred() {
    BOOT_RESTORE_DEFERRED.store(true, Ordering::SeqCst);
}

/// Wait until `nostr_client::initialize_client()` has finished so an early
/// vault unlock/reset during startup never runs `restore_session_async()`
/// before the SDK client exists.
async fn wait_for_client_initialized() {
    let deadline = crate::platform::timestamp::now_millis().saturating_add(15_000);
    loop {
        if *nostr_client::CLIENT_INITIALIZED.peek() {
            return;
        }
        let now = crate::platform::timestamp::now_millis();
        if now >= deadline {
            return;
        }
        let notified = nostr_client::readiness_notify().notified();
        if *nostr_client::CLIENT_INITIALIZED.peek() {
            return;
        }
        let remaining_ms = (deadline - now).min(250);
        let sleep = crate::platform::timer::sleep_ms(remaining_ms as u32);
        futures::pin_mut!(notified);
        futures::pin_mut!(sleep);
        futures::future::select(notified, sleep).await;
    }
}

/// Synchronize reactive UI signals from the platform Web vault runtime.
pub fn refresh_web_vault_signals() {
    let info = secure_storage::web_vault_info();
    *WEB_VAULT_LOCKED.write() = info.locked;
    *WEB_VAULT_PASSPHRASE_ENABLED.write() = info.passphrase_enabled;
}

/// Modal shown when the optional Web vault passphrase/PIN lock is active and locked.
#[component]
pub fn WebVaultUnlockModal() -> Element {
    if !*WEB_VAULT_LOCKED.read() {
        return rsx! {};
    }
    rsx! {
        WebVaultUnlockModalInner {}
    }
}

#[component]
fn WebVaultUnlockModalInner() -> Element {
    let vault_info = secure_storage::web_vault_info();
    let needs_migration = vault_info.needs_migration;
    let is_desktop_fallback = vault_info.is_desktop_fallback;
    let mut passphrase = use_signal(ZeroizeString::default);
    let mut confirm_passphrase = use_signal(ZeroizeString::default);
    let mut show_secret = use_signal(|| false);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut confirm_reset = use_signal(|| false);
    let open = use_signal(|| true);

    let can_submit = if needs_migration {
        passphrase.read().len() >= 4
            && passphrase.read().as_ref() == confirm_passphrase.read().as_ref()
            && !*loading.read()
    } else {
        !passphrase.read().is_empty() && !*loading.read()
    };

    let mut do_unlock = move || {
        if *loading.read() || passphrase.read().is_empty() {
            return;
        }
        let secret: ZeroizeString = passphrase.read().clone();
        if needs_migration {
            if secret.len() < 4 {
                error.set(Some(
                    "Please enter a passphrase of at least 4 characters.".to_string(),
                ));
                return;
            }
            if secret.as_ref() != confirm_passphrase.read().as_ref() {
                error.set(Some("Passphrase entries do not match.".to_string()));
                return;
            }
        }
        loading.set(true);
        error.set(None);
        spawn(async move {
            let res = if needs_migration {
                secure_storage::enable_web_vault_passphrase(&secret).await
            } else {
                secure_storage::unlock_web_vault_with_passphrase(&secret).await
            };
            drop(secret);
            match res {
                Ok(()) => {
                    passphrase.set(ZeroizeString::default());
                    confirm_passphrase.set(ZeroizeString::default());
                    loading.set(false);
                    // Detach post-unlock restoration BEFORE calling `refresh_web_vault_signals()`,
                    // because clearing `WEB_VAULT_LOCKED` immediately unmounts this modal and
                    // cancels component-scoped `spawn` tasks (which would strand `AUTH_RESTORING`).
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "web_vault_post_unlock_restore",
                        async move {
                            #[cfg(feature = "mostro")]
                            if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
                                port.on_vault_unlock();
                            } else {
                                crate::routes::mostro_split::maybe_activate_mostro_from_local_state();
                            }
                            if BOOT_RESTORE_DEFERRED.swap(false, Ordering::SeqCst) {
                                wait_for_client_initialized().await;
                                auth_store::restore_session_async().await;
                                *crate::stores::user_prefs::AUTH_RESTORING.write() = false;
                                nostr_client::notify_readiness_gates();
                                if auth_store::is_authenticated()
                                    && *nostr_client::HAS_SIGNER.peek()
                                    && !auth_store::PASSWORD_PROMPT.peek().required
                                    && !nwc_store::is_connected_or_connecting()
                                {
                                    nwc_store::restore_connection().await;
                                }
                            }
                        },
                    );
                    refresh_web_vault_signals();
                }
                Err(e) => {
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    };

    let do_reset = move |_| {
        if *loading.read() {
            return;
        }
        loading.set(true);
        error.set(None);
        spawn(async move {
            match secure_storage::reset_locked_web_vault().await {
                Ok(()) => {
                    passphrase.set(ZeroizeString::default());
                    loading.set(false);
                    // Detach post-reset restoration/logout so unmounting this modal never
                    // cancels `restore_session_async()` or `auth_store::logout()`.
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "web_vault_post_reset_restore",
                        async move {
                            if BOOT_RESTORE_DEFERRED.swap(false, Ordering::SeqCst) {
                                wait_for_client_initialized().await;
                                auth_store::restore_session_async().await;
                                *crate::stores::user_prefs::AUTH_RESTORING.write() = false;
                                nostr_client::notify_readiness_gates();
                            } else if auth_store::is_authenticated() {
                                let _ = auth_store::logout().await;
                            }
                        },
                    );
                    refresh_web_vault_signals();
                }
                Err(e) => {
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    };

    let handle_key_press = move |evt: KeyboardEvent| {
        if evt.key() == Key::Enter && can_submit {
            do_unlock();
        }
    };

    rsx! {
        Modal {
            open,
            on_close: None,
            class: "relative w-full max-w-md p-6".to_string(),
            DialogTitle { class: "flex items-center gap-2 text-lg font-bold text-foreground",
                LockIcon { class: "w-5 h-5 text-blue-500".to_string() }
                if needs_migration {
                    "Encrypt Local Fallback Vault"
                } else if is_desktop_fallback {
                    "Unlock Local Encrypted Vault"
                } else {
                    "Unlock Local Browser Vault"
                }
            }
            DialogDescription { class: "text-muted-foreground text-sm mt-2",
                if needs_migration {
                    "No OS keyring service is available on this system. Set a passphrase to encrypt your local secrets (wallet, bunker, AI, and MLS keys) at rest."
                } else if is_desktop_fallback {
                    "Enter your vault passphrase to unlock your locally encrypted desktop secrets (wallet, bunker, AI, and MLS group keys)."
                } else {
                    "Enter your passphrase or PIN to unlock your encrypted browser vault (saved wallet, bunker, AI, and MLS group keys)."
                }
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "mt-4 p-3 bg-destructive/10 border border-destructive/25 rounded-xl",
                    p { class: "text-sm text-destructive", "{err}" }
                }
            }
            div { class: "mt-5 space-y-4",
                div {
                    label { class: "block text-sm font-medium text-foreground mb-1", "Passphrase or PIN" }
                    div { class: "relative",
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground pr-12 focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: if *show_secret.read() { "text" } else { "password" },
                            placeholder: "Enter vault passphrase or PIN",
                            value: "{passphrase}",
                            oninput: move |evt| passphrase.set(ZeroizeString(evt.value())),
                            onkeypress: handle_key_press,
                            disabled: *loading.read(),
                            autofocus: true,
                        }
                        button {
                            class: "absolute right-3 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground transition-colors cursor-pointer",
                            r#type: "button",
                            aria_label: if *show_secret.read() { "Hide passphrase" } else { "Show passphrase" },
                            onclick: move |_| {
                                let next = !*show_secret.read();
                                show_secret.set(next);
                            },
                            if *show_secret.read() {
                                EyeOffIcon { class: "w-4 h-4".to_string() }
                            } else {
                                EyeIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
                if needs_migration {
                    div {
                        label { class: "block text-sm font-medium text-foreground mb-1", "Confirm Passphrase" }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: if *show_secret.read() { "text" } else { "password" },
                            placeholder: "Re-enter passphrase",
                            value: "{confirm_passphrase}",
                            oninput: move |evt| confirm_passphrase.set(ZeroizeString(evt.value())),
                            onkeypress: handle_key_press,
                            disabled: *loading.read(),
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "w-full px-4 py-2.5 bg-primary text-primary-foreground rounded-full font-medium hover:bg-primary/90 transition disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer",
                    disabled: !can_submit,
                    onclick: move |_| do_unlock(),
                    if *loading.read() {
                        if needs_migration { "Encrypting..." } else { "Unlocking..." }
                    } else if needs_migration {
                        "Encrypt & Unlock Vault"
                    } else {
                        "Unlock Vault"
                    }
                }
            }
            div { class: "mt-5 pt-4 border-t border-border",
                if !*confirm_reset.read() {
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-destructive underline cursor-pointer",
                        disabled: *loading.read(),
                        onclick: move |_| confirm_reset.set(true),
                        "Forgot passphrase or PIN? Reset local browser vault"
                    }
                } else {
                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2",
                        p { class: "text-xs text-amber-700 dark:text-amber-300",
                            "Resetting clears locally cached browser vault secrets (NWC URI, bunker app keys, local MLS cache) on this browser only. Your Nostr keys/backups elsewhere are unaffected."
                        }
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                                disabled: *loading.read(),
                                onclick: move |_| confirm_reset.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                disabled: *loading.read(),
                                onclick: do_reset,
                                "Confirm Reset"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VaultActionMode {
    None,
    Enable,
    Change,
    Disable,
}

/// Optional Web vault passphrase/PIN lock card rendered in Settings on Web builds.
#[component]
pub fn WebVaultSettingsCard() -> Element {
    let info = secure_storage::web_vault_info();
    let passphrase_enabled = *WEB_VAULT_PASSPHRASE_ENABLED.read() || info.passphrase_enabled;
    if !info.supported {
        return rsx! {};
    }
    rsx! {
        WebVaultSettingsCardInner { passphrase_enabled }
    }
}

#[component]
fn WebVaultSettingsCardInner(passphrase_enabled: bool) -> Element {
    let mut action_mode = use_signal(|| VaultActionMode::None);
    let mut current_secret = use_signal(ZeroizeString::default);
    let mut new_secret = use_signal(ZeroizeString::default);
    let mut confirm_secret = use_signal(ZeroizeString::default);
    let mut busy = use_signal(|| false);
    let mut status_msg = use_signal(|| None::<(bool, String)>);

    let mut clear_inputs = move || {
        current_secret.set(ZeroizeString::default());
        new_secret.set(ZeroizeString::default());
        confirm_secret.set(ZeroizeString::default());
    };

    let on_enable = move |_| {
        let next = new_secret.read().clone();
        let confirm = confirm_secret.read().clone();
        if next.len() < 4 {
            status_msg.set(Some((
                false,
                "Please enter a passphrase or PIN of at least 4 characters.".to_string(),
            )));
            return;
        }
        if next != confirm {
            status_msg.set(Some((false, "Passphrase / PIN entries do not match.".to_string())));
            return;
        }
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res = secure_storage::enable_web_vault_passphrase(&next).await;
            drop(next);
            drop(confirm);
            match res {
                Ok(()) => {
                    clear_inputs();
                    action_mode.set(VaultActionMode::None);
                    refresh_web_vault_signals();
                    status_msg.set(Some((
                        true,
                        "Vault passphrase / PIN lock enabled. You will be prompted to unlock on future visits."
                            .to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let on_change = move |_| {
        let cur = current_secret.read().clone();
        let next = new_secret.read().clone();
        let confirm = confirm_secret.read().clone();
        if next.len() < 4 {
            status_msg.set(Some((
                false,
                "New passphrase or PIN must be at least 4 characters.".to_string(),
            )));
            return;
        }
        if next != confirm {
            status_msg.set(Some((false, "New passphrase / PIN entries do not match.".to_string())));
            return;
        }
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res = secure_storage::change_web_vault_passphrase(&cur, &next).await;
            drop(cur);
            drop(next);
            drop(confirm);
            match res {
                Ok(()) => {
                    clear_inputs();
                    action_mode.set(VaultActionMode::None);
                    refresh_web_vault_signals();
                    status_msg.set(Some((
                        true,
                        "Vault passphrase / PIN updated and re-encrypted.".to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let on_disable = move |_| {
        let cur = current_secret.read().clone();
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res = secure_storage::disable_web_vault_passphrase(&cur).await;
            drop(cur);
            match res {
                Ok(()) => {
                    clear_inputs();
                    action_mode.set(VaultActionMode::None);
                    refresh_web_vault_signals();
                    status_msg.set(Some((
                        true,
                        "Passphrase / PIN lock disabled. Vault now uses automatic non-extractable device encryption."
                            .to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let on_lock_now = move |_| {
        if *busy.read() {
            return;
        }
        busy.set(true);
        status_msg.set(None);
        // Run via `spawn_forever_catch_unwind` so navigating away or unmounting
        // the settings panel cannot cancel teardown/locking mid-await (`D5`).
        crate::platform::spawn::spawn_forever_catch_unwind("web_vault_lock_now", async move {
            // Verify vault is lockable and flush pending writes BEFORE tearing down
            // the active session so a flush error leaves the user intact and surfaces cleanly.
            if !secure_storage::web_vault_info().passphrase_enabled {
                if let Ok(mut s) = status_msg.try_write() {
                    *s = Some((false, "Enable passphrase/PIN lock first".to_string()));
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
                return;
            }
            if let Err(e) = secure_storage::flush_web_vault().await {
                if let Ok(mut s) = status_msg.try_write() {
                    *s = Some((
                        false,
                        format!("Refusing to lock vault because flushing secrets failed: {e}"),
                    ));
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
                return;
            }

            // Tear down live in-memory session state BEFORE locking the vault so
            // no background task can access secrets or write back during/after lock.
            crate::stores::user_prefs::sidecar::stop_subscriptions().await;
            let _ = nostr_client::set_read_only().await;
            nwc_store::disconnect_nwc_async(true).await;
            #[cfg(feature = "spark")]
            crate::stores::spark::disconnect_wallet().await;
            #[cfg(feature = "mostro")]
            if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
                port.unregister_monitors().await;
            }
            auth_store::clear_auth();
            crate::stores::account_reset::reset_in_memory_account_state();
            crate::stores::signer::clear_signer();

            match secure_storage::lock_web_vault_now_async().await {
                Ok(()) => {
                    mark_boot_restore_deferred();
                    refresh_web_vault_signals();
                }
                Err(e) => {
                    if let Ok(mut s) = status_msg.try_write() {
                        *s = Some((false, e));
                    }
                }
            }
            if let Ok(mut b) = busy.try_write() {
                *b = false;
            }
        });
    };

    rsx! {
        div { class: "bg-card border border-border rounded-2xl shadow-xs p-5",
            div { class: "flex items-center justify-between mb-3 gap-2 flex-wrap",
                h3 { class: "text-base font-semibold text-foreground flex items-center gap-2",
                    LockIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    "Browser Vault Encryption"
                }
                span { class: "text-xs px-2.5 py-0.5 rounded-full bg-emerald-500/12 border border-emerald-500/20 text-emerald-700 dark:text-emerald-300 font-medium",
                    if passphrase_enabled { "Passphrase / PIN Lock Active" } else { "WebCrypto Device Key Active" }
                }
            }
            p { class: "text-sm text-muted-foreground mb-4",
                "Local secrets (bunker transport keys, NWC wallet URI, AI API keys, recovery phrases, and encrypted MLS group state) are encrypted in IndexedDB using a non-extractable WebCrypto AES-GCM key. Optionally add a passphrase or PIN to require unlocking when this browser starts."
            }
            if let Some((ok, msg)) = status_msg.read().as_ref() {
                div {
                    class: if *ok {
                        "mb-4 p-3 rounded-xl text-sm bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25"
                    } else {
                        "mb-4 p-3 rounded-xl text-sm bg-destructive/10 text-destructive border border-destructive/25"
                    },
                    "{msg}"
                }
            }
            if *action_mode.read() == VaultActionMode::None {
                div { class: "flex flex-wrap gap-2",
                    if !passphrase_enabled {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-xl text-sm font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                action_mode.set(VaultActionMode::Enable);
                            },
                            "Enable Optional Passphrase / PIN Lock"
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-amber-700 hover:bg-amber-800 text-white rounded-xl text-sm font-semibold transition cursor-pointer",
                            onclick: on_lock_now,
                            "Lock Vault Now"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-muted hover:bg-accent text-foreground border border-border rounded-xl text-sm font-medium transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                action_mode.set(VaultActionMode::Change);
                            },
                            "Change Passphrase / PIN"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 border border-destructive/30 text-destructive hover:bg-destructive/10 rounded-xl text-sm font-medium transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                action_mode.set(VaultActionMode::Disable);
                            },
                            "Remove Passphrase / PIN Lock"
                        }
                    }
                }
            } else {
                div { class: "space-y-3 p-4 rounded-xl bg-muted/40 border border-border",
                    if matches!(*action_mode.read(), VaultActionMode::Change | VaultActionMode::Disable) {
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "Current Passphrase or PIN"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                                r#type: "password",
                                placeholder: "Enter current passphrase or PIN",
                                value: "{current_secret}",
                                oninput: move |evt| current_secret.set(ZeroizeString(evt.value())),
                                disabled: *busy.read(),
                            }
                        }
                    }
                    if matches!(*action_mode.read(), VaultActionMode::Enable | VaultActionMode::Change) {
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "New Passphrase or PIN (min 4 characters)"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                                r#type: "password",
                                placeholder: "Enter passphrase or PIN",
                                value: "{new_secret}",
                                oninput: move |evt| new_secret.set(ZeroizeString(evt.value())),
                                disabled: *busy.read(),
                            }
                        }
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "Confirm Passphrase or PIN"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                                r#type: "password",
                                placeholder: "Re-enter passphrase or PIN",
                                value: "{confirm_secret}",
                                oninput: move |evt| confirm_secret.set(ZeroizeString(evt.value())),
                                disabled: *busy.read(),
                            }
                        }
                    }
                    div { class: "flex gap-2 pt-1",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm rounded-lg border border-border hover:bg-accent text-foreground transition cursor-pointer",
                            disabled: *busy.read(),
                            onclick: move |_| {
                                clear_inputs();
                                action_mode.set(VaultActionMode::None);
                            },
                            "Cancel"
                        }
                        match *action_mode.read() {
                            VaultActionMode::Enable => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-sm rounded-lg bg-blue-500 hover:bg-blue-600 text-white font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: *busy.read(),
                                    onclick: on_enable,
                                    if *busy.read() { "Encrypting..." } else { "Save Passphrase / PIN" }
                                }
                            },
                            VaultActionMode::Change => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-sm rounded-lg bg-blue-500 hover:bg-blue-600 text-white font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: *busy.read(),
                                    onclick: on_change,
                                    if *busy.read() { "Re-encrypting..." } else { "Update Passphrase / PIN" }
                                }
                            },
                            VaultActionMode::Disable => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-sm rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: *busy.read(),
                                    onclick: on_disable,
                                    if *busy.read() { "Updating..." } else { "Disable Lock" }
                                }
                            },
                            VaultActionMode::None => rsx! {},
                        }
                    }
                }
            }
        }
    }
}
