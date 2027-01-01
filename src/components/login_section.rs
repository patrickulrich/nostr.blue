//! Unified Nostr Sign-In & Account Creation Card
//!
//! Shared across `/welcome` (Step 1 of guided onboarding) and `LoginModal`
//! (in-place sign-in prompts on `/dms`, `/music`, `/podcast`, etc.).
//!
//! Enforces unified App-Wide Terms acceptance before any sign-in or signup
//! method and supports:
//! - Android Signer (NIP-55 / Amber) on `mobile_platform`
//! - Browser Extension (NIP-07) on `web`
//! - Remote Signer (NIP-46 `bunker://` URI and `nostrconnect://` QR pairing)
//! - Sign in with Google (encrypted Google Drive key backup/restore) on `wasm` / `mobile_platform`
//! - Create New Account (password-encrypted local keypair)
//! - Private Key (`nsec`, NIP-49 password-encrypted) & Read-Only (`npub`)
//! - Pre-connect Tor / SOCKS5 proxy toggle on `native` builds

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{CopyButton, Modal, QrCodeSvg};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::{auth_store, onboarding};
use crate::utils::nip49;
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

/// Outcome reported by [`AuthSignInCard`] once a sign-in or signup finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthCompleted {
    /// `true` when a brand-new Nostr identity was just generated (skipping
    /// remote returning-user discovery on `/welcome`).
    pub is_new_signup: bool,
    /// `true` when the user entered read-only `npub` mode (no signer).
    pub is_read_only: bool,
}

#[cfg(feature = "mobile_platform")]
#[derive(Clone, PartialEq, Debug)]
enum Nip55State {
    Idle,
    Checking,
    Error(String),
}

