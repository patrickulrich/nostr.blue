//! Code Settings Page
//!
//! User-specific settings for the code section: git identity, default branch,
//! editor preferences (synced via unified NIP-78 `UserPrefsBlob`), notification
//! toggles, GRASP server list (NIP-34 Kind `10317`), NWC wallet, and SSH keys.
use crate::components::code::{CodeHubShell, CodeHubTab, SshKeyManager};
use crate::components::{icons, ApiAuthRequiredState};
use crate::hooks::use_nostr_resource;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::code_store::{load_code_prefs, save_code_prefs, CodePrefsData, CODE_PREFS};
use crate::stores::grasp_servers::{
    get_user_grasp_relays, is_valid_grasp_domain, load_user_grasp_list, publish_user_grasp_list,
    USER_GRASP_RELAYS,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::nwc_store::{self, ConnectionStatus};
use crate::stores::auth_store;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

/// Code Settings page component.
#[component]
pub fn CodeSettings() -> Element {
    let mut settings = use_signal(load_code_prefs);
    let mut save_success = use_signal(|| false);
    let mut save_error = use_signal(|| None::<String>);
    let mut is_saving = use_signal(|| false);
    let banner_guard = use_stale_guard();

    // Sync local form signal when synced NIP-78 CODE_PREFS updates or account changes
    use_effect(move || {
        let _pk = auth_store::AUTH_STATE.read().pubkey.clone();
        let synced = CODE_PREFS.read().clone();
        let resolved = if synced != CodePrefsData::default() {
            synced
        } else {
            load_code_prefs()
        };
        if *settings.peek() != resolved {
            settings.set(resolved);
        }
    });

    // GRASP server list (NIP-34 Kind 10317) state
    let mut grasp_list = use_signal(get_user_grasp_relays);
    let mut new_grasp_url = use_signal(String::new);
    let mut grasp_saving = use_signal(|| false);
    let mut grasp_status = use_signal(|| None::<Result<String, String>>);
    let grasp_resource = use_nostr_resource(move || {
        let pk_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        async move {
            let Some(pk_hex) = pk_opt else {
                return Ok(Vec::new());
            };
            let pk = nostr_sdk::prelude::PublicKey::parse(&pk_hex)
                .map_err(|e| format!("Invalid pubkey: {e}"))?;
            load_user_grasp_list(&pk).await
        }
    });
    use_effect(move || {
        let synced_grasp = USER_GRASP_RELAYS.read().clone();
        if *grasp_list.peek() != synced_grasp {
            grasp_list.set(synced_grasp);
        }
    });

    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let has_signer = *HAS_SIGNER.read();
    if !is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Settings,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to manage code settings, GRASP servers, and SSH keys.".to_string()),
                    back_to: Some(Route::CodeHome {}),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    let handle_save = move |_| {
        if *is_saving.peek() {
            return;
        }
        let data = settings.read().clone();
        is_saving.set(true);
        let gen_id = banner_guard.bump();
        spawn(async move {
            match save_code_prefs(data).await {
                Ok(()) => {
                    save_error.set(None);
                    save_success.set(true);
                    is_saving.set(false);
                    crate::platform::timer::sleep_ms(2500).await;
                    if banner_guard.current() == gen_id {
                        save_success.set(false);
                    }
                }
                Err(e) => {
                    save_success.set(false);
                    save_error.set(Some(e));
                    is_saving.set(false);
                    crate::platform::timer::sleep_ms(3500).await;
                    if banner_guard.current() == gen_id {
                        save_error.set(None);
                    }
                }
            }
        });
    };

    let handle_save_grasp = move |_| {
        if *grasp_saving.peek() || !*HAS_SIGNER.peek() {
            return;
        }
        let relays = grasp_list.read().clone();
        grasp_saving.set(true);
        grasp_status.set(None);
        spawn(async move {
            match publish_user_grasp_list(&relays).await {
                Ok(_) => {
                    grasp_status.set(Some(Ok("GRASP server list published (Kind 10317)".to_string())));
                }
                Err(e) => {
                    grasp_status.set(Some(Err(e)));
                }
            }
            grasp_saving.set(false);
        });
    };

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Settings,
            max_width: "max-w-3xl".to_string(),
            trailing: Some(rsx! {
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition text-xs font-semibold disabled:opacity-50 cursor-pointer",
                    disabled: *is_saving.read(),
                    onclick: handle_save,
                    if *is_saving.read() { "Saving..." } else { "Save Changes" }
                }
            }),
            div { class: "space-y-6",
                if let Some(err) = save_error.read().as_ref() {
                    div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm flex items-center gap-2",
                        icons::XCircleIcon { class: "w-4 h-4".to_string() }
                        "{err}"
                    }
                }
                if *save_success.read() {
                    div { class: "p-4 bg-emerald-500/10 border border-emerald-500/20 rounded-lg text-emerald-700 dark:text-emerald-400 text-sm flex items-center gap-2",
                        icons::CheckCircleIcon { class: "w-4 h-4".to_string() }
                        if has_signer {
                            "Settings saved and synced to Nostr!"
                        } else {
                            "Settings saved locally."
                        }
                    }
                }

                // ── Git Identity ──────────────────────────────
                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    h2 { class: "text-lg font-semibold text-foreground", "Git Identity" }
                    p { class: "text-sm text-muted-foreground",
                        "Display name used for git commit attribution. Leave blank to use your Nostr profile name."
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Display Name" }
                        input {
                            class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "text",
                            placeholder: "e.g. Ada Lovelace",
                            value: "{settings.read().git_display_name}",
                            oninput: move |e| {
                                settings.write().git_display_name = e.value();
                            },
                        }
                    }
                }

                // ── Default Branch ────────────────────────────
                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    h2 { class: "text-lg font-semibold text-foreground", "Default Branch" }
                    p { class: "text-sm text-muted-foreground",
                        "Preferred default branch name when creating new repositories."
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Branch Name" }
                        input {
                            class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "text",
                            placeholder: "main",
                            value: "{settings.read().default_branch}",
                            oninput: move |e| {
                                settings.write().default_branch = e.value();
                            },
                        }
                    }
                }

                // ── Code Editor Preferences ───────────────────
                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    h2 { class: "text-lg font-semibold text-foreground", "Code Viewer" }
                    p { class: "text-sm text-muted-foreground",
                        "Preferences for viewing code in the repository browser (synced across devices)."
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Tab Size" }
                        div { class: "flex gap-2",
                            for size in [2u8, 4, 8] {
                                {
                                    let is_active = settings.read().tab_size == size;
                                    let cls = if is_active {
                                        "px-4 py-2 rounded-lg text-sm font-medium bg-primary text-primary-foreground transition"
                                    } else {
                                        "px-4 py-2 rounded-lg text-sm font-medium bg-muted text-muted-foreground hover:bg-accent transition"
                                    };
                                    rsx! {
                                        button {
                                            key: "{size}",
                                            r#type: "button",
                                            class: cls,
                                            onclick: move |_| {
                                                settings.write().tab_size = size;
                                            },
                                            "{size}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center justify-between",
                        div {
                            span { class: "text-sm font-medium", "Line Wrapping" }
                            p { class: "text-xs text-muted-foreground", "Wrap long lines instead of horizontal scrolling" }
                        }
                        ToggleSwitch {
                            checked: settings.read().line_wrap,
                            on_toggle: move |val: bool| {
                                settings.write().line_wrap = val;
                            },
                        }
                    }
                }

                // ── GRASP Servers (NIP-34 Kind 10317) ─────────
                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        div {
                            h2 { class: "text-lg font-semibold text-foreground", "GRASP Git Servers" }
                            p { class: "text-sm text-muted-foreground",
                                "Your preferred NIP-34 GRASP hosting relays (published as Kind 10317)."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs font-medium bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition disabled:opacity-50 shrink-0",
                            disabled: *grasp_saving.read() || !has_signer,
                            onclick: handle_save_grasp,
                            if *grasp_saving.read() { "Publishing..." } else { "Publish List" }
                        }
                    }
                    if let Some(ref st) = *grasp_status.read() {
                        match st {
                            Ok(msg) => rsx! {
                                p { class: "text-xs text-emerald-700 dark:text-emerald-400", "{msg}" }
                            },
                            Err(err) => rsx! {
                                p { class: "text-xs text-destructive", "{err}" }
                            },
                        }
                    }
                    if grasp_resource.is_loading() && grasp_list.read().is_empty() {
                        p { class: "text-xs text-muted-foreground", "Loading your GRASP servers from relays..." }
                    }
                    div { class: "space-y-2",
                        for relay in grasp_list.read().iter() {
                            {
                                let target = relay.clone();
                                rsx! {
                                    div {
                                        key: "{target}",
                                        class: "flex items-center gap-2 p-2 bg-muted rounded-lg",
                                        span { class: "flex-1 text-sm font-mono truncate", "{target}" }
                                        button {
                                            r#type: "button",
                                            class: "p-1 text-muted-foreground hover:text-destructive rounded transition",
                                            aria_label: "Remove GRASP server",
                                            onclick: move |_| {
                                                grasp_list.write().retain(|r| r != &target);
                                            },
                                            icons::CloseIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "text",
                            placeholder: "wss://relay.ngit.dev",
                            value: "{new_grasp_url}",
                            oninput: move |e| new_grasp_url.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                            disabled: new_grasp_url.read().trim().is_empty(),
                            onclick: move |_| {
                                let raw = new_grasp_url.read().trim().to_string();
                                if let Some(norm) = crate::services::git_hosting::relay_routing::normalize_relay_url(&raw) {
                                    let host = url::Url::parse(&norm).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
                                    if is_valid_grasp_domain(&host) && !grasp_list.read().contains(&norm) {
                                        grasp_list.write().push(norm);
                                        new_grasp_url.set(String::new());
                                        grasp_status.set(None);
                                    } else {
                                        grasp_status.set(Some(Err("Host is not a valid public GRASP relay domain".to_string())));
                                    }
                                } else {
                                    grasp_status.set(Some(Err("Enter a valid public wss:// relay URL".to_string())));
                                }
                            },
                            "Add"
                        }
                    }
                }

                // ── Notification Preferences ──────────────────
                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    h2 { class: "text-lg font-semibold text-foreground", "Notifications" }
                    p { class: "text-sm text-muted-foreground",
                        "Choose which code-related notifications appear in your code inbox."
                    }
                    div { class: "flex items-center justify-between py-2 border-b border-border",
                        div {
                            span { class: "text-sm font-medium", "Issue Notifications" }
                            p { class: "text-xs text-muted-foreground", "New comments and status changes on issues you participate in" }
                        }
                        ToggleSwitch {
                            checked: settings.read().notify_issues,
                            on_toggle: move |val: bool| {
                                settings.write().notify_issues = val;
                            },
                        }
                    }
                    div { class: "flex items-center justify-between py-2 border-b border-border",
                        div {
                            span { class: "text-sm font-medium", "Pull Request Notifications" }
                            p { class: "text-xs text-muted-foreground", "Updates on pull requests you created or are mentioned in" }
                        }
                        ToggleSwitch {
                            checked: settings.read().notify_pull_requests,
                            on_toggle: move |val: bool| {
                                settings.write().notify_pull_requests = val;
                            },
                        }
                    }
                    div { class: "flex items-center justify-between py-2",
                        div {
                            span { class: "text-sm font-medium", "Review Requests" }
                            p { class: "text-xs text-muted-foreground", "When someone submits a review on your pull request" }
                        }
                        ToggleSwitch {
                            checked: settings.read().notify_review_requests,
                            on_toggle: move |val: bool| {
                                settings.write().notify_review_requests = val;
                            },
                        }
                    }
                }

                WalletSection {}

                div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
                    h2 { class: "text-lg font-semibold text-foreground flex items-center gap-2",
                        icons::KeyIcon { class: "w-5 h-5".to_string() }
                        "SSH Keys"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Manage SSH keys for Git push access to repositories."
                    }
                    SshKeyManager {}
                }
            }
        }
    }
}

#[component]
fn WalletSection() -> Element {
    let status = nwc_store::NWC_STATUS.read().clone();
    let balance = *nwc_store::NWC_BALANCE.read();
    let mut nwc_uri = use_signal(String::new);
    let mut connect_error = use_signal(|| None::<String>);
    let mut is_connecting = use_signal(|| false);
    let toast = consume_toast();

    let lightning_address = {
        let auth = auth_store::AUTH_STATE.read();
        if let Some(ref pk) = auth.pubkey {
            crate::stores::profiles::get_cached_profile_tracked(pk).and_then(|p| p.lud16)
        } else {
            None
        }
    };

    let handle_connect = move |_| {
        let uri = nwc_uri.read().clone();
        if uri.trim().is_empty() {
            connect_error.set(Some("Please enter a NWC connection string".to_string()));
            return;
        }
        connect_error.set(None);
        is_connecting.set(true);
        spawn(async move {
            match nwc_store::connect_nwc(&uri, true).await {
                Ok(()) => {
                    nwc_uri.set(String::new());
                    connect_error.set(None);
                }
                Err(e) => {
                    connect_error.set(Some(e));
                }
            }
            is_connecting.set(false);
        });
    };

    let handle_disconnect = move |_| {
        nwc_store::disconnect_nwc(false);
    };

    let handle_refresh = move |_| {
        let toast = toast;
        spawn(async move {
            if let Err(e) = nwc_store::refresh_balance().await {
                log::error!("Failed to refresh balance: {e}");
                toast.error(
                    format!("Failed to refresh balance: {e}"),
                    ToastOptions::new()
                        .duration(Duration::from_secs(5))
                        .permanent(false),
                );
            }
        });
    };

    rsx! {
        div { class: "bg-card border border-border rounded-xl p-4 space-y-4",
            h2 { class: "text-lg font-semibold text-foreground flex items-center gap-2",
                icons::BoltIcon { class: "w-5 h-5".to_string() }
                "Lightning Wallet"
            }
            p { class: "text-sm text-muted-foreground",
                "Connect a Nostr Wallet Connect (NWC) compatible wallet to enable bounty payments and zap distribution."
            }
            div { class: "flex items-center gap-3",
                match &status {
                    ConnectionStatus::Connected => rsx! {
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-emerald-500/10 text-emerald-700 dark:text-emerald-400",
                            span { class: "w-2 h-2 rounded-full bg-emerald-500" }
                            "Connected"
                        }
                    },
                    ConnectionStatus::Connecting => rsx! {
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-amber-500/10 text-amber-700 dark:text-amber-400",
                            span { class: "w-2 h-2 rounded-full bg-amber-500 animate-pulse" }
                            "Connecting..."
                        }
                    },
                    ConnectionStatus::Error(msg) => rsx! {
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-destructive/10 text-destructive",
                            span { class: "w-2 h-2 rounded-full bg-destructive" }
                            "Error: {msg}"
                        }
                    },
                    ConnectionStatus::Disconnected => rsx! {
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground",
                            span { class: "w-2 h-2 rounded-full bg-muted-foreground" }
                            "Not connected"
                        }
                    },
                }
            }
            if matches!(status, ConnectionStatus::Connected) {
                div { class: "p-3 bg-muted rounded-lg space-y-2",
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-muted-foreground", "Balance" }
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-mono font-medium",
                                match balance {
                                    Some(msats) => format!("{} sats", msats / 1000),
                                    None => "Loading...".to_string(),
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-1 hover:bg-accent rounded transition text-muted-foreground hover:text-foreground",
                                title: "Refresh balance",
                                onclick: handle_refresh,
                                icons::RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    if let Some(ref addr) = lightning_address {
                        div { class: "flex items-center justify-between",
                            span { class: "text-sm text-muted-foreground", "Lightning Address" }
                            span { class: "text-sm font-mono", "{addr}" }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 bg-destructive text-destructive-foreground rounded-lg hover:opacity-90 transition text-sm font-medium",
                    onclick: handle_disconnect,
                    "Disconnect Wallet"
                }
            }
            if matches!(status, ConnectionStatus::Disconnected | ConnectionStatus::Error(_)) {
                div { class: "space-y-3",
                    div {
                        label { class: "block text-sm font-medium mb-2", "NWC Connection String" }
                        input {
                            class: "w-full px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "password",
                            placeholder: "nostr+walletconnect://...",
                            value: "{nwc_uri.read()}",
                            oninput: move |e| nwc_uri.set(e.value()),
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Get this from your NWC-compatible wallet (e.g. Alby, Mutiny, Coinos)."
                        }
                    }
                    if let Some(ref err) = *connect_error.read() {
                        p { class: "text-sm text-destructive", "{err}" }
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition text-sm font-medium disabled:opacity-50",
                        disabled: *is_connecting.read(),
                        onclick: handle_connect,
                        if *is_connecting.read() { "Connecting..." } else { "Connect Wallet" }
                    }
                }
            }
        }
    }
}

#[component]
fn ToggleSwitch(checked: bool, on_toggle: EventHandler<bool>) -> Element {
    let bg = if checked { "bg-primary" } else { "bg-muted" };
    let dot_translate = if checked { "translate-x-5" } else { "translate-x-0" };
    rsx! {
        button {
            class: "relative inline-flex h-6 w-11 shrink-0 cursor-pointer rounded-full border-2 border-transparent transition-colors duration-200 ease-in-out focus:outline-hidden focus:ring-2 focus:ring-primary focus:ring-offset-2 {bg}",
            r#type: "button",
            role: "switch",
            aria_checked: "{checked}",
            onclick: move |_| on_toggle.call(!checked),
            span {
                class: "pointer-events-none inline-block h-5 w-5 transform rounded-full bg-white shadow ring-0 transition duration-200 ease-in-out {dot_translate}",
            }
        }
    }
}
