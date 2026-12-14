use crate::platform::storage;
use crate::routes::Route;
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr_sdk::prelude::ToBech32;

#[component]
pub(super) fn render_account_info() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut show_nsec = use_signal(|| false);
    let _show_npub_export = use_signal(|| false);
    #[cfg_attr(not(feature = "web"), allow(unused_mut))]
    let mut copy_status = use_signal(|| None::<String>);
    let mut logout_error = use_signal(|| None::<String>);
    let mut roster = use_signal(crate::stores::account_roster::load_roster);
    let mut switching = use_signal(|| false);
    let mut pow_bits = use_signal(crate::stores::publish_queue::signing::default_pow_difficulty);
    let copy_to_clipboard = move |text: String, label: &str| {
        let label = label.to_string();
        spawn(async move {
            match crate::platform::clipboard::copy_to_clipboard(&text).await {
                Ok(()) => {
                    copy_status.set(Some(format!("{} copied!", label)));
                    crate::platform::timer::sleep_ms(2000).await;
                    copy_status.set(None);
                }
                Err(_) => copy_status.set(Some("Failed to copy".to_string())),
            }
        });
    };
    rsx! {
        div { class: "space-y-4",
            div { class: "p-4 bg-gray-50 dark:bg-gray-700 rounded-lg",
                div { class: "flex items-center justify-between mb-2",
                    p { class: "text-sm font-medium text-gray-600 dark:text-gray-400",
                        "Public Key (npub)"
                    }
                    button {
                        class: "px-3 py-1 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded transition",
                        onclick: move |_| {
                            if let Ok(npub) = auth_store::export_npub() {
                                copy_to_clipboard(npub, "Public key");
                            }
                        },
                        "📋 Copy"
                    }
                }
                if let Some(pubkey) = &auth.pubkey {
                    p { class: "font-mono text-xs text-gray-900 dark:text-white break-all",
                        "{pubkey}"
                    }
                }
            }
            if matches!(auth.login_method, Some(auth_store::LoginMethod::PrivateKey)) {
                div { class: "p-4 bg-yellow-50 dark:bg-yellow-900/20 border-2 border-yellow-300 dark:border-yellow-700 rounded-lg",
                    div { class: "flex items-center justify-between mb-2",
                        p { class: "text-sm font-medium text-yellow-800 dark:text-yellow-300",
                            "⚠️ Private Key (nsec)"
                        }
                        div { class: "flex gap-2",
                            button {
                                class: "px-3 py-1 text-xs bg-yellow-600 hover:bg-yellow-700 text-white rounded transition",
                                onclick: move |_| {
                                    let current = *show_nsec.read();
                                    show_nsec.set(!current);
                                },
                                if *show_nsec.read() {
                                    "👁️ Hide"
                                } else {
                                    "👁️ Show"
                                }
                            }
                            if *show_nsec.read() {
                                button {
                                    class: "px-3 py-1 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded transition",
                                    onclick: move |_| {
                                        if let Ok(nsec) = auth_store::export_nsec() {
                                            copy_to_clipboard(nsec, "Private key");
                                        }
                                    },
                                    "📋 Copy"
                                }
                            }
                        }
                    }
                    if *show_nsec.read() {
                        if let Ok(nsec) = auth_store::export_nsec() {
                            p { class: "font-mono text-xs text-gray-900 dark:text-white break-all",
                                "{nsec}"
                            }
                        }
                    } else {
                        p { class: "text-xs text-yellow-700 dark:text-yellow-400",
                            "Click 'Show' to reveal your private key. Keep it safe!"
                        }
                    }
                    p { class: "text-xs text-yellow-700 dark:text-yellow-400 mt-2",
                        "⚠️ Never share your private key with anyone!"
                    }
                }
            }
            if matches!(auth.login_method, Some(auth_store::LoginMethod::RemoteSigner)) {
                div { class: "p-4 bg-blue-50 dark:bg-blue-900/20 border-2 border-blue-300 dark:border-blue-700 rounded-lg space-y-3",
                    div {
                        div { class: "flex items-center justify-between mb-2",
                            p { class: "text-sm font-medium text-blue-800 dark:text-blue-300",
                                "🔐 Bunker URI"
                            }
                            button {
                                class: "px-3 py-1 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded transition",
                                onclick: move |_| {
                                    if let Ok(uri) = storage::get::<String>("nostr_bunker_uri") {
                                        copy_to_clipboard(uri, "Bunker URI");
                                    }
                                },
                                "📋 Copy"
                            }
                        }
                        if let Ok(uri) = storage::get::<String>("nostr_bunker_uri") {
                            p { class: "font-mono text-xs text-gray-900 dark:text-white break-all",
                                {
                                    if uri.len() > 60 {
                                        format!("{}...{}", &uri[..30], &uri[uri.len() - 25..])
                                    } else {
                                        uri
                                    }
                                }
                            }
                        }
                    }
                    div {
                        div { class: "flex items-center justify-between mb-2",
                            p { class: "text-sm font-medium text-blue-800 dark:text-blue-300",
                                "🔑 App Public Key"
                            }
                            button {
                                class: "px-3 py-1 text-xs bg-blue-600 hover:bg-blue-700 text-white rounded transition",
                                onclick: move |_| {
                                    if let Ok(app_keys_str) = storage::get::<
                                        String,
                                    >("nostr_app_keys") {
                                        if let Ok(keys) = nostr::key::Keys::parse(&app_keys_str) {
                                            let npub = keys.public_key().to_bech32().unwrap();
                                            copy_to_clipboard(npub, "App public key");
                                        }
                                    }
                                },
                                "📋 Copy"
                            }
                        }
                        if let Ok(app_keys_str) = storage::get::<String>("nostr_app_keys") {
                            if let Ok(keys) = nostr::key::Keys::parse(&app_keys_str) {
                                p { class: "font-mono text-xs text-gray-900 dark:text-white break-all",
                                    "{keys.public_key().to_bech32().unwrap()}"
                                }
                            }
                        }
                    }
                    p { class: "text-xs text-blue-700 dark:text-blue-400 mt-2",
                        "ℹ️ Your keys are stored on your remote signing device. The app public key is used to authenticate this app to your signer."
                    }
                }
            }
            div { class: "p-4 bg-gray-50 dark:bg-gray-700 rounded-lg",
                p { class: "text-sm font-medium text-gray-600 dark:text-gray-400 mb-2",
                    "Login Method"
                }
                p { class: "text-gray-900 dark:text-white flex items-center gap-2",
                    match auth_store::get_login_method() {
                        Some(auth_store::LoginMethod::PrivateKey) => "🔑 Private Key (nsec)",
                        Some(auth_store::LoginMethod::ReadOnly) => "👁️ Read-Only (npub)",
                        Some(auth_store::LoginMethod::BrowserExtension) => {
                            "🔌 Browser Extension (NIP-07)"
                        }
                        Some(auth_store::LoginMethod::RemoteSigner) => "🔐 Remote Signer (NIP-46)",
                        #[cfg(feature = "mobile_platform")]
                        Some(auth_store::LoginMethod::AndroidSigner) => "📱 Android Signer (NIP-55)",
                        None => "Unknown",
                    }
                }
            }
            div { class: "p-4 bg-gray-50 dark:bg-gray-700 rounded-lg space-y-2",
                div { class: "flex items-center justify-between",
                    p { class: "text-sm font-medium text-gray-600 dark:text-gray-400",
                        "⛏️ NIP-13 Proof-of-Work Difficulty"
                    }
                    span { class: "text-xs font-mono text-gray-700 dark:text-gray-300",
                        if *pow_bits.read() == 0 {
                            "Off"
                        } else {
                            "{*pow_bits.read()} bits"
                        }
                    }
                }
                input {
                    r#type: "range",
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
                p { class: "text-xs text-gray-500 dark:text-gray-400",
                    "Mines leading zero bits on public notes to resist relay spam filters (auth, drafts, and list events are never mined)."
                }
            }
            if roster.read().len() > 1 {
                div { class: "p-4 bg-gray-50 dark:bg-gray-700 rounded-lg space-y-2",
                    p { class: "text-sm font-medium text-gray-600 dark:text-gray-400",
                        "👥 Saved Accounts"
                    }
                    div { class: "space-y-2",
                        for acct in roster.read().iter().cloned() {
                            {
                                let is_active = auth.pubkey.as_deref() == Some(acct.pubkey_hex.as_str());
                                let pk_switch = acct.pubkey_hex.clone();
                                let pk_remove = acct.pubkey_hex.clone();
                                let label = acct
                                    .display_name
                                    .clone()
                                    .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&acct.pubkey_hex));
                                rsx! {
                                    div {
                                        key: "roster-{acct.pubkey_hex}",
                                        class: "flex items-center justify-between gap-2 rounded-md border border-border bg-background px-3 py-2 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-medium truncate", "{label}" }
                                            p { class: "text-muted-foreground", "{acct.method.label()}" }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            if is_active {
                                                span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary font-medium", "Active" }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    disabled: *switching.read(),
                                                    class: "px-2.5 py-1 rounded bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50",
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
                                                    class: "px-2 py-1 rounded text-muted-foreground hover:text-destructive",
                                                    onclick: move |_| {
                                                        crate::stores::account_roster::remove_account(&pk_remove);
                                                        roster.set(crate::stores::account_roster::load_roster());
                                                    },
                                                    "✕"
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
                div { class: "p-3 bg-green-100 dark:bg-green-900 text-green-800 dark:text-green-200 rounded-lg text-sm text-center",
                    "✅ {status}"
                }
            }
            button {
                class: "w-full px-4 py-3 bg-red-600 hover:bg-red-700 text-white rounded-lg font-medium transition",
                onclick: move |_| {
                    let nav = navigator();
                    spawn(async move {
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
                    });
                },
                "🚪 Logout"
            }
            if let Some(error) = logout_error.read().as_ref() {
                div { class: "rounded-lg bg-red-100 p-3 text-sm text-red-700 dark:bg-red-900/30 dark:text-red-300",
                    "{error}"
                }
            }
        }
    }
}
