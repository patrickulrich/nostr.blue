//! Privacy Lock (PIN / Passphrase & Biometrics) and WebRTC Call Privacy / ICE
//! Server settings cards rendered on `/settings/privacy`.

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, EyeIcon, EyeOffIcon, LockIcon, PlusIcon, ShieldIcon,
    TrashIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use crate::components::{
    SegmentedChoice, SettingsSectionCard, SettingsSegmentedRow, SettingsStatusPill,
    SettingsToggleRow, SettingsTone,
};
use crate::platform::privacy_lock as platform_lock;
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use nostrblue_core::stores::privacy_lock;
use nostrblue_core::stores::ui::settings_store::{self, CallIceServer};

#[derive(Clone, Copy, PartialEq, Eq)]
enum LockFormMode {
    None,
    Setup,
    Change,
    Disable,
}

/// Settings card for managing device-local Privacy Lock PIN/passphrase,
/// biometric unlock, per-scope locks (`App`, `Messages`, `Wallet`, `KeyBackup`),
/// inactivity timeout, background re-lock, and instant "Lock Now" testing.
#[component]
pub(super) fn PrivacyLockSettingsCard() -> Element {
    let config = privacy_lock::PRIVACY_LOCK_CONFIG.read().clone();
    let biometric_supported = platform_lock::is_biometric_available();

    let mut form_mode = use_signal(|| LockFormMode::None);
    let mut current_secret = use_signal(ZeroizeString::default);
    let mut new_secret = use_signal(ZeroizeString::default);
    let mut confirm_secret = use_signal(ZeroizeString::default);
    let mut show_inputs = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut status_msg = use_signal(|| None::<(bool, String)>);
    let mut pending_config_change = use_signal(|| None::<privacy_lock::PrivacyLockConfig>);
    let mut verify_secret = use_signal(ZeroizeString::default);
    let mut verify_show_secret = use_signal(|| false);
    let mut verify_busy = use_signal(|| false);
    let mut verify_error = use_signal(|| None::<String>);
    let mut toggle_remount = use_signal(|| 1u64);

    let mut clear_inputs = move || {
        current_secret.set(ZeroizeString::default());
        new_secret.set(ZeroizeString::default());
        confirm_secret.set(ZeroizeString::default());
    };

    use_drop(move || {
        if let Ok(mut s) = current_secret.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = new_secret.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = confirm_secret.try_write() {
            *s = ZeroizeString::default();
        }
        if let Ok(mut s) = verify_secret.try_write() {
            *s = ZeroizeString::default();
        }
    });

    let mut commit_or_verify_config = move |next: privacy_lock::PrivacyLockConfig| {
        let current = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
        if current == next {
            return;
        }
        match privacy_lock::update_config(next.clone()) {
            Ok(()) => {
                status_msg.set(None);
            }
            Err(_) => {
                verify_secret.set(ZeroizeString::default());
                verify_show_secret.set(false);
                verify_error.set(None);
                pending_config_change.set(Some(next));
            }
        }
    };

    let mut cancel_pending_verify = move || {
        verify_secret.set(ZeroizeString::default());
        verify_show_secret.set(false);
        verify_error.set(None);
        pending_config_change.set(None);
        let next_tick = toggle_remount.peek().wrapping_add(1);
        toggle_remount.set(next_tick);
    };

    let mut submit_verify_pin = move || {
        if *verify_busy.peek() {
            return;
        }
        let candidate = verify_secret.peek().clone();
        if candidate.is_empty() {
            verify_error.set(Some("Enter your current PIN or passphrase.".to_string()));
            return;
        }
        verify_busy.set(true);
        verify_error.set(None);
        spawn(async move {
            let auth_res =
                privacy_lock::authorize_privacy_settings_with_pin_async(candidate).await;
            match auth_res {
                Ok(()) => {
                    let pending = pending_config_change.peek().clone();
                    if let Some(next_cfg) = pending {
                        match privacy_lock::update_config(next_cfg) {
                            Ok(()) => {
                                verify_secret.set(ZeroizeString::default());
                                verify_show_secret.set(false);
                                verify_error.set(None);
                                pending_config_change.set(None);
                                status_msg.set(Some((
                                    true,
                                    "Privacy Lock setting updated.".to_string(),
                                )));
                            }
                            Err(e) => {
                                verify_error.set(Some(e));
                            }
                        }
                    } else {
                        verify_secret.set(ZeroizeString::default());
                        verify_error.set(None);
                    }
                }
                Err(e) => {
                    verify_secret.set(ZeroizeString::default());
                    verify_error.set(Some(e));
                }
            }
            verify_busy.set(false);
        });
    };

    let submit_verify_biometrics = move |_| {
        if *verify_busy.peek() {
            return;
        }
        verify_busy.set(true);
        verify_error.set(None);
        spawn(async move {
            let auth_res = privacy_lock::authorize_privacy_settings_with_biometric_async().await;
            match auth_res {
                Ok(()) => {
                    let pending = pending_config_change.peek().clone();
                    if let Some(next_cfg) = pending {
                        match privacy_lock::update_config(next_cfg) {
                            Ok(()) => {
                                verify_secret.set(ZeroizeString::default());
                                verify_show_secret.set(false);
                                verify_error.set(None);
                                pending_config_change.set(None);
                                status_msg.set(Some((
                                    true,
                                    "Privacy Lock setting updated.".to_string(),
                                )));
                            }
                            Err(e) => {
                                verify_error.set(Some(e));
                            }
                        }
                    }
                }
                Err(e) => {
                    verify_error.set(Some(e));
                }
            }
            verify_busy.set(false);
        });
    };

    let on_setup = move |_| {
        if *busy.peek() {
            return;
        }
        let next = new_secret.peek().clone();
        let confirm = confirm_secret.peek().clone();
        if next.trim().is_empty() || next.chars().count() < platform_lock::MIN_SECRET_LEN {
            status_msg.set(Some((
                false,
                format!(
                    "Please enter a PIN or passphrase of at least {} characters.",
                    platform_lock::MIN_SECRET_LEN
                ),
            )));
            return;
        }
        if next != confirm {
            status_msg.set(Some((
                false,
                "PIN / passphrase entries do not match.".to_string(),
            )));
            return;
        }
        let mut next_cfg = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
        next_cfg.enabled = true;
        if !next_cfg.has_any_scope_enabled() {
            next_cfg.lock_app = true;
        }
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res =
                privacy_lock::configure_pin_for_active_session_async(next, next_cfg).await;
            drop(confirm);
            match res {
                Ok(()) => {
                    clear_inputs();
                    form_mode.set(LockFormMode::None);
                    status_msg.set(Some((
                        true,
                        "Privacy Lock enabled on this device. Choose protected areas and auto-lock rules below."
                            .to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let on_change = move |_| {
        if *busy.peek() {
            return;
        }
        let cur = current_secret.peek().clone();
        let next = new_secret.peek().clone();
        let confirm = confirm_secret.peek().clone();
        if cur.is_empty() {
            status_msg.set(Some((
                false,
                "Enter your current PIN or passphrase.".to_string(),
            )));
            return;
        }
        if next.trim().is_empty() || next.chars().count() < platform_lock::MIN_SECRET_LEN {
            status_msg.set(Some((
                false,
                format!(
                    "New PIN or passphrase must be at least {} characters.",
                    platform_lock::MIN_SECRET_LEN
                ),
            )));
            return;
        }
        if next != confirm {
            status_msg.set(Some((
                false,
                "New PIN / passphrase entries do not match.".to_string(),
            )));
            return;
        }
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res = privacy_lock::change_pin_async(cur, next).await;
            drop(confirm);
            match res {
                Ok(()) => {
                    clear_inputs();
                    form_mode.set(LockFormMode::None);
                    status_msg.set(Some((
                        true,
                        "Privacy Lock PIN / passphrase updated.".to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let on_disable = move |_| {
        if *busy.peek() {
            return;
        }
        let cur = current_secret.peek().clone();
        if cur.is_empty() {
            status_msg.set(Some((
                false,
                "Enter your current PIN or passphrase to remove Privacy Lock.".to_string(),
            )));
            return;
        }
        busy.set(true);
        status_msg.set(None);
        spawn(async move {
            let res = privacy_lock::disable_privacy_lock_async(Some(cur)).await;
            match res {
                Ok(()) => {
                    clear_inputs();
                    form_mode.set(LockFormMode::None);
                    status_msg.set(Some((
                        true,
                        "Privacy Lock removed on this device.".to_string(),
                    )));
                }
                Err(e) => status_msg.set(Some((false, e))),
            }
            busy.set(false);
        });
    };

    let timeout_selected = config.inactivity_timeout_secs.to_string();
    let is_busy = *busy.read();
    let active_mode = *form_mode.read();

    rsx! {
        SettingsSectionCard {
            title: "Privacy Lock (PIN / Biometrics)".to_string(),
            description: Some(
                "Protect nostr.blue on this device with a local PBKDF2-hashed PIN or passphrase and optional biometric unlock. Never synced to relays."
                    .to_string(),
            ),
            protocol_tag: Some("On-device".to_string()),
            icon: Some(rsx! { LockIcon { class: "w-5 h-5".to_string() } }),
            tone: if config.enabled { SettingsTone::Emerald } else { SettingsTone::Primary },
            header_action: Some(rsx! {
                SettingsStatusPill {
                    label: if config.enabled { "Active".to_string() } else { "Off".to_string() },
                    tone: if config.enabled { SettingsTone::Emerald } else { SettingsTone::Neutral },
                }
            }),

            // Status / error feedback
            if let Some((ok, ref msg)) = *status_msg.read() {
                div {
                    class: if ok {
                        "flex items-center gap-2 rounded-xl border border-emerald-500/25 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300"
                    } else {
                        "flex items-center gap-2 rounded-xl border border-destructive/25 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive"
                    },
                    if ok {
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    } else {
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    }
                    span { "{msg}" }
                }
            }

            // Primary PIN management buttons or inline form
            if active_mode == LockFormMode::None {
                div { class: "flex flex-wrap gap-2",
                    if !config.enabled {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                form_mode.set(LockFormMode::Setup);
                            },
                            "Set Up PIN / Passphrase"
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                privacy_lock::lock_all_scopes();
                                status_msg.set(Some((
                                    true,
                                    "All enabled Privacy Lock scopes are now locked.".to_string(),
                                )));
                            },
                            "Lock Now"
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                form_mode.set(LockFormMode::Change);
                            },
                            "Change PIN / Passphrase"
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl border border-destructive/30 text-destructive hover:bg-destructive/10 text-xs font-medium transition cursor-pointer",
                            onclick: move |_| {
                                status_msg.set(None);
                                clear_inputs();
                                form_mode.set(LockFormMode::Disable);
                            },
                            "Remove Lock"
                        }
                    }
                }
            } else {
                div { class: "space-y-3 p-4 rounded-xl bg-muted/40 border border-border",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-xs font-semibold text-foreground",
                            match active_mode {
                                LockFormMode::Setup => "Create Privacy Lock PIN or Passphrase",
                                LockFormMode::Change => "Change Privacy Lock PIN or Passphrase",
                                LockFormMode::Disable => "Confirm Removal of Privacy Lock",
                                LockFormMode::None => "",
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let next = !*show_inputs.peek();
                                show_inputs.set(next);
                            },
                            if *show_inputs.read() {
                                EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Hide" }
                            } else {
                                EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Show" }
                            }
                        }
                    }

                    if matches!(active_mode, LockFormMode::Change | LockFormMode::Disable) {
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "Current PIN or Passphrase"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: if *show_inputs.read() { "text" } else { "password" },
                                placeholder: "Enter current PIN or passphrase",
                                value: "{current_secret}",
                                disabled: is_busy,
                                oninput: move |evt| current_secret.set(ZeroizeString(evt.value())),
                            }
                        }
                    }

                    if matches!(active_mode, LockFormMode::Setup | LockFormMode::Change) {
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "New PIN or Passphrase (min 4 characters)"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: if *show_inputs.read() { "text" } else { "password" },
                                placeholder: "Enter new PIN or passphrase",
                                value: "{new_secret}",
                                disabled: is_busy,
                                oninput: move |evt| new_secret.set(ZeroizeString(evt.value())),
                            }
                        }
                        div {
                            label { class: "block text-xs font-medium text-foreground mb-1",
                                "Confirm PIN or Passphrase"
                            }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: if *show_inputs.read() { "text" } else { "password" },
                                placeholder: "Re-enter PIN or passphrase",
                                value: "{confirm_secret}",
                                disabled: is_busy,
                                oninput: move |evt| confirm_secret.set(ZeroizeString(evt.value())),
                            }
                        }
                    }

                    div { class: "flex flex-wrap gap-2 pt-1",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs rounded-lg border border-border bg-background hover:bg-accent text-foreground font-medium transition cursor-pointer",
                            disabled: is_busy,
                            onclick: move |_| {
                                clear_inputs();
                                form_mode.set(LockFormMode::None);
                            },
                            "Cancel"
                        }
                        match active_mode {
                            LockFormMode::Setup => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-xs rounded-lg bg-primary hover:bg-primary/90 text-primary-foreground font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: is_busy,
                                    onclick: on_setup,
                                    if is_busy { "Saving..." } else { "Save & Enable Lock" }
                                }
                            },
                            LockFormMode::Change => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-xs rounded-lg bg-primary hover:bg-primary/90 text-primary-foreground font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: is_busy,
                                    onclick: on_change,
                                    if is_busy { "Updating..." } else { "Update PIN / Passphrase" }
                                }
                            },
                            LockFormMode::Disable => rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-xs rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: is_busy,
                                    onclick: on_disable,
                                    if is_busy { "Removing..." } else { "Remove Privacy Lock" }
                                }
                            },
                            LockFormMode::None => rsx! {},
                        }
                    }
                }
            }

            // Granular scope, biometric, and auto-lock settings when enabled
            if config.enabled {
                for remount_key in [*toggle_remount.read()] {
                    div {
                        key: "privacy-lock-controls-{remount_key}",
                        class: "pt-4 border-t border-border/60 space-y-4",
                    if biometric_supported {
                        SettingsToggleRow {
                            title: "Biometric Unlock".to_string(),
                            description: Some(
                                "Allow device biometrics or screen-lock credentials to unlock protected areas."
                                    .to_string(),
                            ),
                            badge: Some("Device".to_string()),
                            checked: config.use_biometrics,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.use_biometrics = v;
                                commit_or_verify_config(next);
                            },
                        }
                    }

                    div { class: "space-y-2.5",
                        div {
                            div { class: "text-sm font-medium text-foreground",
                                "Protected Areas"
                            }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "Each selected area locks independently and requires its own unlock."
                            }
                        }
                        if !config.has_any_scope_enabled() {
                            div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 px-3.5 py-2 text-xs text-amber-700 dark:text-amber-300",
                                "Select at least one protected area below for Privacy Lock to take effect."
                            }
                        }
                        SettingsToggleRow {
                            title: "App Lock".to_string(),
                            description: Some(
                                "Require authentication to open or resume nostr.blue."
                                    .to_string(),
                            ),
                            checked: config.lock_app,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.lock_app = v;
                                commit_or_verify_config(next);
                            },
                        }
                        SettingsToggleRow {
                            title: "Messages".to_string(),
                            description: Some(
                                "Lock private chats and redact Android message notification previews while locked."
                                    .to_string(),
                            ),
                            checked: config.lock_messages,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.lock_messages = v;
                                commit_or_verify_config(next);
                            },
                        }
                        SettingsToggleRow {
                            title: "Wallet".to_string(),
                            description: Some(
                                "Lock built-in wallets, balances, and payment actions."
                                    .to_string(),
                            ),
                            checked: config.lock_wallet,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.lock_wallet = v;
                                commit_or_verify_config(next);
                            },
                        }
                        SettingsToggleRow {
                            title: "Key Backup".to_string(),
                            description: Some(
                                "Require authentication before revealing secret keys (nsec) or recovery phrases."
                                    .to_string(),
                            ),
                            checked: config.lock_key_backup,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.lock_key_backup = v;
                                commit_or_verify_config(next);
                            },
                        }
                    }

                    div { class: "pt-4 border-t border-border/60 space-y-3",
                        SettingsSegmentedRow {
                            title: "Auto-Lock Inactivity Timeout".to_string(),
                            description: Some(
                                "Re-lock protected areas automatically after inactivity, or immediately when switching away."
                                    .to_string(),
                            ),
                            options: vec![
                                SegmentedChoice::new("0", "Immediate"),
                                SegmentedChoice::new("60", "1 min"),
                                SegmentedChoice::new("300", "5 min"),
                                SegmentedChoice::new("900", "15 min"),
                                SegmentedChoice::new("1800", "30 min"),
                            ],
                            selected: timeout_selected.clone(),
                            on_select: move |val: String| {
                                if let Ok(secs) = val.parse::<u64>() {
                                    let mut next =
                                        privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                    next.inactivity_timeout_secs = secs;
                                    commit_or_verify_config(next);
                                }
                            },
                        }

                        SettingsToggleRow {
                            title: "Re-lock on background".to_string(),
                            description: Some(
                                "Immediately lock protected areas and redact notifications whenever nostr.blue moves to the background."
                                    .to_string(),
                            ),
                            checked: config.lock_on_background,
                            on_change: move |v| {
                                let mut next = privacy_lock::PRIVACY_LOCK_CONFIG.peek().clone();
                                next.lock_on_background = v;
                                commit_or_verify_config(next);
                            },
                        }
                    }
                }
                }
            }
        }

        if pending_config_change.read().is_some() {
            Modal {
                open: true,
                size: ModalSize::Sm,
                dismissible: !*verify_busy.read(),
                on_close: move |_| {
                    if !*verify_busy.peek() {
                        cancel_pending_verify();
                    }
                },
                class: "p-6 rounded-2xl space-y-4".to_string(),
                div { class: "flex flex-col items-center text-center space-y-2",
                    div { class: "w-11 h-11 rounded-2xl bg-primary/12 border border-primary/25 text-primary flex items-center justify-center",
                        LockIcon { class: "w-5 h-5".to_string() }
                    }
                    DialogTitle { class: "text-base font-bold text-foreground",
                        "Verify Privacy Lock"
                    }
                    DialogDescription { class: "text-xs text-muted-foreground leading-relaxed",
                        "Authenticate with your current PIN, passphrase, or biometrics before applying this Privacy Lock change."
                    }
                }

                if let Some(ref err_msg) = *verify_error.read() {
                    div {
                        class: "rounded-xl border border-destructive/25 bg-destructive/10 px-3 py-2 text-xs text-destructive",
                        role: "alert",
                        "{err_msg}"
                    }
                }

                div { class: "space-y-2.5",
                    label { class: "block text-xs font-medium text-foreground",
                        "Current PIN or Passphrase"
                    }
                    div { class: "relative",
                        input {
                            class: "w-full px-3.5 py-2.5 pr-11 rounded-xl border border-border bg-background text-foreground text-sm focus:outline-hidden focus:ring-2 focus:ring-primary disabled:opacity-50",
                            r#type: if *verify_show_secret.read() { "text" } else { "password" },
                            placeholder: "Enter current PIN or passphrase",
                            autocomplete: "current-password",
                            autofocus: true,
                            value: "{verify_secret}",
                            disabled: *verify_busy.read(),
                            oninput: move |evt| {
                                verify_secret.set(ZeroizeString(evt.value()));
                                verify_error.set(None);
                            },
                            onkeydown: move |evt: KeyboardEvent| {
                                if evt.key() == Key::Enter {
                                    submit_verify_pin();
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            class: "absolute right-3 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground transition-colors cursor-pointer",
                            aria_label: if *verify_show_secret.read() { "Hide PIN or passphrase" } else { "Show PIN or passphrase" },
                            onclick: move |_| {
                                let next = !*verify_show_secret.peek();
                                verify_show_secret.set(next);
                            },
                            if *verify_show_secret.read() {
                                EyeOffIcon { class: "w-4 h-4".to_string() }
                            } else {
                                EyeIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }

                div { class: "space-y-2 pt-1",
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                        disabled: *verify_busy.read() || verify_secret.read().is_empty(),
                        onclick: move |_| submit_verify_pin(),
                        if *verify_busy.read() {
                            "Verifying..."
                        } else {
                            "Verify & Apply"
                        }
                    }
                    if config.use_biometrics && biometric_supported {
                        button {
                            r#type: "button",
                            class: "w-full inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl border border-border bg-muted/50 hover:bg-accent text-foreground font-medium text-sm transition disabled:opacity-50 cursor-pointer",
                            disabled: *verify_busy.read(),
                            onclick: submit_verify_biometrics,
                            ShieldIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Verify with Biometrics" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground font-medium text-xs transition disabled:opacity-50 cursor-pointer",
                        disabled: *verify_busy.read(),
                        onclick: move |_| cancel_pending_verify(),
                        "Cancel"
                    }
                }
            }
        }

        // WebRTC Call Privacy & Custom ICE Servers (NIP-AC)
        WebRtcCallPrivacyCard {}
    }
}

fn is_valid_ice_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("stuns:") {
        r
    } else if let Some(r) = lower.strip_prefix("stun:") {
        r
    } else if let Some(r) = lower.strip_prefix("turns:") {
        r
    } else if let Some(r) = lower.strip_prefix("turn:") {
        r
    } else {
        return false;
    };
    !rest.trim_start_matches('/').is_empty()
}

fn is_turn_uri(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("turn:") || lower.starts_with("turns:")
}

/// Settings card for WebRTC NIP-AC IP privacy (`force_relay_only` / TURN-only)
/// and custom STUN/TURN ICE server configuration on `/settings/privacy`.
#[component]
pub(super) fn WebRtcCallPrivacyCard() -> Element {
    let settings = settings_store::SETTINGS.read().clone();
    let calls = settings.calls.clone();
    let proxy_active = settings.proxy_url.is_some();
    let has_turn_server = calls
        .custom_ice_servers
        .iter()
        .any(|srv| srv.urls.iter().any(|u| is_turn_uri(u)));

    let mut url_input = use_signal(String::new);
    let mut username_input = use_signal(String::new);
    let mut credential_input = use_signal(String::new);
    let mut show_credential = use_signal(|| false);
    let mut ice_error = use_signal(|| Option::<String>::None);

    let on_add_server = move |_| {
        let raw_urls = url_input.peek().clone();
        let parsed_urls: Vec<String> = raw_urls
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if parsed_urls.is_empty() || !parsed_urls.iter().all(|u| is_valid_ice_uri(u)) {
            ice_error.set(Some(
                "Enter a valid stun:, stuns:, turn:, or turns: URL (comma-separated for multiple)."
                    .to_string(),
            ));
            return;
        }
        if settings_store::SETTINGS.peek().calls.custom_ice_servers.len() >= 12 {
            ice_error.set(Some(
                "Maximum of 12 custom ICE servers reached. Remove one before adding another."
                    .to_string(),
            ));
            return;
        }
        let username = {
            let trimmed = username_input.peek().trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let credential = {
            let trimmed = credential_input.peek().trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let server = CallIceServer {
            urls: parsed_urls,
            username,
            credential,
        };
        ice_error.set(None);
        url_input.set(String::new());
        username_input.set(String::new());
        credential_input.set(String::new());
        spawn(async move {
            settings_store::update_call_preferences(|c| {
                c.custom_ice_servers.push(server);
            })
            .await;
        });
    };

    let server_count = calls.custom_ice_servers.len();

    rsx! {
        SettingsSectionCard {
            title: "WebRTC Call Privacy & ICE Servers".to_string(),
            description: Some(
                "Protect your IP address during peer-to-peer NIP-AC calls and configure custom STUN or TURN relay servers."
                    .to_string(),
            ),
            protocol_tag: Some("NIP-AC".to_string()),
            icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
            tone: if calls.force_relay_only {
                SettingsTone::Emerald
            } else {
                SettingsTone::Cyan
            },
            header_action: Some(rsx! {
                SettingsStatusPill {
                    label: if calls.force_relay_only {
                        "TURN relay only".to_string()
                    } else {
                        "Direct P2P".to_string()
                    },
                    tone: if calls.force_relay_only {
                        SettingsTone::Emerald
                    } else {
                        SettingsTone::Neutral
                    },
                }
            }),

            if proxy_active && !calls.force_relay_only {
                div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 text-xs text-amber-800 dark:text-amber-200 space-y-2.5",
                    div { class: "font-semibold flex items-center gap-1.5",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "WebRTC IP leak warning while SOCKS5 / Tor proxy is active" }
                    }
                    p { class: "leading-relaxed",
                        "Direct peer-to-peer WebRTC media connections bypass SOCKS5/Tor proxies and can reveal your direct IP address to call peers. Enable TURN relay-only mode below and configure a trusted TURN server before placing or answering calls."
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            spawn(async move {
                                settings_store::update_call_preferences(|c| {
                                    c.force_relay_only = true;
                                })
                                .await;
                            });
                        },
                        "Enable TURN Relay-Only Mode"
                    }
                }
            }

            SettingsToggleRow {
                title: "Force TURN relay-only mode (hide IP)".to_string(),
                description: Some(
                    "Forces WebRTC iceTransportPolicy to \"relay\" so peers only see your TURN relay IP. Note: direct P2P WebRTC leaks IP addresses even when a SOCKS5/Tor proxy is configured unless TURN-only mode is active with a TURN server configured below."
                        .to_string(),
                ),
                badge: Some("IP Privacy".to_string()),
                checked: calls.force_relay_only,
                on_change: move |enabled| {
                    spawn(async move {
                        settings_store::update_call_preferences(|c| {
                            c.force_relay_only = enabled;
                        })
                        .await;
                    });
                },
            }

            if calls.force_relay_only && !has_turn_server {
                div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-800 dark:text-amber-200 flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "TURN relay-only mode is enabled, but no custom turn: or turns: server is configured below. Add a TURN server with credentials so calls can connect."
                    }
                }
            }

            // Custom STUN / TURN server list
            div { class: "pt-4 border-t border-border/60 space-y-3",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    div {
                        div { class: "text-sm font-medium text-foreground",
                            "Custom STUN / TURN Servers"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Encrypted inside your NIP-78 preferences. Supports stun:, stuns:, turn:, and turns: endpoints."
                        }
                    }
                    span { class: "text-[11px] font-medium text-muted-foreground tabular-nums",
                        "{server_count} / 12"
                    }
                }

                if calls.custom_ice_servers.is_empty() {
                    div { class: "rounded-xl border border-dashed border-border/80 bg-muted/25 px-3.5 py-3 text-xs text-muted-foreground",
                        "No custom ICE servers configured. Default STUN servers will be used unless TURN relay-only mode is enabled."
                    }
                } else {
                    div { class: "space-y-2",
                        for (idx, srv) in calls.custom_ice_servers.iter().enumerate() {
                            {
                                let urls_display = srv.urls.join(", ");
                                let has_turn = srv.urls.iter().any(|u| is_turn_uri(u));
                                let user_label = srv.username.clone();
                                let has_cred = srv.credential.as_ref().is_some_and(|c| !c.is_empty());
                                rsx! {
                                    div {
                                        key: "ice-{idx}-{urls_display}",
                                        class: "flex items-center justify-between gap-3 px-3.5 py-2.5 rounded-xl bg-muted/35 border border-border/60",
                                        div { class: "min-w-0 flex-1 space-y-0.5",
                                            div { class: "flex items-center gap-2 min-w-0",
                                                span {
                                                    class: if has_turn {
                                                        "px-1.5 py-0.5 rounded-md bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-[10px] font-semibold shrink-0"
                                                    } else {
                                                        "px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground border border-border/60 text-[10px] font-semibold shrink-0"
                                                    },
                                                    if has_turn { "TURN" } else { "STUN" }
                                                }
                                                span { class: "text-xs font-mono text-foreground truncate",
                                                    "{urls_display}"
                                                }
                                            }
                                            if user_label.is_some() || has_cred {
                                                div { class: "text-[11px] text-muted-foreground truncate",
                                                    if let Some(ref u) = user_label {
                                                        "User: {u}"
                                                    }
                                                    if user_label.is_some() && has_cred {
                                                        " · "
                                                    }
                                                    if has_cred {
                                                        "Credential saved"
                                                    }
                                                }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove ICE server",
                                            title: "Remove server",
                                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition shrink-0 cursor-pointer",
                                            onclick: move |_| {
                                                spawn(async move {
                                                    settings_store::update_call_preferences(|c| {
                                                        if idx < c.custom_ice_servers.len() {
                                                            c.custom_ice_servers.remove(idx);
                                                        }
                                                    })
                                                    .await;
                                                });
                                            },
                                            TrashIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Add STUN/TURN server form
                div { class: "space-y-2.5 p-3.5 rounded-xl bg-muted/40 border border-border/70",
                    div { class: "text-xs font-semibold text-foreground",
                        "Add STUN / TURN Server"
                    }
                    if let Some(ref err) = *ice_error.read() {
                        div { class: "flex items-center gap-1.5 text-xs text-destructive",
                            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { "{err}" }
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "block text-[11px] font-medium text-muted-foreground",
                            "Server URL (stun:, stuns:, turn:, or turns:)"
                        }
                        input {
                            r#type: "text",
                            placeholder: "turns:turn.example.org:5349?transport=tcp",
                            class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{url_input}",
                            oninput: move |evt| {
                                url_input.set(evt.value());
                                ice_error.set(None);
                            },
                        }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                        div { class: "space-y-1",
                            label { class: "block text-[11px] font-medium text-muted-foreground",
                                "Username (optional, for TURN)"
                            }
                            input {
                                r#type: "text",
                                placeholder: "TURN username",
                                class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-foreground text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{username_input}",
                                oninput: move |evt| username_input.set(evt.value()),
                            }
                        }
                        div { class: "space-y-1",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "block text-[11px] font-medium text-muted-foreground",
                                    "Credential / Secret (optional)"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*show_credential.peek();
                                        show_credential.set(next);
                                    },
                                    if *show_credential.read() {
                                        EyeOffIcon { class: "w-3 h-3".to_string() }
                                        span { "Hide" }
                                    } else {
                                        EyeIcon { class: "w-3 h-3".to_string() }
                                        span { "Show" }
                                    }
                                }
                            }
                            input {
                                r#type: if *show_credential.read() { "text" } else { "password" },
                                placeholder: "TURN password or token",
                                class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-foreground text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{credential_input}",
                                oninput: move |evt| credential_input.set(evt.value()),
                            }
                        }
                    }
                    div { class: "flex justify-end pt-0.5",
                        button {
                            r#type: "button",
                            disabled: url_input.read().trim().is_empty() || server_count >= 12,
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                            onclick: on_add_server,
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Add ICE Server" }
                        }
                    }
                }
            }
        }
    }
}
