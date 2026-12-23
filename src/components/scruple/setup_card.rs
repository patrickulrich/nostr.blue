//! Setup, Terms Acceptance, and 24-Word Post-Quantum Upgrade Gate for `/scruplewallet`.

use dioxus::prelude::*;

use crate::components::icons::{
    AlertTriangleIcon, KeyIcon, LockIcon, RefreshIcon, ScrupleIcon, ShieldIcon,
};
use crate::components::terms_acceptance_modal::{Terms, TermsAcceptanceModal};
use crate::routes::Route;
use crate::stores::scruple::{self, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::stores::{auth_store, onboarding};

#[component]
pub fn ScrupleSetupCard() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let status = SCRUPLE_WALLET.resolve().status().read().clone();
    let terms = *SCRUPLE_WALLET.resolve().terms_accepted().read();

    let mut show_standalone = use_signal(|| false);
    let mut standalone_phrase = use_signal(String::new);
    let mut standalone_error = use_signal(|| None::<String>);
    let mut saving_standalone = use_signal(|| false);

    if !auth.is_authenticated {
        return rsx! {
            div { class: "max-w-lg mx-auto my-10 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-teal-500/12 border border-teal-500/25 text-teal-600 dark:text-teal-400 flex items-center justify-center",
                    ScrupleIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Sign in to use Scruple Wallet"
                }
                p { class: "text-sm text-muted-foreground leading-relaxed",
                    "Scruple Wallet combines self-custodial L1 on-chain keys and SIP-0002 post-quantum federated eCash derived from your 24-word Funding Recovery Phrase."
                }
                Link {
                    to: Route::Welcome {},
                    class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition",
                    LockIcon { class: "w-4 h-4".to_string() }
                    "Sign In or Create Account"
                }
            }
        };
    }

    if terms != Some(true) {
        return rsx! {
            TermsAcceptanceModal {
                terms: Terms::ScrupleWallet,
                on_accept: move |_| {
                    spawn(async move {
                        let _ = scruple::init_wallet().await;
                    });
                },
            }
        };
    }

    match status {
        ScrupleWalletStatus::Loading => rsx! {
            div { class: "max-w-lg mx-auto my-10 rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                div { class: "w-10 h-10 mx-auto rounded-full border-2 border-teal-500 border-t-transparent animate-spin" }
                h2 { class: "text-base font-semibold text-foreground",
                    "Initializing Scruple Wallet…"
                }
                p { class: "text-xs text-muted-foreground",
                    "Deriving post-quantum SQIsign keys, loading encrypted local vault, and syncing federation & Electrum state."
                }
            }
        },
        ScrupleWalletStatus::Needs24WordUpgrade => rsx! {
            div { class: "max-w-xl mx-auto my-8 rounded-2xl border border-border bg-card p-6 space-y-5",
                div { class: "flex items-start gap-3",
                    div { class: "w-11 h-11 rounded-xl bg-amber-500/12 border border-amber-500/25 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        ShieldIcon { class: "w-6 h-6".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-bold text-foreground",
                            "24-Word Post-Quantum Recovery Phrase Required"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Your account currently uses a legacy 12-word Funds Recovery Phrase. Scruple's post-quantum SQIsign & SIP-0002 key derivation requires 256-bit entropy (24 BIP-39 words)."
                        }
                    }
                }

                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                    div { class: "rounded-xl border border-primary/35 bg-primary/5 p-4 flex flex-col justify-between gap-3",
                        div { class: "space-y-1",
                            span { class: "inline-block text-[10px] font-semibold uppercase tracking-wider px-2 py-0.5 rounded-full bg-primary/15 text-primary",
                                "Recommended"
                            }
                            h3 { class: "text-sm font-semibold text-foreground",
                                "Upgrade Unified Funding Key"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Move to one 24-word phrase for Cashu, Scruple, and future wallets (preserves your existing Mostro identity)."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                            },
                            KeyIcon { class: "w-3.5 h-3.5".to_string() }
                            "Upgrade to 24 Words"
                        }
                    }

                    div { class: "rounded-xl border border-border bg-muted/20 p-4 flex flex-col justify-between gap-3",
                        div { class: "space-y-1",
                            span { class: "inline-block text-[10px] font-semibold uppercase tracking-wider px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                "Alternative"
                            }
                            h3 { class: "text-sm font-semibold text-foreground",
                                "Standalone 24-Word Scruple Phrase"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Keep your legacy 12-word phrase for Cashu and store a separate 24-word recovery phrase just for Scruple."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                let next = !*show_standalone.peek();
                                show_standalone.set(next);
                                standalone_error.set(None);
                            },
                            "Configure Standalone Phrase"
                        }
                    }
                }

                if *show_standalone.read() {
                    div { class: "rounded-xl border border-border bg-muted/20 p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            label { class: "text-xs font-semibold text-foreground",
                                "24-Word Scruple BIP-39 Phrase"
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                onclick: move |_| {
                                    match onboarding::generate_funds_mnemonic() {
                                        Ok(m) => {
                                            standalone_phrase.set(m.to_string());
                                            standalone_error.set(None);
                                        }
                                        Err(e) => standalone_error.set(Some(e)),
                                    }
                                },
                                "Generate Fresh 24 Words"
                            }
                        }
                        textarea {
                            class: "w-full min-h-[84px] p-2.5 rounded-lg border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Paste or generate a 24-word BIP-39 recovery phrase…",
                            value: "{standalone_phrase.read()}",
                            oninput: move |evt| standalone_phrase.set(evt.value()),
                        }
                        if let Some(ref err) = *standalone_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        div { class: "flex items-center justify-between gap-2",
                            p { class: "text-[11px] text-muted-foreground",
                                "Write these 24 words down offline before funding your wallet."
                            }
                            button {
                                r#type: "button",
                                disabled: *saving_standalone.read(),
                                class: "px-3.5 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer shrink-0",
                                onclick: move |_| {
                                    let words = standalone_phrase.peek().clone();
                                    saving_standalone.set(true);
                                    standalone_error.set(None);
                                    spawn(async move {
                                        match onboarding::store_standalone_scruple_mnemonic(&words) {
                                            Ok(()) => {
                                                let _ = scruple::init_wallet().await;
                                            }
                                            Err(e) => {
                                                standalone_error.set(Some(e));
                                            }
                                        }
                                        saving_standalone.set(false);
                                    });
                                },
                                if *saving_standalone.read() { "Initializing…" } else { "Save & Initialize" }
                            }
                        }
                    }
                }
            }
        },
        ScrupleWalletStatus::Error(err) => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-destructive/40 bg-card p-6 space-y-4",
                div { class: "flex items-start gap-3",
                    AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Could not initialize Scruple Wallet"
                        }
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| {
                        spawn(async move {
                            let _ = scruple::init_wallet().await;
                        });
                    },
                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                    "Retry Initialization"
                }
            }
        },
        _ => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-teal-500/12 border border-teal-500/25 text-teal-600 dark:text-teal-400 flex items-center justify-center",
                    ScrupleIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Activate Scruple Wallet"
                }
                p { class: "text-sm text-muted-foreground leading-relaxed",
                    "Dual-layer post-quantum Scruple (℈ / XSL): instant private SIP-0002 eCash plus self-custodial L1 on-chain keys from your 24-word Funding Key."
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| {
                        spawn(async move {
                            let _ = scruple::init_wallet().await;
                        });
                    },
                    "Initialize Scruple Wallet"
                }
            }
        },
    }
}
