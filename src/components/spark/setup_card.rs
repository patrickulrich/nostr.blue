//! Setup, Terms Acceptance, Loading Skeleton, API Key Gate, and Unified vs
//! Standalone Key Onboarding Card for `/sparkwallet`.

use dioxus::prelude::*;
use zeroize::Zeroize;

use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, KeyIcon, LockIcon, RefreshIcon, ShieldIcon,
};
use crate::components::terms_acceptance_modal::{Terms, TermsAcceptanceModal};
use crate::routes::Route;
use crate::stores::spark::{self, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::{auth_store, onboarding};

#[component]
pub fn SparkSetupCard() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let status = SPARK_WALLET.resolve().status().read().clone();
    let terms = *SPARK_WALLET.resolve().terms_accepted().read();

    let mut show_import_key = use_signal(|| false);
    let mut import_words = use_signal(String::new);
    let mut api_key_input = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut action_err = use_signal(|| Option::<String>::None);

    // Zeroize any entered secret material on unmount.
    use_drop(move || {
        if let Ok(mut buf) = import_words.try_write() {
            buf.zeroize();
        }
        if let Ok(mut buf) = api_key_input.try_write() {
            buf.zeroize();
        }
    });

    if !auth.is_authenticated {
        return rsx! {
            div { class: "max-w-lg mx-auto my-10 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center",
                    BoltIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Sign in to use Spark Lightning Wallet"
                }
                p { class: "text-sm text-muted-foreground leading-relaxed",
                    "Self-custodial Bitcoin Layer-2 & Lightning wallet backed by your Unified 24-Word Funding Key (or your own imported phrase), with hosted Lightning Addresses and instant zaps."
                }
                Link {
                    to: Route::Welcome {},
                    class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl bg-orange-600 text-white text-sm font-semibold hover:bg-orange-700 transition",
                    LockIcon { class: "w-4 h-4".to_string() }
                    "Sign In or Create Account"
                }
            }
        };
    }

    if terms != Some(true) {
        return rsx! {
            TermsAcceptanceModal {
                terms: Terms::SparkWallet,
                on_accept: move |_| {
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "spark_terms_init",
                        async move {
                            let _ = spark::init_wallet().await;
                        },
                    );
                },
            }
        };
    }

    match status {
        SparkWalletStatus::Loading => rsx! {
            div { class: "space-y-4 animate-pulse",
                div { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5",
                    div { class: "flex items-start justify-between gap-3",
                        div { class: "space-y-2",
                            div { class: "h-3 w-36 rounded bg-muted" }
                            div { class: "h-9 w-52 rounded-lg bg-muted" }
                            div { class: "h-3 w-28 rounded bg-muted/80" }
                        }
                        div { class: "h-6 w-24 rounded-full bg-muted" }
                    }
                    div { class: "grid grid-cols-3 gap-2",
                        div { class: "h-10 rounded-xl bg-muted/50" }
                        div { class: "h-10 rounded-xl bg-muted/50" }
                        div { class: "h-10 rounded-xl bg-muted/50" }
                    }
                }
                div { class: "flex items-center justify-center gap-2 text-xs text-muted-foreground py-2",
                    div { class: "w-3.5 h-3.5 rounded-full border-2 border-orange-500 border-t-transparent animate-spin" }
                    span { "Connecting self-custodial Spark Lightning wallet…" }
                }
            }
        },
        SparkWalletStatus::NeedsApiKey => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 space-y-4",
                div { class: "flex items-start gap-3",
                    div { class: "w-11 h-11 rounded-xl bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                        KeyIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-bold text-foreground",
                            "Breez Spark API Key Required"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "This build was compiled without an embedded Breez mainnet API key. Enter a personal API key below to connect Spark on this device. It is stored strictly in local secure storage and never synced to Nostr relays."
                        }
                    }
                }
                div { class: "space-y-2",
                    input {
                        r#type: "password",
                        autocomplete: "off",
                        class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                        placeholder: "Paste Breez API key…",
                        value: "{api_key_input.read()}",
                        oninput: move |evt| {
                            api_key_input.set(evt.value());
                            action_err.set(None);
                        },
                    }
                    if let Some(ref err) = *action_err.read() {
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    }
                    button {
                        r#type: "button",
                        disabled: *busy.read() || api_key_input.read().trim().is_empty(),
                        class: "w-full py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let val = api_key_input.peek().clone();
                            busy.set(true);
                            action_err.set(None);
                            spawn(async move {
                                match spark::set_api_key_override(&val).await {
                                    Ok(()) => {
                                        if let Ok(mut buf) = api_key_input.try_write() {
                                            buf.zeroize();
                                        }
                                    }
                                    Err(e) => action_err.set(Some(e)),
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Connecting…" } else { "Save Local API Key & Connect" }
                    }
                }
            }
        },
        SparkWalletStatus::NeedsKey => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 space-y-5",
                div { class: "flex items-start gap-3",
                    div { class: "w-11 h-11 rounded-xl bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                        ShieldIcon { class: "w-6 h-6".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-bold text-foreground",
                            "Set Up Your Spark Wallet Key"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Spark works seamlessly with nostr.blue's Unified 24-Word BIP-39 Funding Key, or you can import your own standalone 12-word or 24-word Spark recovery phrase."
                        }
                    }
                }

                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                        },
                        KeyIcon { class: "w-4 h-4".to_string() }
                        "Use Unified 24-Word Funding Key"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            let next = !*show_import_key.peek();
                            show_import_key.set(next);
                            action_err.set(None);
                        },
                        if *show_import_key.read() { "Hide Import Form" } else { "Import Your Own Key" }
                    }
                    button {
                        r#type: "button",
                        disabled: *busy.read(),
                        class: "inline-flex items-center justify-center gap-1.5 px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(true);
                            action_err.set(None);
                            spawn(async move {
                                if let Err(e) = spark::restore_from_nip78_backup().await {
                                    action_err.set(Some(e));
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Restoring…" } else { "Restore Encrypted Nostr Backup" }
                    }
                }

                if *show_import_key.read() {
                    div { class: "pt-3 border-t border-border/70 space-y-2.5",
                        label { class: "text-xs font-medium text-foreground block",
                            "Standalone 12-word or 24-word BIP-39 recovery phrase"
                        }
                        textarea {
                            class: "w-full h-24 p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground resize-none focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                            placeholder: "word1 word2 word3 …",
                            value: "{import_words.read()}",
                            oninput: move |evt| {
                                import_words.set(evt.value());
                                action_err.set(None);
                            },
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Stored in this device's secure vault and synced via NIP-44 self-encrypted preferences. You can switch or sweep into your Unified Funding Key at any time."
                        }
                        button {
                            r#type: "button",
                            disabled: *busy.read() || import_words.read().trim().is_empty(),
                            class: "w-full py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let phrase = import_words.peek().clone();
                                busy.set(true);
                                action_err.set(None);
                                spawn(async move {
                                    match spark::import_standalone_mnemonic(&phrase).await {
                                        Ok(()) => {
                                            if let Ok(mut buf) = import_words.try_write() {
                                                buf.zeroize();
                                            }
                                            show_import_key.set(false);
                                        }
                                        Err(e) => action_err.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            if *busy.read() { "Importing & Connecting…" } else { "Import & Activate Spark Key" }
                        }
                    }
                }

                if let Some(ref err) = *action_err.read() {
                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive break-words",
                        "{err}"
                    }
                }
            }
        },
        SparkWalletStatus::Error(err) => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-destructive/40 bg-card p-6 space-y-4",
                div { class: "flex items-start gap-3",
                    AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Could not initialize Spark Wallet"
                        }
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            spawn(async move {
                                let _ = spark::init_wallet().await;
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Retry Initialization"
                    }
                    Link {
                        to: Route::SettingsPayments {},
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                        "Payment Settings"
                    }
                }
            }
        },
        _ => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center",
                    BoltIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Activate Spark Lightning Wallet"
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Connect your self-custodial Bitcoin Layer-2 & Lightning wallet for instant zaps, marketplace checkout, hosted Lightning Addresses, and zero-fee Spark transfers."
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| {
                        spawn(async move {
                            let _ = spark::init_wallet().await;
                        });
                    },
                    "Initialize Spark Wallet"
                }
            }
        },
    }
}
