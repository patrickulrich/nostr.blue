//! Opt-in Dual-Layer Scruple (`℈` / `XSL`) Wallet Route (`/scruplewallet?:tab`).
//!
//! Combines SIP-0002 Post-Quantum Federated eCash, Scruple L1 On-Chain SQIsign HD keys,
//! 1-click L1 ↔ eCash bridging, and Nostr Scruple Tips (`kind:10022` / `kind:9322`).

use dioxus::prelude::*;

use crate::components::icons::{RefreshIcon, ScrupleIcon, SettingsIcon};
use crate::components::scruple::{
    ScrupleBalanceHero, ScrupleBridgeTab, ScrupleEcashTab, ScrupleOnChainTab, ScrupleSetupCard,
    ScrupleTipsPanel,
};
use crate::components::PublishQueueIndicator;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::scruple::{self, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::stores::{auth_store, nostr_client, onboarding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalletTab {
    Overview,
    Ecash,
    OnChain,
    Bridge,
}

impl WalletTab {
    fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("ecash") => Self::Ecash,
            Some("onchain") | Some("l1") => Self::OnChain,
            Some("bridge") => Self::Bridge,
            _ => Self::Overview,
        }
    }

    fn as_param(self) -> Option<String> {
        match self {
            Self::Overview => None,
            Self::Ecash => Some("ecash".to_string()),
            Self::OnChain => Some("onchain".to_string()),
            Self::Bridge => Some("bridge".to_string()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Ecash => "eCash (SIP-0002)",
            Self::OnChain => "On-Chain (L1)",
            Self::Bridge => "Bridge",
        }
    }
}

#[component]
pub fn ScrupleWallet(tab: Option<String>) -> Element {
    let navigator = use_navigator();
    let active_tab = WalletTab::from_param(tab.as_deref());
    let mut refreshing = use_signal(|| false);
    let mut init_attempted = use_signal(|| false);

    let status = SCRUPLE_WALLET.resolve().status().read().clone();
    let is_ready = status == ScrupleWalletStatus::Ready;
    // Re-trigger initialization automatically if the user upgrades their 12-word phrase in FundsKeyModal.
    let funds_schema = *onboarding::FUNDS_SCHEMA_VERSION.read();

    use_effect(move || {
        let _ = funds_schema;
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !auth_store::is_authenticated() || !client_ok || !has_signer || !relays_ok {
            return;
        }
        let terms_ok = scruple::check_terms_accepted();
        if !terms_ok {
            return;
        }
        let current_status = SCRUPLE_WALLET.resolve().status().peek().clone();
        if matches!(
            current_status,
            ScrupleWalletStatus::Uninitialized | ScrupleWalletStatus::Needs24WordUpgrade
        ) && (!*init_attempted.peek() || funds_schema >= onboarding::FUNDS_SCHEMA_V3)
        {
            init_attempted.set(true);
            spawn(async move {
                if let Err(e) = scruple::init_wallet().await {
                    log::debug!("Scruple wallet init deferred: {e}");
                }
            });
        }
    });

    let switch_tab = move |next: WalletTab| {
        let _ = navigator.replace(Route::ScrupleWallet {
            tab: next.as_param(),
        });
    };

    rsx! {
        div { class: "min-h-dynamic-screen bg-background pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] max-w-4xl mx-auto px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-teal-500/12 text-teal-600 dark:text-teal-400 flex items-center justify-center shrink-0",
                            ScrupleIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Scruple Wallet"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        Link {
                            to: Route::SettingsPayments {},
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                            title: "Payments & Wallets Settings",
                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Payments" }
                        }
                        if is_ready {
                            button {
                                r#type: "button",
                                aria_label: "Sync Scruple wallet",
                                title: "Sync Scruple wallet",
                                disabled: *refreshing.read(),
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    refreshing.set(true);
                                    spawn(async move {
                                        if let Err(e) = scruple::sync_all().await {
                                            log::warn!("Scruple sync_all warning: {e}");
                                        }
                                        refreshing.set(false);
                                    });
                                },
                                RefreshIcon {
                                    class: if *refreshing.read() {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
            }

            main { class: "max-w-4xl mx-auto px-3 sm:px-4 py-5 space-y-5",
                if !is_ready {
                    ScrupleSetupCard {}
                } else {
                    ScrupleBalanceHero {
                        on_open_ecash_tab: move |_| switch_tab(WalletTab::Ecash),
                    }

                    // Tab Bar
                    nav {
                        class: "flex items-center gap-1.5 overflow-x-auto pb-1 border-b border-border/70",
                        role: "tablist",
                        for t in [
                            WalletTab::Overview,
                            WalletTab::Ecash,
                            WalletTab::OnChain,
                            WalletTab::Bridge,
                        ] {
                            {
                                let selected = active_tab == t;
                                rsx! {
                                    button {
                                        key: "{t.label()}",
                                        r#type: "button",
                                        role: "tab",
                                        "aria-selected": selected,
                                        class: if selected {
                                            "px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground transition whitespace-nowrap cursor-pointer"
                                        } else {
                                            "px-3.5 py-2 rounded-xl text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition whitespace-nowrap cursor-pointer"
                                        },
                                        onclick: move |_| switch_tab(t),
                                        "{t.label()}"
                                    }
                                }
                            }
                        }
                    }

                    match active_tab {
                        WalletTab::Overview => rsx! {
                            div { class: "space-y-5",
                                ScrupleTipsPanel {}
                                ScrupleBridgeTab {}
                            }
                        },
                        WalletTab::Ecash => rsx! {
                            ScrupleEcashTab {}
                        },
                        WalletTab::OnChain => rsx! {
                            ScrupleOnChainTab {}
                        },
                        WalletTab::Bridge => rsx! {
                            ScrupleBridgeTab {}
                        },
                    }
                }
            }
        }
    }
}
