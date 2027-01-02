use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CopyIcon, CpuIcon, EyeIcon, EyeOffIcon, InfoIcon, KeyIcon,
    LockIcon, RadioIcon, UsersIcon, XIcon,
};
use crate::components::UserAvatar;
use crate::platform::storage;
use crate::routes::Route;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, profiles};
use crate::utils::format::{format_nip05_display, format_npub_short};
use dioxus::prelude::*;
use nostr_sdk::prelude::{PublicKey, ToBech32};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingKeyBackupAction {
    ShowNsec,
    CopyNsec,
    CopyBunkerUri,
}

#[component]
pub(super) fn render_account_info() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut show_nsec = use_signal(|| false);
    let mut pending_key_action = use_signal(|| None::<PendingKeyBackupAction>);
    let key_backup_locked = crate::stores::privacy_lock::is_scope_locked_tracked(
        crate::stores::privacy_lock::LockScope::KeyBackup,
    );
    let _show_npub_export = use_signal(|| false);
    #[cfg_attr(not(feature = "web"), allow(unused_mut))]
    let mut copy_status = use_signal(|| None::<String>);
    let mut logout_error = use_signal(|| None::<String>);
    let mut show_logout_wipe_confirm = use_signal(|| false);
    let mut logout_busy = use_signal(|| false);
    let has_local_private_key = matches!(
        auth.login_method,
        Some(auth_store::LoginMethod::PrivateKey)
    );
    let has_marmot_groups = !nostrblue_core::lifecycle::MARMOT_GROUPS.read().is_empty();
    let mut roster = use_signal(crate::stores::account_roster::load_roster);
    let mut switching = use_signal(|| false);
    let mut pow_bits = use_signal(crate::stores::publish_queue::signing::default_pow_difficulty);

    // Re-sync displayed NIP-13 PoW difficulty reactively whenever the active
    // account changes (logout / account switch resets `DEFAULT_POW_DIFFICULTY`).
    use_effect(move || {
        let _active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
        let next = crate::stores::publish_queue::signing::default_pow_difficulty();
        if *pow_bits.peek() != next {
            pow_bits.set(next);
        }
    });

    // Immediately hydrate Kind-0 metadata for all saved roster accounts on mount
    // so avatars, display names, and NIP-05 addresses render live without
    // requiring a visit to each profile page first.
    use_effect(move || {
        let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        if !client_ready {
            return;
        }
        let target_pks: std::collections::HashSet<PublicKey> = roster
            .peek()
            .iter()
            .filter_map(|acct| PublicKey::parse(&acct.pubkey_hex).ok())
            .collect();
        if target_pks.is_empty() {
            return;
        }
        spawn(async move {
            let _ = profiles::fetch_profiles_batch_native(target_pks).await;
            profiles::bump_cache_version();
            roster.set(crate::stores::account_roster::load_roster());
        });
    });

    let copy_to_clipboard = move |text: String, label: &str| {
        let label = label.to_string();
        let copied_label = tr("common.copied");
        spawn(async move {
            match crate::platform::clipboard::copy_to_clipboard(&text).await {
                Ok(()) => {
                    copy_status.set(Some(format!("{label}: {copied_label}")));
                    crate::platform::timer::sleep_ms(2000).await;
                    copy_status.set(None);
                }
                Err(_) => copy_status.set(Some("Failed to copy".to_string())),
            }
        });
    };

    use_effect(use_reactive(&key_backup_locked, move |locked| {
        if locked {
            if *show_nsec.peek() {
                show_nsec.set(false);
            }
        } else {
            let pending = pending_key_action.write().take();
            if let Some(action) = pending {
                match action {
                    PendingKeyBackupAction::ShowNsec => {
                        if !crate::stores::privacy_lock::is_scope_locked_sync(
                            crate::stores::privacy_lock::LockScope::KeyBackup,
                        ) {
                            show_nsec.set(true);
                        }
                    }
                    PendingKeyBackupAction::CopyNsec => {
                        if !crate::stores::privacy_lock::is_scope_locked_sync(
                            crate::stores::privacy_lock::LockScope::KeyBackup,
                        ) && let Ok(nsec) = auth_store::export_nsec()
                        {
                            copy_to_clipboard(nsec, "Private key");
                        }
                    }
                    PendingKeyBackupAction::CopyBunkerUri => {
                        if !crate::stores::privacy_lock::is_scope_locked_sync(
                            crate::stores::privacy_lock::LockScope::KeyBackup,
                        ) && let Ok(uri) = storage::get::<String>("nostr_bunker_uri")
                        {
                            copy_to_clipboard(uri, "Bunker URI");
                        }
                    }
                }
            }
        }
    }));
    let display_npub = auth_store::export_npub().ok().or_else(|| {
        auth.pubkey.as_deref().and_then(|pk| {
            PublicKey::parse(pk)
                .ok()
                .and_then(|parsed| parsed.to_bech32().ok())
        })
    });
    rsx! {
        div { class: "space-y-4",
            div { class: "p-4 bg-muted/40 border border-border rounded-xl",
                div { class: "flex items-center justify-between mb-2",
                    p { class: "text-sm font-medium text-muted-foreground",
                        "Public Key (npub)"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg font-medium transition",
                        onclick: move |_| {
                            if let Ok(npub) = auth_store::export_npub() {
                                copy_to_clipboard(npub, "Public key");
                            }
                        },
                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "{tr(\"common.copy\")}" }
                    }
                }
                if let Some(ref npub) = display_npub {
                    p { class: "font-mono text-xs text-foreground break-all",
                        "{npub}"
                    }
                }
            }
            if matches!(auth.login_method, Some(auth_store::LoginMethod::PrivateKey)) {
                div { class: "p-4 bg-amber-500/10 border border-amber-500/30 rounded-xl",
                    div { class: "flex items-center justify-between mb-2 gap-2",
                        p { class: "inline-flex items-center gap-1.5 text-sm font-medium text-amber-700 dark:text-amber-300",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Private Key (nsec)" }
                        }
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs bg-amber-700 hover:bg-amber-800 text-white rounded-lg font-medium transition",
                                onclick: move |_| {
                                    let current = *show_nsec.peek();
                                    if current {
                                        show_nsec.set(false);
                                    } else if crate::stores::privacy_lock::is_scope_locked_sync(
                                        crate::stores::privacy_lock::LockScope::KeyBackup,
                                    ) {
                                        pending_key_action.set(Some(PendingKeyBackupAction::ShowNsec));
                                    } else {
                                        show_nsec.set(true);
                                    }
                                },
                                if *show_nsec.read() && !key_backup_locked {
                                    EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Hide" }
                                } else {
                                    EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Show" }
                                }
                            }
                            if *show_nsec.read() && !key_backup_locked {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg font-medium transition",
                                    onclick: move |_| {
                                        if crate::stores::privacy_lock::is_scope_locked_sync(
                                            crate::stores::privacy_lock::LockScope::KeyBackup,
                                        ) {
                                            show_nsec.set(false);
                                            pending_key_action
                                                .set(Some(PendingKeyBackupAction::CopyNsec));
                                            return;
                                        }
                                        if let Ok(nsec) = auth_store::export_nsec() {
                                            copy_to_clipboard(nsec, "Private key");
                                        }
                                    },
                                    CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "{tr(\"common.copy\")}" }
                                }
                            }
                        }
                    }
                    if *show_nsec.read() && !key_backup_locked {
                        if let Ok(nsec) = auth_store::export_nsec() {
                            p { class: "font-mono text-xs text-foreground break-all",
                                "{nsec}"
                            }
                        }
                    } else {
                        p { class: "text-xs text-amber-700 dark:text-amber-400",
                            if key_backup_locked {
                                "Protected by Key Backup lock. Click 'Show' to authenticate and reveal your private key."
                            } else {
                                "Click 'Show' to reveal your private key. Keep it safe!"
                            }
                        }
                    }
                    p { class: "text-xs text-amber-700 dark:text-amber-400 mt-2",
                        "Never share your private key with anyone."
                    }
                }
            }
            if matches!(auth.login_method, Some(auth_store::LoginMethod::RemoteSigner)) {
                div { class: "p-4 bg-blue-500/10 border border-blue-500/30 rounded-xl space-y-3",
                    div {
                        div { class: "flex items-center justify-between mb-2",
                            p { class: "inline-flex items-center gap-1.5 text-sm font-medium text-blue-700 dark:text-blue-300",
                                LockIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "Bunker URI" }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg font-medium transition",
                                onclick: move |_| {
                                    if crate::stores::privacy_lock::is_scope_locked_sync(
                                        crate::stores::privacy_lock::LockScope::KeyBackup,
                                    ) {
                                        pending_key_action
                                            .set(Some(PendingKeyBackupAction::CopyBunkerUri));
                                        return;
                                    }
                                    if let Ok(uri) = storage::get::<String>("nostr_bunker_uri") {
                                        copy_to_clipboard(uri, "Bunker URI");
                                    }
                                },
                                CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "{tr(\"common.copy\")}" }
                            }
                        }
                        if key_backup_locked {
                            p { class: "text-xs text-blue-700 dark:text-blue-300",
                                "Protected by Key Backup lock. Click 'Copy' to authenticate."
                            }
                        } else if let Ok(uri) = storage::get::<String>("nostr_bunker_uri") {
                            p { class: "font-mono text-xs text-foreground break-all",
                                "{nostrblue_protocol::format::truncate_mid(&uri, 30, 25, \"...\")}"
                            }
                        }
                    }
                    {
                        // Subscribe to signer attachment so the live `local_keys()`
                        // npub updates reactively as soon as NIP-46 reconnects.
                        let _ = *crate::stores::nostr_client::HAS_SIGNER.read();
                        let app_npub = auth_store::get_remote_signer_app_npub();
                        rsx! {
                            div {
                                div { class: "flex items-center justify-between mb-2",
                                    p { class: "inline-flex items-center gap-1.5 text-sm font-medium text-blue-700 dark:text-blue-300",
                                        KeyIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "App Public Key" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg font-medium transition disabled:opacity-50",
                                        disabled: app_npub.is_none(),
                                        onclick: move |_| {
                                            if let Some(npub) = auth_store::get_remote_signer_app_npub() {
                                                copy_to_clipboard(npub, "App public key");
                                            }
                                        },
                                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "{tr(\"common.copy\")}" }
                                    }
                                }
                                if let Some(ref npub) = app_npub {
                                    p { class: "font-mono text-xs text-foreground break-all",
                                        "{npub}"
                                    }
                                } else {
                                    p { class: "text-xs text-muted-foreground",
                                        "Unavailable until remote signer connects or vault is unlocked."
                                    }
                                }
                            }
                        }
                    }
                    p { class: "inline-flex items-start gap-1.5 text-xs text-blue-700 dark:text-blue-400 mt-2",
                        InfoIcon { class: "w-3.5 h-3.5 mt-0.5 shrink-0".to_string() }
                        span {
                            "Your keys are stored on your remote signing device. The app public key is used to authenticate this app to your signer."
                        }
                    }
                }
            }
            div { class: "p-4 bg-muted/40 border border-border rounded-xl",
                p { class: "text-sm font-medium text-muted-foreground mb-2",
                    "Login Method"
                }
                p { class: "text-sm text-foreground flex items-center gap-2 font-medium",
                    match auth_store::get_login_method() {
                        Some(auth_store::LoginMethod::PrivateKey) => rsx! {
                            KeyIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { "Private Key (nsec)" }
                        },
                        Some(auth_store::LoginMethod::ReadOnly) => rsx! {
                            EyeIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { "Read-Only (npub)" }
                        },
                        Some(auth_store::LoginMethod::BrowserExtension) => rsx! {
                            RadioIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { "Browser Extension (NIP-07)" }
                        },
                        Some(auth_store::LoginMethod::RemoteSigner) => rsx! {
                            LockIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { "Remote Signer (NIP-46)" }
                        },
                        #[cfg(feature = "mobile_platform")]
                        Some(auth_store::LoginMethod::AndroidSigner) => rsx! {
                            crate::components::icons::ShieldIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { "Android Signer (NIP-55)" }
                        },
                        None => rsx! {
                            span { "Unknown" }
                        },
                    }
                }
            }
            div { class: "p-4 bg-muted/40 border border-border rounded-xl space-y-2",
                div { class: "flex items-center justify-between",
                    p { class: "inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground",
                        CpuIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "NIP-13 Proof-of-Work Difficulty" }
                    }
                    span { class: "text-xs font-mono text-foreground",
                        if *pow_bits.read() == 0 {
                            "Off"
                        } else {
                            "{*pow_bits.read()} bits"
                        }
                    }
                }
                input {
                    r#type: "range",
                    aria_label: "NIP-13 Proof-of-Work Difficulty",
                    min: "0",
                    max: "24",
                    step: "4",
                    value: "{*pow_bits.read()}",
                    class: "w-full accent-primary",
                    oninput: move |evt| {
                        if let Ok(val) = evt.value().parse::<u8>() {
                            pow_bits.set(val);
                            crate::stores::publish_queue::signing::set_default_pow_difficulty(val);
                        }
                    },
                }
                p { class: "text-xs text-muted-foreground",
                    "Mines leading zero bits on public notes to resist relay spam filters (auth, drafts, and list events are never mined)."
                }
            }
            if roster.read().len() > 1 {
                div { class: "p-4 bg-muted/40 border border-border rounded-xl space-y-2.5",
                    p { class: "inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground",
                        UsersIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Saved Accounts" }
                    }
                    div { class: "space-y-2",
                        for acct in roster.read().iter().cloned() {
                            {
                                let is_active = auth.pubkey.as_deref() == Some(acct.pubkey_hex.as_str());
                                let pk_switch = acct.pubkey_hex.clone();
                                let pk_remove = acct.pubkey_hex.clone();
                                let live_profile = profiles::get_profile_tracked(&acct.pubkey_hex);
                                let picture = live_profile
                                    .as_ref()
                                    .and_then(|p| p.picture.as_ref().filter(|s| !s.trim().is_empty()).cloned())
                                    .or_else(|| acct.picture.clone());
                                let label = live_profile
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .or_else(|| acct.display_name.clone())
                                    .unwrap_or_else(|| format_npub_short(&acct.pubkey_hex));
                                let nip05_display = live_profile
                                    .as_ref()
                                    .and_then(|p| p.nip05.as_ref().filter(|s| !s.trim().is_empty()).cloned())
                                    .or_else(|| acct.nip05.clone())
                                    .map(|n| format_nip05_display(&n));
                                let subtitle = match nip05_display {
                                    Some(nip) => format!("{nip} · {}", acct.method.label()),
                                    None => acct.method.label().to_string(),
                                };
                                rsx! {
                                    div {
                                        key: "roster-{acct.pubkey_hex}",
                                        class: "flex items-center justify-between gap-2.5 rounded-lg border border-border bg-background px-3 py-2 text-xs",
                                        div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                                            UserAvatar {
                                                picture,
                                                name: label.clone(),
                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                disc_class: "bg-primary/15 text-primary font-bold text-xs".to_string(),
                                                alt: label.clone(),
                                                author_pubkey: Some(acct.pubkey_hex.clone()),
                                            }
                                            div { class: "min-w-0 flex-1",
                                                p { class: "font-semibold text-foreground truncate", "{label}" }
                                                p { class: "text-muted-foreground truncate", "{subtitle}" }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            if is_active {
                                                span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary font-medium", "Active" }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    disabled: *switching.read(),
                                                    class: "px-2.5 py-1 rounded-md bg-primary text-primary-foreground hover:bg-primary/90 font-medium disabled:opacity-50 transition",
                                                    onclick: move |_| {
                                                        let pk = pk_switch.clone();
                                                        switching.set(true);
                                                        spawn(async move {
                                                            if let Err(e) = auth_store::switch_to_account(&pk).await {
                                                                logout_error.set(Some(e));
                                                            }
                                                            roster.set(crate::stores::account_roster::load_roster());
                                                            switching.set(false);
                                                        });
                                                    },
                                                    "Switch"
                                                }
                                                button {
                                                    r#type: "button",
                                                    title: "Remove saved account",
                                                    aria_label: "Remove saved account",
                                                    class: "p-1 rounded-md text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition",
                                                    onclick: move |_| {
                                                        crate::stores::account_roster::remove_account(&pk_remove);
                                                        roster.set(crate::stores::account_roster::load_roster());
                                                    },
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(status) = copy_status.read().as_ref() {
                div { class: "p-3 bg-emerald-500/15 border border-emerald-500/30 text-emerald-700 dark:text-emerald-300 rounded-xl text-sm flex items-center justify-center gap-2",
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "{status}" }
                }
            }
            button {
                r#type: "button",
                disabled: *logout_busy.read(),
                class: "w-full px-4 py-3 bg-destructive hover:bg-destructive/90 text-destructive-foreground rounded-xl font-medium transition disabled:opacity-50",
                onclick: move |_| {
                    if has_local_private_key || has_marmot_groups {
                        show_logout_wipe_confirm.set(true);
                        return;
                    }
                    let nav = navigator();
                    logout_busy.set(true);
                    spawn(async move {
                        crate::stores::social::marmot_store::prepare_sign_out_push_removals().await;
                        match auth_store::logout().await {
                            Ok(()) => {
                                logout_error.set(None);
                                nav.push(Route::Home { list: String::new() });
                            }
                            Err(e) => {
                                log::error!("{}", e);
                                logout_error.set(Some(e));
                            }
                        }
                        logout_busy.set(false);
                    });
                },
                if *logout_busy.read() { "Signing out…" } else { "Logout" }
            }
            if *show_logout_wipe_confirm.read() {
                nostrblue_ui::ConfirmModal {
                    title: "Back Up Your Key Before Signing Out".to_string(),
                    message: if has_local_private_key {
                        "Signing out clears your local private key and this device's encrypted MLS session keys. Make sure you have saved your nsec / ncryptsec backup (and linked another device if you want to keep Marmot chats) before continuing.".to_string()
                    } else {
                        "Signing out clears this device's local encrypted Marmot MLS session keys. Link another device first if you want to keep your encrypted chat history.".to_string()
                    },
                    confirm_text: Some("Sign Out & Clear Local Keys".to_string()),
                    cancel_text: Some("Cancel — Back Up First".to_string()),
                    destructive: true,
                    on_cancel: move |_| show_logout_wipe_confirm.set(false),
                    on_confirm: move |_| {
                        show_logout_wipe_confirm.set(false);
                        let nav = navigator();
                        logout_busy.set(true);
                        spawn(async move {
                            crate::stores::social::marmot_store::prepare_sign_out_push_removals().await;
                            match auth_store::logout().await {
                                Ok(()) => {
                                    logout_error.set(None);
                                    nav.push(Route::Home { list: String::new() });
                                }
                                Err(e) => {
                                    log::error!("{}", e);
                                    logout_error.set(Some(e));
                                }
                            }
                            logout_busy.set(false);
                        });
                    },
                }
            }
            if let Some(error) = logout_error.read().as_ref() {
                div { class: "rounded-xl bg-destructive/10 border border-destructive/30 p-3 text-sm text-destructive",
                    "{error}"
                }
            }
            if pending_key_action.read().is_some() {
                crate::components::PrivacyLockGate {
                    scope: crate::stores::privacy_lock::LockScope::KeyBackup,
                    label: Some("Key Backup".to_string()),
                    on_cancel: move |_| {
                        pending_key_action.set(None);
                    },
                    {rsx! {}}
                }
            }
        }
    }
}
