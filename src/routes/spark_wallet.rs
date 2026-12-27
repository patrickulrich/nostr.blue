//! Opt-In Self-Custodial Spark Bitcoin Layer-2 & Lightning Wallet Route (`/sparkwallet?:tab`).
//!
//! 4-tab focused wallet shell built on the Unified 24-Word Funding Key (plus optional
//! standalone imported BIP-39 key) and multi-asset payment architecture:
//! - **Home** · **Send & Receive** · **Activity** · **Settings**
//! - Plus universal QR Scanner modal, live Spark status indicator, and 1-tap sync.

use dioxus::prelude::*;

use crate::components::icons::{BoltIcon, QrCodeIcon, RefreshIcon, SettingsIcon};
use crate::components::spark::{
    SparkActivityTab, SparkBalanceHero, SparkHomeTab, SparkInFlightStrip, SparkPrefillAction,
    SparkQrScanModal, SparkSettingsTab, SparkSetupCard, SparkTransferTab,
};
use crate::components::PublishQueueIndicator;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::spark::{self, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::{auth_store, nostr_client, onboarding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalletTab {
    Home,
    Transfer,
    Activity,
    Settings,
}

impl WalletTab {
    fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("transfer") | Some("send") | Some("receive") => Self::Transfer,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") => Self::Settings,
            _ => Self::Home,
        }
    }

    fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Transfer => Some("transfer".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Transfer => "Send & Receive",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }
}

#[component]
pub fn SparkWallet(tab: Option<String>) -> Element {
    let navigator = use_navigator();
    let active_tab = WalletTab::from_param(tab.as_deref());
    let mut refreshing = use_signal(|| false);
    let mut init_attempted = use_signal(|| false);
    let mut qr_modal_open = use_signal(|| false);
    let mut prefill_action = use_signal(|| Option::<SparkPrefillAction>::None);

    let store = SPARK_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == SparkWalletStatus::Ready;
    let has_sync_err = store.last_sync_error().read().is_some();

    // Auto-initialize once authenticated, signer ready, relays applied, and terms accepted.
    use_effect(move || {
        let funds_schema = *onboarding::FUNDS_SCHEMA_VERSION.read();
        let terms_signal = *SPARK_WALLET.resolve().terms_accepted().read();
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !auth_store::is_authenticated() || !client_ok || !has_signer || !relays_ok {
            return;
        }
        let terms_ok = terms_signal == Some(true) || spark::check_terms_accepted();
        if !terms_ok {
            return;
        }
        let current_status = SPARK_WALLET.resolve().status().peek().clone();
        if matches!(
            current_status,
            SparkWalletStatus::Uninitialized | SparkWalletStatus::NeedsKey
        ) && (!*init_attempted.peek() || funds_schema > 0)
        {
            init_attempted.set(true);
            spawn(async move {
                if let Err(e) = spark::init_wallet().await {
                    log::debug!("Spark wallet init deferred: {e}");
                }
            });
        }
    });

    // Ensure BTC fiat FX prices are fresh when viewing `/sparkwallet`.
    use_effect(move || {
        spawn(async move {
            crate::services::payments::btc_price::ensure_prices_fresh().await;
        });
    });

    let switch_tab = move |next: WalletTab| {
        let _ = navigator.replace(Route::SparkWallet {
            tab: next.as_param(),
        });
    };

    let route_prefill = move |action: SparkPrefillAction| {
        prefill_action.set(Some(action));
        switch_tab(WalletTab::Transfer);
    };

    let (dot_cls, dot_title) = if has_sync_err {
        ("bg-amber-500", "Spark: Sync warning")
    } else if is_ready {
        ("bg-emerald-500", "Spark: Connected")
    } else {
        ("bg-muted-foreground/50", "Spark: Disconnected")
    };

    rsx! {
        div { class: "min-h-dynamic-screen bg-background pb-mobile-shell sm:pb-safe-player",
            // ── Frosted 52px Sticky Header ──
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] max-w-4xl mx-auto px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                            BoltIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Spark Wallet"
                        }
                        if is_ready {
                            span {
                                class: "w-2 h-2 rounded-full shrink-0 {dot_cls}",
                                title: "{dot_title}",
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        if is_ready {
                            button {
                                r#type: "button",
                                aria_label: "Scan Lightning, Spark, or Bitcoin QR code",
                                title: "Scan QR",
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-orange-600 dark:text-orange-400 transition cursor-pointer",
                                onclick: move |_| qr_modal_open.set(true),
                                QrCodeIcon { class: "w-4 h-4".to_string() }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Sync Spark wallet",
                                title: "Sync Spark wallet",
                                disabled: *refreshing.read(),
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    refreshing.set(true);
                                    spawn(async move {
                                        if let Err(e) = spark::sync_wallet().await {
                                            log::warn!("Spark sync_wallet warning: {e}");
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
                            button {
                                r#type: "button",
                                title: "Spark Keys, Lightning Address & Wallet Settings",
                                class: if active_tab == WalletTab::Settings {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-orange-600 text-white text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    if active_tab == WalletTab::Settings {
                                        switch_tab(WalletTab::Home);
                                    } else {
                                        switch_tab(WalletTab::Settings);
                                    }
                                },
                                SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Settings" }
                            }
                        } else {
                            Link {
                                to: Route::SettingsPayments {},
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                                title: "Payments & Wallets Settings",
                                SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Payments" }
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
            }

            main { class: "max-w-4xl mx-auto px-3 sm:px-4 py-5 space-y-5",
                if !is_ready {
                    SparkSetupCard {}
                } else {
                    SparkBalanceHero {
                        on_select_settings: move |_| switch_tab(WalletTab::Settings),
                        on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        on_prefill: route_prefill,
                    }

                    SparkInFlightStrip {}

                    // Clean 4-tab underline bar
                    nav {
                        class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                        role: "tablist",
                        for t in [
                            WalletTab::Home,
                            WalletTab::Transfer,
                            WalletTab::Activity,
                            WalletTab::Settings,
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
                                            "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-orange-500 -mb-px transition whitespace-nowrap cursor-pointer"
                                        } else {
                                            "px-4 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent -mb-px transition whitespace-nowrap cursor-pointer"
                                        },
                                        onclick: move |_| switch_tab(t),
                                        "{t.label()}"
                                    }
                                }
                            }
                        }
                    }

                    match active_tab {
                        WalletTab::Home => rsx! {
                            SparkHomeTab {
                                on_open_activity: move |_| switch_tab(WalletTab::Activity),
                                on_open_settings: move |_| switch_tab(WalletTab::Settings),
                            }
                        },
                        WalletTab::Transfer => rsx! {
                            SparkTransferTab {
                                prefill: prefill_action,
                                on_open_qr_scanner: move |_| qr_modal_open.set(true),
                            }
                        },
                        WalletTab::Activity => rsx! {
                            SparkActivityTab {}
                        },
                        WalletTab::Settings => rsx! {
                            SparkSettingsTab {}
                        },
                    }
                }
            }

            SparkQrScanModal {
                open: qr_modal_open,
                on_close: move |_| qr_modal_open.set(false),
                on_routed: route_prefill,
            }
        }
    }
}