#[component]
pub fn HelpModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Xl,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(on_close),
            div { class: "sticky top-0 bg-card border-b border-border px-6 py-4 flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold text-foreground",
                    "About Nostr Sign-In Methods"
                }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground text-2xl",
                    onclick: move |_| on_close.call(()),
                    "×"
                }
            }
            div { class: "px-6 py-4 space-y-6",
                div {
                    h4 { class: "font-semibold text-foreground mb-2",
                        "What is Nostr?"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Nostr is a decentralized social protocol where you own your identity and data. Instead of relying on a company, your identity is based on cryptographic keys that only you control."
                    }
                }
                div {
                    h4 { class: "font-semibold text-foreground mb-2 flex items-center gap-2",
                        "🔌 Browser Extension (NIP-07)"
                        span { class: "px-2 py-0.5 text-xs bg-primary text-primary-foreground rounded-full",
                            "RECOMMENDED"
                        }
                    }
                    p { class: "text-sm text-muted-foreground mb-2",
                        "Browser extensions like Alby, nos2x, and Flamingo store your keys securely and sign events on your behalf. Your private key never leaves the extension."
                    }
                    ul { class: "text-sm text-muted-foreground list-disc list-inside space-y-1",
                        li { "Keys stored securely in the extension" }
                        li { "Websites can't access your private key" }
                        li { "Works across all Nostr apps" }
                        li { "You control which actions to approve" }
                    }
                }
                div {
                    h4 { class: "font-semibold text-foreground mb-2 flex items-center gap-2",
                        "🔐 Remote Signer (NIP-46)"
                        span { class: "px-2 py-0.5 text-xs bg-primary text-primary-foreground rounded-full",
                            "RECOMMENDED"
                        }
                    }
                    p { class: "text-sm text-muted-foreground mb-2",
                        "Remote signers let you keep your keys on a separate device (like your phone with Amber) or a dedicated service (like nsecBunker). Paste a bunker:// URI or scan a nostrconnect:// QR code."
                    }
                    ul { class: "text-sm text-muted-foreground list-disc list-inside space-y-1",
                        li { "Keys stay on your signing device" }
                        li { "Approve each action on your phone" }
                        li { "Compatible signers: Amber (Android), nsecBunker" }
                        li { "Most secure for untrusted devices" }
                    }
                }
                div {
                    h4 { class: "font-semibold text-foreground mb-2 flex items-center gap-2",
                        "☁️ Google Drive Encrypted Backup"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Encrypts your Nostr key locally with a passphrase before uploading to your own Google Drive app folder so you can restore it across devices."
                    }
                }
                div {
                    h4 { class: "font-semibold text-foreground mb-2 flex items-center gap-2",
                        "🔑 Private Key (nsec)"
                        span { class: "px-2 py-0.5 text-xs bg-accent text-accent-foreground rounded-full",
                            "USE WITH CAUTION"
                        }
                    }
                    p { class: "text-sm text-muted-foreground mb-2",
                        "Entering your private key (nsec) directly encrypts it with your password (NIP-49) and stores it on this device."
                    }
                    ul { class: "text-sm text-muted-foreground list-disc list-inside space-y-1",
                        li { "⚠️ Only use on devices you fully trust" }
                        li { "⚠️ Never share your nsec with anyone" }
                        li { "⚠️ Back up your keys offline before clearing site/app data" }
                    }
                }
                div {
                    h4 { class: "font-semibold text-foreground mb-2",
                        "👁️ Public Key (npub) - Read Only"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Using just your public key (npub) lets you browse your feed and view content, but you cannot post, react, or send messages."
                    }
                }
            }
            div { class: "sticky bottom-0 bg-muted border-t border-border px-6 py-4",
                button {
                    r#type: "button",
                    class: "w-full px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg font-medium transition",
                    onclick: move |_| on_close.call(()),
                    "Got it!"
                }
            }
        }
    }
}

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
#[component]
fn GoogleSignInCard(
    terms_checked: ReadSignal<bool>,
    on_terms_required: EventHandler<()>,
) -> Element {
    use crate::services::cloud_backup::GoogleBackupState;
    use crate::stores::auth_store::GOOGLE_BACKUP_STATE;

    let mut import_nsec = use_signal(|| ZeroizeString(String::new()));
    let mut backup_passphrase = use_signal(|| ZeroizeString(String::new()));
    let mut recovery_ack = use_signal(|| false);
    let mut legacy_restore_ack = use_signal(|| false);
    let mut nsec_revealed = use_signal(|| false);
    let mut save_error = use_signal(|| Option::<String>::None);
    let reveal_guard = crate::hooks::use_stale_guard();
    let state = GOOGLE_BACKUP_STATE.read().clone();

    // Clear stale or unconfirmed Google Sign-In state on unmount so secrets never
    // linger in memory and reopening the modal always starts clean.
    use_drop(move || {
        if !matches!(
            *GOOGLE_BACKUP_STATE.peek(),
            GoogleBackupState::Idle | GoogleBackupState::Done { .. }
        ) {
            auth_store::reset_google_backup_state();
        }
    });

    let reset = move |_| {
        import_nsec.set(ZeroizeString(String::new()));
        backup_passphrase.set(ZeroizeString(String::new()));
        recovery_ack.set(false);
        legacy_restore_ack.set(false);
        nsec_revealed.set(false);
        save_error.set(None);
        auth_store::reset_google_backup_state();
    };

    rsx! {
        div { class: "p-4 rounded-xl border border-border bg-accent/30 space-y-3",
            match state {
                GoogleBackupState::Idle => rsx! {
                    div { class: "flex items-start gap-3",
                        div { class: "w-7 h-7 rounded-full nb-orb-surface flex items-center justify-center shrink-0 text-primary mt-0.5",
                            crate::components::icons::CloudIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "flex-1 min-w-0",
                            span { class: "text-sm font-semibold text-foreground block",
                                "Sign in with Google"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Back up and restore your encrypted Nostr keys with Google Drive."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        "data-testid": "welcome-google-signin-btn",
                        class: "w-full px-4 py-2.5 bg-card hover:bg-accent text-foreground rounded-xl font-medium text-sm transition shadow-xs border border-border flex items-center justify-center gap-2 cursor-pointer",
                        onclick: move |_| {
                            if !*terms_checked.read() {
                                on_terms_required.call(());
                                return;
                            }
                            spawn(async move {
                                auth_store::start_google_sign_in().await;
                            });
                        },
                        svg {
                            "aria-hidden": "true",
                            class: "w-5 h-5 shrink-0",
                            view_box: "0 0 24 24",
                            path { d: "M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92a5.06 5.06 0 0 1-2.2 3.32v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.1z", fill: "#4285F4" }
                            path { d: "M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23z", fill: "#34A853" }
                            path { d: "M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.07H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.93l2.85-2.22.81-.62z", fill: "#FBBC05" }
                            path { d: "M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.07l3.66 2.84c.87-2.6 3.3-4.53 6.16-4.53z", fill: "#EA4335" }
                        }
                        "Sign in with Google"
                    }
                },

                GoogleBackupState::SigningIn => rsx! {
                    div { class: "flex items-center gap-3",
                        span { class: "inline-block w-5 h-5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                        span { class: "text-sm text-foreground", "Signing in with Google..." }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-foreground transition",
                        onclick: reset,
                        "Cancel"
                    }
                },

                GoogleBackupState::CheckingDrive => rsx! {
                    div { class: "flex items-center gap-3",
                        span { class: "inline-block w-5 h-5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                        span { class: "text-sm text-foreground", "Checking Google Drive for backups..." }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-foreground transition",
                        onclick: reset,
                        "Cancel"
                    }
                },

                GoogleBackupState::Choose { entries, .. } => rsx! {
                    div { class: "flex items-start gap-3",
                        div { class: "text-xl", "☁️" }
                        div { class: "flex-1 min-w-0",
                            span { class: "text-sm font-semibold text-foreground block",
                                "Choose Account"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Found {entries.len()} account(s) in your Google Drive"
                            }
                        }
                    }
                    label { class: "block",
                        span { class: "text-xs text-muted-foreground block mb-1",
                            "Backup passphrase"
                        }
                        input {
                            class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                            r#type: "password",
                            placeholder: "The passphrase this backup was encrypted with",
                            value: backup_passphrase.read().to_string(),
                            oninput: move |evt| backup_passphrase.set(ZeroizeString(evt.value())),
                        }
                    }
                    div { class: "space-y-2",
                        {
                            let items: Vec<(String, String, Option<String>, String)> = entries
                                .into_iter()
                                .map(|e| {
                                    let name = e.display_name.clone().unwrap_or_else(|| {
                                        let n = &e.npub;
                                        if n.chars().count() > 16 {
                                            format!(
                                                "{}...",
                                                n.chars().take(16).collect::<String>()
                                            )
                                        } else {
                                            n.clone()
                                        }
                                    });
                                    (e.file_id.clone(), name, e.picture.clone(), e.npub.clone())
                                })
                                .collect();
                            rsx! {
                                for (file_id, name, pic, npub) in items {
                                    {
                                        let fid = file_id.clone();
                                        let initial = name.chars().next().unwrap_or('?').to_string();
                                        rsx! {
                                            button {
                                                key: "{fid}",
                                                r#type: "button",
                                                class: "w-full flex items-center gap-3 p-3 bg-background hover:bg-accent rounded-lg border border-border transition text-left disabled:opacity-50",
                                                disabled: backup_passphrase.read().chars().count() < 8,
                                                onclick: move |_| {
                                                    let id = fid.clone();
                                                    let passphrase = backup_passphrase.read().to_string();
                                                    backup_passphrase.set(ZeroizeString(String::new()));
                                                    spawn(async move {
                                                        auth_store::restore_google_backup(&id, &passphrase).await;
                                                    });
                                                },
                                                if let Some(url) = &pic {
                                                    img { class: "w-9 h-9 rounded-full object-cover shrink-0", src: "{url}" }
                                                } else {
                                                    div { class: "w-9 h-9 rounded-full bg-muted flex items-center justify-center text-muted-foreground font-medium text-sm shrink-0",
                                                        "{initial}"
                                                    }
                                                }
                                                div { class: "flex-1 min-w-0",
                                                    p { class: "text-sm text-foreground truncate", "{name}" }
                                                    p { class: "text-xs text-muted-foreground truncate", "{npub}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-2 pt-3 border-t border-border",
                        p { class: "text-xs text-muted-foreground",
                            "Your backup is encrypted with this passphrase before it leaves this device. Losing it means losing the backup — there is no reset."
                        }
                        input {
                            class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                            r#type: "password",
                            placeholder: "Backup passphrase (at least 8 characters)",
                            value: backup_passphrase.read().to_string(),
                            oninput: move |evt| backup_passphrase.set(ZeroizeString(evt.value())),
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-sm font-medium transition disabled:opacity-50",
                            disabled: backup_passphrase.read().chars().count() < 8,
                            onclick: move |_| {
                                let passphrase = ZeroizeString(backup_passphrase.peek().to_string());
                                backup_passphrase.set(ZeroizeString(String::new()));
                                spawn(async move {
                                    auth_store::create_key_with_google(&passphrase).await;
                                });
                            },
                            "Create New Account"
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-sm font-medium transition",
                            onclick: move |_| {
                                let st = GOOGLE_BACKUP_STATE.peek().clone();
                                if let GoogleBackupState::Choose { auth, .. } = st {
                                    *GOOGLE_BACKUP_STATE.write() = GoogleBackupState::ImportKey {
                                        auth,
                                        nsec_input: ZeroizeString::default(),
                                        error: None,
                                    };
                                }
                            },
                            "Import Existing Key"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-foreground transition",
                        onclick: reset,
                        "← Back"
                    }
                },

                GoogleBackupState::NoBackup(_) => rsx! {
                    div { class: "flex items-start gap-3",
                        div { class: "text-xl", "☁️" }
                        div { class: "flex-1 min-w-0",
                            span { class: "text-sm font-semibold text-foreground block",
                                "No Backups Found"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "No Nostr keys found in your Google Drive yet."
                            }
                        }
                    }
                    div { class: "space-y-2",
                        input {
                            class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                            r#type: "password",
                            placeholder: "Backup passphrase (at least 8 characters)",
                            value: backup_passphrase.read().to_string(),
                            oninput: move |evt| backup_passphrase.set(ZeroizeString(evt.value())),
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-sm font-medium transition disabled:opacity-50",
                            disabled: backup_passphrase.read().chars().count() < 8,
                            onclick: move |_| {
                                let passphrase = ZeroizeString(backup_passphrase.peek().to_string());
                                backup_passphrase.set(ZeroizeString(String::new()));
                                spawn(async move {
                                    auth_store::create_key_with_google(&passphrase).await;
                                });
                            },
                            "Create New Account"
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-sm font-medium transition",
                            onclick: move |_| {
                                let st = GOOGLE_BACKUP_STATE.peek().clone();
                                if let GoogleBackupState::NoBackup(auth) = st {
                                    *GOOGLE_BACKUP_STATE.write() = GoogleBackupState::ImportKey {
                                        auth,
                                        nsec_input: ZeroizeString::default(),
                                        error: None,
                                    };
                                }
                            },
                            "Import Existing Key"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs text-muted-foreground hover:text-foreground transition",
                        onclick: reset,
                        "← Back"
                    }
                },

                GoogleBackupState::ImportKey { .. } => rsx! {
                    div {
                        span { class: "text-sm font-semibold text-foreground block",
                            "Import Existing Key"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Enter your private key (nsec) to back it up and sign in."
                        }
                    }
                    input {
                        class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                        r#type: "password",
                        placeholder: "nsec1...",
                        value: import_nsec.read().to_string(),
                        oninput: move |evt| import_nsec.set(ZeroizeString(evt.value())),
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Your backup is encrypted with this passphrase before it leaves this device. Losing it means losing the backup — there is no reset."
                    }
                    input {
                        class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground",
                        r#type: "password",
                        placeholder: "Backup passphrase (at least 8 characters)",
                        value: backup_passphrase.read().to_string(),
                        oninput: move |evt| backup_passphrase.set(ZeroizeString(evt.value())),
                    }
                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-sm font-medium transition disabled:opacity-50",
                            disabled: import_nsec.read().is_empty()
                                || backup_passphrase.read().chars().count() < 8,
                            onclick: move |_| {
                                let nsec = import_nsec.read().clone();
                                let passphrase = backup_passphrase.read().to_string();
                                import_nsec.set(ZeroizeString(String::new()));
                                backup_passphrase.set(ZeroizeString(String::new()));
                                spawn(async move {
                                    auth_store::import_key_to_google(&nsec, &passphrase).await;
                                });
                            },
                            "Import & Sign In"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-sm transition",
                            onclick: reset,
                            "Cancel"
                        }
                    }
                },

                GoogleBackupState::ShowRecoveryKey {
                    ncryptsec,
                    nsec_hex,
                    ..
                } => {
                    let ncryptsec_str = ncryptsec.to_string();
                    let ncryptsec_for_save = ncryptsec_str.clone();
                    let nsec_bech32 = nostr::key::SecretKey::from_hex(&nsec_hex)
                        .ok()
                        .and_then(|sk| sk.to_bech32().ok())
                        .map(ZeroizeString);
                    rsx! {
                        div {
                            span { class: "text-sm font-semibold text-foreground block",
                                "Save Your Encrypted Recovery Key (NIP-49)"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "This ncryptsec key is encrypted with your backup passphrase. Save it offline — you can paste it directly into the login form on any Nostr client if you ever lose Google Drive access."
                            }
                        }
                        div { class: "p-3 bg-background border border-border rounded-lg space-y-2",
                            p { class: "text-[11px] font-mono text-foreground break-all select-all",
                                "{ncryptsec_str}"
                            }
                            div { class: "flex flex-wrap gap-2",
                                CopyButton {
                                    value: ncryptsec_str.clone(),
                                    label: Some("Copy ncryptsec".to_string()),
                                    copied_label: Some("Copied!".to_string()),
                                    class: Some("px-3 py-1.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-xs font-medium inline-flex items-center gap-1.5 transition cursor-pointer".to_string()),
                                    copied_class: Some("px-3 py-1.5 bg-primary text-primary-foreground rounded-lg text-xs font-medium inline-flex items-center gap-1.5 transition".to_string()),
                                    icon: true,
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        let content = format!(
                                            "# nostr.blue NIP-49 Encrypted Recovery Key\n# Decrypt with the backup passphrase you chose during signup.\n{}\n",
                                            ncryptsec_for_save
                                        );
                                        match crate::platform::download::save_file(
                                            "nostr-blue-recovery-key.txt",
                                            &content,
                                            "text/plain",
                                        ) {
                                            Ok(()) => save_error.set(None),
                                            Err(e) => save_error.set(Some(e)),
                                        }
                                    },
                                    "Download .txt"
                                }
                            }
                            if let Some(err) = save_error.read().as_ref() {
                                p { class: "text-[11px] text-destructive", "{err}" }
                            }
                        }
                        if let Some(nsec) = nsec_bech32 {
                            div { class: "space-y-1.5",
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground underline transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*nsec_revealed.peek();
                                        nsec_revealed.set(next);
                                        let stamp = reveal_guard.bump();
                                        if next {
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(30_000).await;
                                                if !reveal_guard.is_stale(stamp) {
                                                    nsec_revealed.set(false);
                                                }
                                            });
                                        }
                                    },
                                    if *nsec_revealed.read() {
                                        "Hide raw nsec"
                                    } else {
                                        "Reveal raw nsec (unencrypted)"
                                    }
                                }
                                if *nsec_revealed.read() {
                                    div { class: "p-2.5 bg-destructive/10 border border-destructive/25 rounded-lg space-y-1.5",
                                        p { class: "text-[11px] text-destructive",
                                            "Anyone with this raw nsec has full control of your account. Auto-hides in 30 seconds."
                                        }
                                        p { class: "text-[11px] font-mono text-foreground break-all select-all",
                                            "{nsec}"
                                        }
                                        CopyButton {
                                            value: nsec.to_string(),
                                            label: Some("Copy nsec".to_string()),
                                            copied_label: Some("Copied!".to_string()),
                                            class: Some("px-2.5 py-1 bg-background border border-border hover:bg-accent text-foreground rounded-md text-xs inline-flex items-center gap-1.5 transition cursor-pointer".to_string()),
                                            copied_class: Some("px-2.5 py-1 bg-background border border-border text-foreground rounded-md text-xs inline-flex items-center gap-1.5 transition".to_string()),
                                            icon: true,
                                        }
                                    }
                                }
                            }
                        }
                        label { class: "flex items-center gap-2 cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *recovery_ack.read(),
                                onchange: move |evt| recovery_ack.set(evt.checked()),
                            }
                            span { class: "text-xs text-muted-foreground",
                                "I have saved my recovery key"
                            }
                        }
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "flex-1 px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-sm font-medium transition disabled:opacity-50",
                                onclick: move |_| {
                                    spawn(async move {
                                        auth_store::confirm_key_and_create().await;
                                    });
                                },
                                disabled: !*recovery_ack.read(),
                                "Create Account"
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-sm transition",
                                onclick: reset,
                                "Cancel"
                            }
                        }
                    }
                },

                GoogleBackupState::ConfirmLegacyRestore {
                    derived_npub,
                    had_nwc_uri,
                    ..
                } => rsx! {
                    div { class: "p-3 bg-destructive/10 border border-destructive/30 rounded-lg space-y-2",
                        p { class: "text-xs font-semibold text-destructive",
                            "Unauthenticated Legacy Backup (V1) Detected"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "This backup predates passphrase encryption. Your passphrase was NOT verified against this file, and anyone with access to your Google Drive could have modified it. Only proceed if you recognize this account and immediately re-encrypt it in Settings → Cloud Backup."
                        }
                        div { class: "p-2 bg-background border border-border rounded-md",
                            p { class: "text-[11px] text-muted-foreground", "Derived public key (npub):" }
                            p { class: "text-[11px] font-mono text-foreground break-all", "{derived_npub}" }
                        }
                        if had_nwc_uri {
                            p { class: "text-xs text-destructive",
                                "A wallet connection (NWC) URI was found in this legacy backup and has been stripped — it will NOT be imported automatically."
                            }
                        }
                    }
                    label { class: "flex items-center gap-2 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: *legacy_restore_ack.read(),
                            onchange: move |evt| legacy_restore_ack.set(evt.checked()),
                        }
                        span { class: "text-xs text-muted-foreground",
                            "I understand this legacy backup is not passphrase-protected and want to restore this account"
                        }
                    }
                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2 bg-destructive hover:bg-destructive/90 text-destructive-foreground rounded-lg text-sm font-medium transition disabled:opacity-50",
                            disabled: !*legacy_restore_ack.read(),
                            onclick: move |_| {
                                legacy_restore_ack.set(false);
                                spawn(async move {
                                    auth_store::confirm_legacy_google_restore().await;
                                });
                            },
                            "Restore Legacy Backup"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-accent hover:bg-accent/80 text-accent-foreground rounded-lg text-sm transition",
                            onclick: reset,
                            "Cancel"
                        }
                    }
                },

                GoogleBackupState::Working => rsx! {
                    div { class: "flex items-center gap-3",
                        span { class: "inline-block w-5 h-5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                        span { class: "text-sm text-foreground", "Working..." }
                    }
                },

                GoogleBackupState::Done { is_new_account } => rsx! {
                    div { class: "text-center py-2",
                        div { class: "text-2xl mb-1",
                            if is_new_account { "🎉" } else { "✓" }
                        }
                        p { class: "text-sm text-foreground font-medium",
                            if is_new_account { "Account Created!" } else { "Account Restored!" }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5", "Continuing..." }
                    }
                },

                GoogleBackupState::Error(msg) => rsx! {
                    div { class: "p-3 bg-destructive/10 border border-destructive/30 rounded-lg",
                        p { class: "text-xs text-destructive", "{msg}" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg text-sm font-medium transition",
                        onclick: reset,
                        "Try Again"
                    }
                },
            }
        }
    }
}

/// Unified sign-in and account creation card used by `/welcome` (Step 1) and `LoginModal`.
#[component]
pub fn AuthSignInCard(
    on_authenticated: EventHandler<AuthCompleted>,
    #[props(default = false)] in_modal: bool,
    #[props(default = false)] add_account_mode: bool,
    #[props(default)] on_open_welcome: Option<EventHandler<()>>,
    #[props(default)] on_lock_close: Option<EventHandler<bool>>,
) -> Element {
    let initial_pubkey: Option<String> = use_hook(auth_store::get_pubkey);
    let initial_has_signer: bool = use_hook(|| *crate::stores::nostr_client::HAS_SIGNER.peek());

    let mut terms_checked = use_signal(onboarding::has_accepted_app_terms);
    let mut show_terms_detail = use_signal(|| false);
    let mut show_help_modal = use_signal(|| false);
    let mut auth_tab = use_signal(|| "signin"); // "signin" | "signup" | "advanced"

    // Remote signer (bunker:// & nostrconnect:// QR)
    let mut bunker_input = use_signal(String::new);
    let mut connecting_bunker = use_signal(|| false);
    let mut qr_connect_uri = use_signal(|| Option::<String>::None);
    let mut qr_connect_waiting = use_signal(|| false);
    let qr_connect_guard = use_stale_guard();

    // Local nsec / npub / signup (secret buffers zeroized on replace/drop)
    let mut nsec_input = use_signal(|| ZeroizeString(String::new()));
    let mut nsec_pass = use_signal(|| ZeroizeString(String::new()));
    let mut nsec_pass_confirm = use_signal(|| ZeroizeString(String::new()));
    let mut show_nsec_pass = use_signal(|| false);
    let mut npub_input = use_signal(String::new);
    let mut signup_pass = use_signal(|| ZeroizeString(String::new()));
    let mut signup_pass_confirm = use_signal(|| ZeroizeString(String::new()));
    let mut created_nsec_backup = use_signal(|| Option::<ZeroizeString>::None);
    let mut nsec_backup_confirmed = use_signal(|| false);

    use_drop(move || {
        qr_connect_guard.bump();
        if let Ok(mut s) = nsec_input.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = nsec_pass.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = nsec_pass_confirm.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = signup_pass.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = signup_pass_confirm.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = created_nsec_backup.try_write() {
            *s = None;
        }
    });

    // Prevent accidental modal dismissal while a newly generated recovery key
    // is being shown for backup confirmation.
    use_effect(move || {
        let has_created_backup = created_nsec_backup.read().is_some();
        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
        let has_google_recovery = matches!(
            *auth_store::GOOGLE_BACKUP_STATE.read(),
            crate::services::cloud_backup::GoogleBackupState::ShowRecoveryKey { .. }
        );
        #[cfg(not(any(target_family = "wasm", feature = "mobile_platform")))]
        let has_google_recovery = false;
        if let Some(lock_cb) = on_lock_close {
            lock_cb.call(has_created_backup || has_google_recovery);
        }
    });

    let mut auth_busy = use_signal(|| false);
    let mut auth_error = use_signal(|| Option::<String>::None);

    #[cfg(feature = "mobile_platform")]
    let mut nip55_state = use_signal(|| Nip55State::Idle);

    // Pre-connect native Tor / SOCKS5 proxy toggle
    #[cfg(feature = "native")]
    let mut tor_enabled = use_signal(|| {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .proxy_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    });
    #[cfg(feature = "native")]
    let mut proxy_addr = use_signal(|| {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .proxy_url
            .clone()
            .unwrap_or_else(|| "socks5h://127.0.0.1:9050".to_string())
    });
    #[cfg(feature = "native")]
    let mut proxy_notice = use_signal(|| Option::<String>::None);

    // Advance cleanly when Google Sign-In completes
    #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
    use_effect(move || {
        let state = auth_store::GOOGLE_BACKUP_STATE.read().clone();
        if let crate::services::cloud_backup::GoogleBackupState::Done { is_new_account } = state {
            auth_store::reset_google_backup_state();
            if *terms_checked.peek()
                && let Some(pk) = auth_store::get_pubkey()
            {
                onboarding::accept_app_terms_local(Some(&pk));
            }
            on_authenticated.call(AuthCompleted {
                is_new_signup: is_new_account,
                is_read_only: false,
            });
        }
    });

    let require_terms = move || -> bool {
        if !*terms_checked.read() {
            let mut err_sig = auth_error;
            err_sig.set(Some(
                "Please accept the Terms of Use before signing in or creating an account."
                    .to_string(),
            ));
            false
        } else {
            true
        }
    };

    let finish_authenticated = move |done: AuthCompleted| {
        if *terms_checked.peek()
            && let Some(pk) = auth_store::get_pubkey()
        {
            onboarding::accept_app_terms_local(Some(&pk));
        }
        if add_account_mode
            && let Some(pk) = auth_store::get_pubkey()
        {
            let label = crate::stores::profiles::get_profile(&pk)
                .as_ref()
                .and_then(crate::stores::profiles::display_name_or_name)
                .unwrap_or_else(|| crate::utils::format::format_npub_short(&pk));
            crate::stores::ui::notices::push_notice(
                crate::stores::ui::notices::UserNotice::AccountSwitched { label },
            );
        }
        on_authenticated.call(done);
    };

    #[cfg(feature = "web")]
    let has_extension = auth_store::is_browser_extension_available();

    let card_class = if in_modal {
        "p-5 space-y-5"
    } else {
        "rounded-2xl border border-border bg-card p-5 sm:p-6 shadow-sm space-y-5"
    };

    rsx! {
        div { class: "{card_class}",
            div { class: "flex items-start justify-between gap-3",
                div { class: "space-y-1 min-w-0",
                    h2 { class: "text-lg font-bold text-foreground",
                        if add_account_mode {
                            "Sign in or create another Nostr identity"
                        } else {
                            "Sign in or create your Nostr identity"
                        }
                    }
                    p { class: "text-sm text-muted-foreground",
                        if add_account_mode {
                            "Your active account stays saved in the switcher. Close anytime to cancel without signing out."
                        } else if cfg!(any(feature = "cashu", feature = "mostro")) {
                            "Own your social graph, encrypted DMs, and self-custodial Cashu / P2P keys across Web, Desktop, and Android."
                        } else {
                            "Own your Nostr identity, social graph, encrypted DMs, and relays across Web, Desktop, and Android."
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "shrink-0 px-3 py-1.5 text-xs font-medium bg-accent text-accent-foreground hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| show_help_modal.set(true),
                    "Learn More"
                }
            }

            // Pre-connect Tor / SOCKS5 proxy toggle (native only, full welcome page)
            {
                #[cfg(feature = "native")]
                {
                    if !in_modal {
                        rsx! {
                            div { class: "rounded-xl border border-border bg-accent/30 p-3.5 space-y-2.5",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "min-w-0",
                                        p { class: "text-xs font-semibold text-foreground", "Connect via Tor / SOCKS5 Proxy" }
                                        p { class: "text-[11px] text-muted-foreground",
                                            "Enable before signing in so all relay & HTTP traffic routes through your proxy."
                                        }
                                    }
                                    input {
                                        r#type: "checkbox",
                                        class: "h-4 w-4 rounded border-border shrink-0",
                                        checked: *tor_enabled.read(),
                                        onchange: move |evt| {
                                            let on = evt.checked();
                                            tor_enabled.set(on);
                                            let target = if on {
                                                let v = proxy_addr.read().trim().to_string();
                                                if v.is_empty() {
                                                    Some("socks5h://127.0.0.1:9050".to_string())
                                                } else {
                                                    Some(v)
                                                }
                                            } else {
                                                None
                                            };
                                            spawn(async move {
                                                match crate::stores::ui::settings_store::update_proxy_url(target).await {
                                                    Ok(()) => proxy_notice.set(Some(if on {
                                                        "Proxy active for relay and HTTP connections.".to_string()
                                                    } else {
                                                        "Direct connection restored.".to_string()
                                                    })),
                                                    Err(e) => proxy_notice.set(Some(format!("Proxy error: {e}"))),
                                                }
                                            });
                                        },
                                    }
                                }
                                if *tor_enabled.read() {
                                    div { class: "flex gap-2",
                                        input {
                                            class: "flex-1 min-w-0 px-2.5 py-1.5 text-xs font-mono rounded-lg border border-border bg-background",
                                            placeholder: "socks5h://127.0.0.1:9050",
                                            value: "{proxy_addr}",
                                            oninput: move |evt| proxy_addr.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "shrink-0 px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent",
                                            onclick: move |_| {
                                                let v = proxy_addr.read().trim().to_string();
                                                spawn(async move {
                                                    match crate::stores::ui::settings_store::update_proxy_url(Some(v)).await {
                                                        Ok(()) => proxy_notice.set(Some("Proxy updated.".to_string())),
                                                        Err(e) => proxy_notice.set(Some(format!("Proxy error: {e}"))),
                                                    }
                                                });
                                            },
                                            "Apply"
                                        }
                                    }
                                }
                                if let Some(msg) = proxy_notice.read().as_ref() {
                                    p { class: "text-[11px] text-muted-foreground", "{msg}" }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "native"))]
                {
                    rsx! {}
                }
            }

            // Unified App-Wide Terms acceptance checkbox + expandable summary
            div { class: "rounded-xl border border-border bg-accent/25 p-4 space-y-2",
                label { class: "flex items-start gap-2.5 text-xs text-foreground cursor-pointer",
                    input {
                        r#type: "checkbox",
                        "data-testid": "welcome-terms-checkbox",
                        class: "mt-0.5 h-4 w-4 rounded border-border shrink-0",
                        checked: *terms_checked.read(),
                        onchange: move |evt| {
                            terms_checked.set(evt.checked());
                            if evt.checked() {
                                auth_error.set(None);
                            }
                        },
                    }
                    span {
                        "I agree to the "
                        strong { "nostr.blue Terms of Use" }
                        if cfg!(any(feature = "cashu", feature = "mostro")) {
                            ", decentralized relay moderation policy, and self-custodial disclaimers for Cashu ecash, Lightning zaps, and Mostro P2P."
                        } else {
                            " and decentralized relay moderation policy."
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-3 pl-6 text-[11px]",
                    button {
                        r#type: "button",
                        class: "text-primary hover:underline",
                        onclick: move |_| {
                            let cur = *show_terms_detail.read();
                            show_terms_detail.set(!cur);
                        },
                        if *show_terms_detail.read() { "Hide summary" } else { "Read summary" }
                    }
                    Link {
                        to: Route::Terms {},
                        class: "text-muted-foreground hover:underline",
                        "Full Terms"
                    }
                    Link {
                        to: Route::Privacy {},
                        class: "text-muted-foreground hover:underline",
                        "Privacy Policy"
                    }
                }
                if *show_terms_detail.read() {
                    div { class: "mt-2 pl-6 space-y-1.5 text-[11px] text-muted-foreground border-t border-border/60 pt-2",
                        p { "• Decentralized network: nostr.blue connects directly to independent Nostr relays and Blossom media servers. You control mute lists, blocks, and content reporting at all times." }
                        {
                            #[cfg(any(feature = "cashu", feature = "mostro"))]
                            {
                                rsx! {
                                    p { "• Self-custodial financial tools: Cashu ecash wallets, Lightning zaps, and Mostro P2P trades run directly between you and your chosen mints/nodes. nostr.blue never holds funds or keys." }
                                    p { "• Back up your keys: losing your Nostr key or 24-word Funds Recovery Phrase permanently loses access to associated funds." }
                                }
                            }
                            #[cfg(not(any(feature = "cashu", feature = "mostro")))]
                            {
                                rsx! {
                                    p { "• External wallet connections: Nostr Wallet Connect (NIP-47) and Lightning QR payments communicate directly with your own wallet. nostr.blue never holds funds or custodial keys." }
                                    p { "• Back up your Nostr private key (nsec): nostr.blue cannot recover lost private keys." }
                                }
                            }
                        }
                    }
                }
            }

            // Auth mode tabs
            div { class: "flex gap-1.5 p-1 rounded-lg bg-muted",
                button {
                    r#type: "button",
                    class: if *auth_tab.read() == "signin" {
                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                    } else {
                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| {
                        auth_tab.set("signin");
                        auth_error.set(None);
                    },
                    "Sign In"
                }
                button {
                    r#type: "button",
                    class: if *auth_tab.read() == "signup" {
                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                    } else {
                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| {
                        auth_tab.set("signup");
                        auth_error.set(None);
                    },
                    "Create Account"
                }
                button {
                    r#type: "button",
                    class: if *auth_tab.read() == "advanced" {
                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                    } else {
                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| {
                        auth_tab.set("advanced");
                        auth_error.set(None);
                    },
                    "Key / Read-Only"
                }
            }

            if *auth_tab.read() == "signin" {
                div { class: "space-y-3",
                    // 1. Platform-native signer first: Android NIP-55
                    {
                        #[cfg(feature = "mobile_platform")]
                        {
                            let has_android_signer = auth_store::is_android_signer_available();
                            rsx! {
                                div { class: "p-4 rounded-xl border-2 border-primary/40 bg-accent/35 space-y-2.5",
                                    div { class: "flex items-start gap-3",
                                        div { class: "text-xl leading-none pt-0.5", "📱" }
                                        div { class: "flex-1 min-w-0",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                span { class: "text-sm font-semibold text-foreground", "Android Signer (NIP-55)" }
                                                if has_android_signer {
                                                    span { class: "px-2 py-0.5 text-[10px] font-semibold bg-primary text-primary-foreground rounded-full", "RECOMMENDED" }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Use Amber or another NIP-55 signer app. Your keys never leave the signer."
                                            }
                                        }
                                    }
                                    match &*nip55_state.read() {
                                        Nip55State::Idle => rsx! {
                                            button {
                                                r#type: "button",
                                                class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                                disabled: *auth_busy.read(),
                                                onclick: move |_| {
                                                    if !require_terms() {
                                                        return;
                                                    }
                                                    auth_busy.set(true);
                                                    auth_error.set(None);
                                                    nip55_state.set(Nip55State::Checking);
                                                    spawn(async move {
                                                        match auth_store::login_with_android_signer_auto().await {
                                                            Ok(auth_store::AndroidSignerAutoResult::LoggedIn(package)) => {
                                                                log::info!("NIP-55: auto-connected to signer: {}", package);
                                                                nip55_state.set(Nip55State::Idle);
                                                                auth_busy.set(false);
                                                                finish_authenticated(AuthCompleted {
                                                                    is_new_signup: false,
                                                                    is_read_only: false,
                                                                });
                                                            }
                                                            Ok(auth_store::AndroidSignerAutoResult::Error(e)) => {
                                                                nip55_state.set(Nip55State::Error(e));
                                                                auth_busy.set(false);
                                                            }
                                                            Err(e) => {
                                                                nip55_state.set(Nip55State::Error(e));
                                                                auth_busy.set(false);
                                                            }
                                                        }
                                                    });
                                                },
                                                "Connect Android Signer (NIP-55 / Amber)"
                                            }
                                        },
                                        Nip55State::Checking => rsx! {
                                            button {
                                                r#type: "button",
                                                class: "w-full py-2.5 px-4 rounded-xl bg-primary/70 text-primary-foreground font-semibold text-sm cursor-not-allowed",
                                                disabled: true,
                                                "Connecting..."
                                            }
                                        },
                                        Nip55State::Error(msg) => rsx! {
                                            div { class: "space-y-2",
                                                div { class: "p-2.5 rounded-lg bg-destructive/10 border border-destructive/30 text-xs text-destructive",
                                                    "{msg}"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-2 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-xs hover:bg-primary/90 transition",
                                                    onclick: move |_| nip55_state.set(Nip55State::Idle),
                                                    "Try Again"
                                                }
                                            }
                                        },
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "mobile_platform"))]
                        {
                            rsx! {}
                        }
                    }

                    // 2. Platform-native signer first: Web NIP-07 extension
                    {
                        #[cfg(feature = "web")]
                        {
                            rsx! {
                                div { class: "p-4 rounded-xl border-2 border-primary/40 bg-accent/35 space-y-2.5",
                                    div { class: "flex items-start gap-3",
                                        div { class: "text-xl leading-none pt-0.5", "🔌" }
                                        div { class: "flex-1 min-w-0",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                span { class: "text-sm font-semibold text-foreground", "Browser Extension (NIP-07)" }
                                                if has_extension {
                                                    span { class: "px-2 py-0.5 text-[10px] font-semibold bg-primary text-primary-foreground rounded-full", "RECOMMENDED" }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Alby, nos2x, or other NIP-07 extensions keep your keys out of websites."
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                        disabled: *auth_busy.read(),
                                        onclick: {
                                            let initial_pk_nip07 = initial_pubkey.clone();
                                            move |_| {
                                                if !require_terms() {
                                                    return;
                                                }
                                                let initial_pk_check = initial_pk_nip07.clone();
                                                auth_busy.set(true);
                                                auth_error.set(None);
                                                spawn(async move {
                                                    if add_account_mode
                                                        && initial_has_signer
                                                        && let Some(ref cur_pk) = initial_pk_check
                                                        && let Ok(ext_pk_hex) =
                                                            auth_store::peek_browser_extension_pubkey()
                                                                .await
                                                        && ext_pk_hex.eq_ignore_ascii_case(cur_pk)
                                                    {
                                                        auth_error.set(Some(
                                                            "Your browser extension is currently set to your active account — switch accounts in your extension first to add another."
                                                                .to_string(),
                                                        ));
                                                        auth_busy.set(false);
                                                        return;
                                                    }
                                                    match auth_store::login_with_browser_extension().await {
                                                        Ok(()) => {
                                                            auth_busy.set(false);
                                                            finish_authenticated(AuthCompleted {
                                                                is_new_signup: false,
                                                                is_read_only: false,
                                                            });
                                                        }
                                                        Err(e) => {
                                                            auth_error.set(Some(e));
                                                            auth_busy.set(false);
                                                        }
                                                    }
                                                });
                                            }
                                        },
                                        "Sign In with Browser Extension (NIP-07)"
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "web"))]
                        {
                            rsx! {}
                        }
                    }

                    // 3. Cross-platform Remote Signer (NIP-46 bunker:// AND nostrconnect:// QR code)
                    div { class: "p-4 rounded-xl border border-border bg-accent/30 space-y-3",
                        div { class: "flex items-start gap-3",
                            div { class: "text-xl leading-none pt-0.5", "🔐" }
                            div { class: "flex-1 min-w-0",
                                div { class: "flex flex-wrap items-center gap-2",
                                    span { class: "text-sm font-semibold text-foreground", "Remote Signer (NIP-46)" }
                                    span { class: "px-2 py-0.5 text-[10px] font-semibold bg-primary text-primary-foreground rounded-full", "RECOMMENDED" }
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Use Amber, nsecBunker, or another NIP-46 signer. Keys stay on your signing device."
                                }
                            }
                        }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 min-w-0 px-3 py-2 text-sm rounded-lg border border-border bg-background text-foreground",
                                r#type: "text",
                                placeholder: "bunker://...",
                                value: "{bunker_input}",
                                disabled: *connecting_bunker.read() || *auth_busy.read(),
                                oninput: move |evt| bunker_input.set(evt.value()),
                            }
                            button {
                                r#type: "button",
                                class: "shrink-0 px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition",
                                disabled: *auth_busy.read() || *connecting_bunker.read() || bunker_input.read().trim().is_empty(),
                                onclick: move |_| {
                                    if !require_terms() {
                                        return;
                                    }
                                    let uri = bunker_input.read().trim().to_string();
                                    connecting_bunker.set(true);
                                    auth_busy.set(true);
                                    auth_error.set(None);
                                    spawn(async move {
                                        match auth_store::login_with_nostr_connect(&uri).await {
                                            Ok(()) => {
                                                bunker_input.set(String::new());
                                                connecting_bunker.set(false);
                                                auth_busy.set(false);
                                                finish_authenticated(AuthCompleted {
                                                    is_new_signup: false,
                                                    is_read_only: false,
                                                });
                                            }
                                            Err(e) => {
                                                auth_error.set(Some(e));
                                                connecting_bunker.set(false);
                                                auth_busy.set(false);
                                            }
                                        }
                                    });
                                },
                                if *connecting_bunker.read() { "Connecting..." } else { "Connect" }
                            }
                        }
                        if *connecting_bunker.read() {
                            p { class: "text-xs text-primary text-center",
                                "Waiting for approval on your signing device (up to 2 minutes)..."
                            }
                        }
                        div { class: "pt-2 border-t border-border/60",
                            if let Some(uri) = qr_connect_uri.read().clone() {
                                div { class: "flex flex-col items-center gap-2.5 p-3 bg-background rounded-lg border border-border",
                                    QrCodeSvg {
                                        value: uri.clone(),
                                        label: Some("Nostr Connect pairing QR code".to_string()),
                                        class: Some("w-44 h-44 rounded".to_string()),
                                    }
                                    p { class: "text-xs text-muted-foreground text-center",
                                        "Scan with your NIP-46 signer app or copy the URI below:"
                                    }
                                    div { class: "w-full flex items-center gap-2",
                                        input {
                                            class: "flex-1 min-w-0 px-2 py-1 text-xs font-mono bg-muted rounded border border-border text-foreground",
                                            r#type: "text",
                                            readonly: true,
                                            value: "{uri}",
                                        }
                                        CopyButton { value: uri.clone() }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "text-xs text-muted-foreground hover:text-foreground",
                                        onclick: move |_| {
                                            qr_connect_guard.bump();
                                            qr_connect_uri.set(None);
                                            qr_connect_waiting.set(false);
                                        },
                                        "Cancel QR pairing"
                                    }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    "data-testid": "welcome-qr-connect-btn",
                                    class: "w-full px-3 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent text-foreground disabled:opacity-50 transition",
                                    disabled: *connecting_bunker.read() || *qr_connect_waiting.read() || *auth_busy.read(),
                                    onclick: move |_| {
                                        if !require_terms() {
                                            return;
                                        }
                                        auth_error.set(None);
                                        match auth_store::start_nostr_connect_qr_pairing(None) {
                                            Ok((uri, nostr_connect)) => {
                                                let stamp = qr_connect_guard.bump();
                                                qr_connect_uri.set(Some(uri));
                                                qr_connect_waiting.set(true);
                                                spawn(async move {
                                                    match auth_store::complete_nostr_connect_pairing_with_cancel(
                                                        nostr_connect,
                                                        move || qr_connect_guard.is_stale(stamp),
                                                    )
                                                    .await
                                                    {
                                                        Ok(()) => {
                                                            if qr_connect_guard.is_stale(stamp) {
                                                                return;
                                                            }
                                                            qr_connect_uri.set(None);
                                                            qr_connect_waiting.set(false);
                                                            auth_error.set(None);
                                                            finish_authenticated(AuthCompleted {
                                                                is_new_signup: false,
                                                                is_read_only: false,
                                                            });
                                                        }
                                                        Err(e) => {
                                                            if qr_connect_guard.is_stale(stamp) {
                                                                return;
                                                            }
                                                            auth_error.set(Some(e));
                                                            qr_connect_uri.set(None);
                                                            qr_connect_waiting.set(false);
                                                        }
                                                    }
                                                });
                                            }
                                            Err(e) => auth_error.set(Some(e)),
                                        }
                                    },
                                    "Or Pair via QR Code (nostrconnect://)"
                                }
                            }
                        }
                    }

                    // 4. Sign in with Google (encrypted Google Drive key backup/restore)
                    {
                        #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
                        {
                            rsx! {
                                GoogleSignInCard {
                                    terms_checked,
                                    on_terms_required: move |_| {
                                        auth_error.set(Some(
                                            "Please accept the Terms of Use before signing in or creating an account."
                                                .to_string(),
                                        ));
                                    },
                                }
                            }
                        }
                        #[cfg(not(any(target_family = "wasm", feature = "mobile_platform")))]
                        {
                            rsx! {}
                        }
                    }
                }
            } else if *auth_tab.read() == "signup" {
                div { class: "space-y-3",
                    p { class: "text-xs text-muted-foreground",
                        if cfg!(any(feature = "cashu", feature = "mostro")) {
                            "Generate a brand-new Nostr identity protected with an on-device encryption password. You'll also set up a 24-word Funds Recovery Phrase next."
                        } else {
                            "Generate a brand-new Nostr identity protected with an on-device encryption password. You'll pick relays, Blossom media storage, and follow packs next."
                        }
                    }
                    if let Some(nsec_backup) = created_nsec_backup.read().as_ref() {
                        div { class: "p-3.5 rounded-lg bg-amber-500/10 border border-amber-500/30 space-y-2.5",
                            p { class: "text-xs font-semibold text-amber-700 dark:text-amber-300",
                                "Save your new Nostr private key (nsec) before continuing:"
                            }
                            p { class: "text-xs font-mono break-all bg-background p-2 rounded border border-border",
                                "{nsec_backup.0}"
                            }
                            label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    "data-testid": "welcome-nsec-backup-confirm",
                                    class: "mt-0.5 h-4 w-4 rounded border-border shrink-0",
                                    checked: *nsec_backup_confirmed.read(),
                                    onchange: move |evt| nsec_backup_confirmed.set(evt.checked()),
                                }
                                span {
                                    "I have saved my Nostr private key (nsec) in a safe place. I understand it cannot be recovered if lost."
                                }
                            }
                            div { class: "flex justify-end gap-2",
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent",
                                    onclick: move |_| {
                                        let k = created_nsec_backup
                                            .read()
                                            .as_ref()
                                            .cloned()
                                            .unwrap_or_default();
                                        spawn(async move {
                                            let _ = crate::platform::clipboard::copy_to_clipboard(&k).await;
                                        });
                                    },
                                    "Copy nsec"
                                }
                                button {
                                    r#type: "button",
                                    "data-testid": "welcome-nsec-continue-btn",
                                    class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground disabled:opacity-50",
                                    disabled: !*nsec_backup_confirmed.read(),
                                    onclick: move |_| {
                                        if !*nsec_backup_confirmed.read() {
                                            return;
                                        }
                                        created_nsec_backup.set(None);
                                        nsec_backup_confirmed.set(false);
                                        finish_authenticated(AuthCompleted {
                                            is_new_signup: true,
                                            is_read_only: false,
                                        });
                                    },
                                    if in_modal { "Continue →" } else { "Continue Setup →" }
                                }
                            }
                        }
                    } else {
                        input {
                            r#type: "password",
                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                            placeholder: "Create encryption password (8+ characters)",
                            value: "{signup_pass}",
                            oninput: move |evt| signup_pass.set(ZeroizeString(evt.value())),
                        }
                        input {
                            r#type: "password",
                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                            placeholder: "Confirm encryption password",
                            value: "{signup_pass_confirm}",
                            oninput: move |evt| signup_pass_confirm.set(ZeroizeString(evt.value())),
                        }
                        button {
                            r#type: "button",
                            "data-testid": "welcome-create-account-btn",
                            class: "w-full py-3 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                            disabled: *auth_busy.read(),
                            onclick: move |_| {
                                if !require_terms() {
                                    return;
                                }
                                let p1 = signup_pass.read().clone();
                                let p2 = signup_pass_confirm.read().clone();
                                if let Some(err) = nip49::validate_password(&p1) {
                                    auth_error.set(Some(format!("{err}.")));
                                    return;
                                }
                                if *p1 != *p2 {
                                    auth_error.set(Some("Passwords do not match.".to_string()));
                                    return;
                                }
                                auth_busy.set(true);
                                auth_error.set(None);
                                let keys = auth_store::generate_keys();
                                let nsec = match keys.secret_key().to_bech32() {
                                    Ok(s) => ZeroizeString(s),
                                    Err(e) => {
                                        auth_error.set(Some(format!("Key generation failed: {e}")));
                                        auth_busy.set(false);
                                        return;
                                    }
                                };
                                signup_pass.set(ZeroizeString::default());
                                signup_pass_confirm.set(ZeroizeString::default());
                                spawn(async move {
                                    match auth_store::login_with_nsec(&nsec, &p1).await {
                                        Ok(()) => {
                                            nsec_backup_confirmed.set(false);
                                            created_nsec_backup.set(Some(nsec));
                                            auth_busy.set(false);
                                        }
                                        Err(e) => {
                                            auth_error.set(Some(e));
                                            auth_busy.set(false);
                                        }
                                    }
                                });
                            },
                            if *auth_busy.read() { "Creating Account..." } else { "Generate New Account" }
                        }
                    }
                }
            } else {
                // Advanced: nsec login + read-only npub
                div { class: "space-y-4",
                    div { class: "p-3 rounded-lg bg-accent/40 border border-border/60",
                        p { class: "text-xs font-semibold text-foreground", "⚠️ Security Warning" }
                        p { class: "text-[11px] text-muted-foreground mt-0.5",
                            "Entering an nsec stores a password-encrypted key (NIP-49) on this device. Prefer a browser extension or remote signer on shared devices."
                        }
                    }
                    div { class: "space-y-2",
                        label { class: "block text-xs font-semibold text-foreground",
                            "Private Key (nsec)"
                        }
                        input {
                            r#type: "password",
                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                            placeholder: "nsec1...",
                            value: nsec_input.read().to_string(),
                            oninput: move |evt| nsec_input.set(ZeroizeString(evt.value())),
                        }
                        div { class: "relative",
                            input {
                                r#type: if *show_nsec_pass.read() { "text" } else { "password" },
                                class: "w-full px-3 py-2 pr-10 text-sm rounded-lg border border-border bg-background",
                                placeholder: "Encryption password",
                                value: "{nsec_pass}",
                                oninput: move |evt| nsec_pass.set(ZeroizeString(evt.value())),
                            }
                            button {
                                r#type: "button",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground text-sm",
                                onclick: move |_| {
                                    let cur = *show_nsec_pass.read();
                                    show_nsec_pass.set(!cur);
                                },
                                if *show_nsec_pass.read() { "🙈" } else { "👁️" }
                            }
                        }
                        input {
                            r#type: if *show_nsec_pass.read() { "text" } else { "password" },
                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                            placeholder: "Confirm encryption password",
                            value: "{nsec_pass_confirm}",
                            oninput: move |evt| nsec_pass_confirm.set(ZeroizeString(evt.value())),
                        }
                        button {
                            r#type: "button",
                            "data-testid": "welcome-nsec-signin-btn",
                            class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                            disabled: *auth_busy.read(),
                            onclick: {
                                let initial_pk_nsec = initial_pubkey.clone();
                                move |_| {
                                    if !require_terms() {
                                        return;
                                    }
                                    let k = ZeroizeString(nsec_input.read().trim().to_string());
                                    let p1 = nsec_pass.read().clone();
                                    let p2 = nsec_pass_confirm.read().clone();
                                    if k.is_empty() {
                                        auth_error.set(Some("Enter your private key (nsec1...).".to_string()));
                                        return;
                                    }
                                    if add_account_mode
                                        && initial_has_signer
                                        && let Some(ref cur_pk) = initial_pk_nsec
                                        && let Ok(parsed_keys) = nostr::key::Keys::parse(&k.0)
                                        && parsed_keys.public_key().to_hex().eq_ignore_ascii_case(cur_pk)
                                    {
                                        auth_error.set(Some(
                                            "This private key belongs to your currently active account."
                                                .to_string(),
                                        ));
                                        return;
                                    }
                                    if let Some(err) = nip49::validate_password(&p1) {
                                        auth_error.set(Some(format!("{err}.")));
                                        return;
                                    }
                                    if *p1 != *p2 {
                                        auth_error.set(Some("Passwords do not match.".to_string()));
                                        return;
                                    }
                                    // Clear secret inputs from UI signals immediately before awaiting login (`D7`).
                                    nsec_input.set(ZeroizeString::default());
                                    nsec_pass.set(ZeroizeString::default());
                                    nsec_pass_confirm.set(ZeroizeString::default());
                                    auth_busy.set(true);
                                    auth_error.set(None);
                                    spawn(async move {
                                        match auth_store::login_with_nsec(&k, &p1).await {
                                            Ok(()) => {
                                                auth_busy.set(false);
                                                finish_authenticated(AuthCompleted {
                                                    is_new_signup: false,
                                                    is_read_only: false,
                                                });
                                            }
                                            Err(e) => {
                                                auth_error.set(Some(e));
                                                auth_busy.set(false);
                                            }
                                        }
                                    });
                                }
                            },
                            if *auth_busy.read() { "Signing In..." } else { "Sign In with nsec" }
                        }
                    }

                    div { class: "border-t border-border pt-3 space-y-2",
                        label { class: "block text-xs font-semibold text-foreground",
                            "Read-Only Public Key (npub)"
                        }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 min-w-0 px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                placeholder: "npub1...",
                                value: "{npub_input}",
                                oninput: move |evt| npub_input.set(evt.value()),
                            }
                            button {
                                r#type: "button",
                                class: "shrink-0 px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent disabled:opacity-50",
                                disabled: *auth_busy.read() || npub_input.read().trim().is_empty(),
                                onclick: {
                                    let initial_pk_npub = initial_pubkey.clone();
                                    move |_| {
                                        if !require_terms() {
                                            return;
                                        }
                                        let pk = npub_input.read().trim().to_string();
                                        if add_account_mode
                                            && let Some(ref cur_pk) = initial_pk_npub
                                            && let Some(parsed_pk) =
                                                crate::utils::nips::nip19::parse_pubkey(&pk)
                                            && parsed_pk.to_hex().eq_ignore_ascii_case(cur_pk)
                                        {
                                            auth_error.set(Some(
                                                "This public key is already your active account."
                                                    .to_string(),
                                            ));
                                            return;
                                        }
                                        auth_busy.set(true);
                                        auth_error.set(None);
                                        spawn(async move {
                                            match auth_store::login_with_npub(&pk).await {
                                                Ok(()) => {
                                                    auth_busy.set(false);
                                                    finish_authenticated(AuthCompleted {
                                                        is_new_signup: false,
                                                        is_read_only: true,
                                                    });
                                                }
                                                Err(e) => {
                                                    auth_error.set(Some(e));
                                                    auth_busy.set(false);
                                                }
                                            }
                                        });
                                    }
                                },
                                "Enter Read-Only"
                            }
                        }
                    }
                }
            }

            if let Some(err) = auth_error.read().as_ref() {
                div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                    "{err}"
                }
            }

            if in_modal {
                if let Some(open_welcome) = on_open_welcome {
                    div { class: "pt-2 border-t border-border/60 text-center",
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-primary hover:underline",
                            onclick: move |_| open_welcome.call(()),
                            if cfg!(any(feature = "cashu", feature = "mostro")) {
                                "Need guided setup (Funds Key, Blossom & Follow Packs)? Open /welcome →"
                            } else {
                                "Need guided setup (Blossom, Relays & Follow Packs)? Open /welcome →"
                            }
                        }
                    }
                }
            }

            if *show_help_modal.read() {
                HelpModal { on_close: move |_| show_help_modal.set(false) }
            }
        }
    }
}
