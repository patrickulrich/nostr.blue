//! Setup, Terms Acceptance, Geometry-Matched Loading Skeleton, and Funding Key Gate for `/bchwallet`.

use dioxus::prelude::*;

use crate::components::icons::{
    AlertTriangleIcon, BchIcon, KeyIcon, LockIcon, RefreshIcon, ShieldIcon,
};
use crate::components::terms_acceptance_modal::{Terms, TermsAcceptanceModal};
use crate::stores::bch::{self, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
use crate::stores::{auth_store, onboarding};

#[component]
pub fn BchSetupCard(
    #[props(default)]
    on_activated: Option<EventHandler<()>>,
) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let status = BCH_WALLET.resolve().status().read().clone();
    let terms = *BCH_WALLET.resolve().terms_accepted().read();

    if !auth.is_authenticated {
        return rsx! {
            div { class: "max-w-lg mx-auto my-10 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-emerald-500/12 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                    BchIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Sign in to use Bitcoin Cash Wallet"
                }
                p { class: "text-sm text-muted-foreground leading-relaxed",
                    "Self-custodial BIP-44 Bitcoin Cash (BCH) wallet derived deterministically from your Funding Recovery Phrase, with sub-cent Nostr tipping and zero platform fees."
                }
                Link {
                    to: crate::route_paths::welcome(),
                    class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl bg-emerald-600 text-white text-sm font-semibold hover:bg-emerald-700 transition",
                    LockIcon { class: "w-4 h-4".to_string() }
                    "Sign In or Create Account"
                }
            }
        };
    }

    if terms != Some(true) {
        return rsx! {
            TermsAcceptanceModal {
                terms: Terms::Bch,
                on_accept: move |_| {
                    if let Some(cb) = on_activated {
                        cb.call(());
                    }
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "bch_terms_init",
                        async move {
                            let _ = bch::init_wallet().await;
                        },
                    );
                },
            }
        };
    }

    match status {
        BchWalletStatus::Loading => rsx! {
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
                    div { class: "w-3.5 h-3.5 rounded-full border-2 border-emerald-500 border-t-transparent animate-spin" }
                    span { "Deriving BIP-44 keys (m/44'/145'/0'/*) and syncing Fulcrum…" }
                }
            }
        },
        BchWalletStatus::NeedsFundingKey => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 space-y-5",
                div { class: "flex items-start gap-3",
                    div { class: "w-11 h-11 rounded-xl bg-emerald-500/12 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                        ShieldIcon { class: "w-6 h-6".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-bold text-foreground",
                            "Set Up Your Funding Recovery Phrase"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Bitcoin Cash derives deterministically from your unified 12-word or 24-word BIP-39 Funding Key (m/44'/145'/0'/*). Generate a fresh 24-word phrase or import an existing one."
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                        },
                        KeyIcon { class: "w-4 h-4".to_string() }
                        "Generate or Import Funding Key"
                    }
                    Link {
                        to: crate::route_paths::settings_payments(),
                        class: "inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition",
                        "Payment Settings"
                    }
                }
            }
        },
        BchWalletStatus::Error(err) => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-destructive/40 bg-card p-6 space-y-4",
                div { class: "flex items-start gap-3",
                    AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Could not initialize Bitcoin Cash Wallet"
                        }
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| {
                        if let Some(cb) = on_activated {
                            cb.call(());
                        }
                        spawn(async move {
                            let _ = bch::init_wallet().await;
                        });
                    },
                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                    "Retry Initialization"
                }
            }
        },
        _ => rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-emerald-500/12 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                    BchIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Activate Bitcoin Cash Wallet"
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Derive your self-custodial Bitcoin Cash HD wallet from your Funding Recovery Phrase and sync live balances over Fulcrum Electrum Cash."
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-sm font-semibold transition cursor-pointer",
                    onclick: move |_| {
                        if let Some(cb) = on_activated {
                            cb.call(());
                        }
                        spawn(async move {
                            let _ = bch::init_wallet().await;
                        });
                    },
                    "Initialize Bitcoin Cash Wallet"
                }
            }
        },
    }
}
