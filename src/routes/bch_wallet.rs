//! Opt-In Self-Custodial Bitcoin Cash (`BCH`) Wallet Route (`/bchwallet?:tab`).
//!
//! 4-tab focused wallet shell built on the shared Funding Key & multi-asset payment architecture:
//! - **Home** · **Send & Receive** · **Coins & Activity** · **Settings**
//! - Plus universal QR Scanner modal (CashAddr / BIP-21 / WIF / local CashStamp QR),
//!   live Fulcrum WSS status dot, and 1-tap `BCH / sats` unit toggle.

use dioxus::prelude::*;

use crate::components::bch::{
    BchActivityTab, BchBalanceHero, BchHomeTab, BchInFlightStrip, BchPrefillAction,
    BchQrScanModal, BchSettingsTab, BchSetupCard, BchTransferTab,
};
use crate::components::icons::{BchIcon, QrCodeIcon, RefreshIcon, SettingsIcon};
use crate::components::PublishQueueIndicator;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::bch::{
    self, BchDisplayUnit, BchTransportMode, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET,
};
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
            Some("transfer") | Some("send") | Some("receive") | Some("sweep") => Self::Transfer,
            Some("activity") | Some("coins") | Some("history") => Self::Activity,
            Some("settings") | Some("tips") => Self::Settings,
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
            Self::Activity => "Coins & Activity",
            Self::Settings => "Settings",
        }
    }
}

#[component]
pub fn BchWallet(tab: Option<String>) -> Element {
    let navigator = use_navigator();
    let active_tab = WalletTab::from_param(tab.as_deref());
    let mut refreshing = use_signal(|| false);
    let mut init_attempted = use_signal(|| false);
    let mut qr_modal_open = use_signal(|| false);
    let mut prefill_action = use_signal(|| Option::<BchPrefillAction>::None);

    let store = BCH_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == BchWalletStatus::Ready;
    let unit = store.prefs().read().display_unit;
    let transport_mode = *store.transport_mode().read();

    // Hydrate BCH fiat exchange rates on mount and refresh periodically while /bchwallet is open.
    use_effect(move || {
        spawn(async move {
            loop {
                crate::services::payments::btc_price::ensure_prices_fresh().await;
                crate::platform::timer::sleep_ms(60_000).await;
            }
        });
    });

    // Auto-initialize once authenticated, relays applied, and terms accepted.
    use_effect(move || {
        let funds_schema = *onboarding::FUNDS_SCHEMA_VERSION.read();
        let terms_signal = *BCH_WALLET.resolve().terms_accepted().read();
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !auth_store::is_authenticated() || !client_ok || !has_signer || !relays_ok {
            return;
        }
        let terms_ok = terms_signal == Some(true) || bch::check_terms_accepted();
        if !terms_ok {
            return;
        }
        let current_status = BCH_WALLET.resolve().status().peek().clone();
        if matches!(
            current_status,
            BchWalletStatus::Uninitialized | BchWalletStatus::NeedsFundingKey
        ) && (!*init_attempted.peek() || funds_schema > 0)
        {
            init_attempted.set(true);
            spawn(async move {
                if let Err(e) = bch::init_wallet().await {
                    log::debug!("BCH wallet init deferred: {e}");
                }
            });
        }
    });

    let switch_tab = move |next: WalletTab| {
        let _ = navigator.replace(Route::BchWallet {
            tab: next.as_param(),
        });
    };

    let route_prefill = move |action: BchPrefillAction| {
        prefill_action.set(Some(action));
        switch_tab(WalletTab::Transfer);
    };

    let (dot_cls, dot_title) = match transport_mode {
        BchTransportMode::LiveWebSocket => ("bg-emerald-500", "Fulcrum: Live WebSocket"),
        BchTransportMode::LiveWebSocketTor => {
            ("bg-emerald-500", "Fulcrum: Live WebSocket via Tor/SOCKS5")
        }
        BchTransportMode::Connecting => ("bg-amber-500 animate-pulse", "Fulcrum: Connecting…"),
        BchTransportMode::Offline => ("bg-muted-foreground/50", "Fulcrum: Offline"),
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
                        div { class: "w-7 h-7 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                            BchIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Bitcoin Cash Wallet"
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
                            // 1-tap BCH <-> sats unit toggle
                            button {
                                r#type: "button",
                                title: "Switch between BCH and sats",
                                class: "px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-[11px] font-mono font-semibold text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let next = match BCH_WALLET.resolve().prefs().peek().display_unit {
                                        BchDisplayUnit::Bch => BchDisplayUnit::Sats,
                                        BchDisplayUnit::Sats => BchDisplayUnit::Bch,
                                    };
                                    bch::update_bch_prefs(move |p| p.display_unit = next);
                                },
                                if unit == BchDisplayUnit::Bch { "BCH" } else { "sats" }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Scan Bitcoin Cash QR code",
                                title: "Scan QR",
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-emerald-600 dark:text-emerald-400 transition cursor-pointer",
                                onclick: move |_| qr_modal_open.set(true),
                                QrCodeIcon { class: "w-4 h-4".to_string() }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Sync Bitcoin Cash wallet",
                                title: "Sync Bitcoin Cash wallet",
                                disabled: *refreshing.read(),
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    refreshing.set(true);
                                    spawn(async move {
                                        if let Err(e) = bch::sync_wallet().await {
                                            log::warn!("BCH sync_wallet warning: {e}");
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
                                title: "Nostr Tips, Fulcrum & Wallet Settings",
                                class: if active_tab == WalletTab::Settings {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-emerald-600 text-white text-xs font-semibold transition cursor-pointer"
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
                    BchSetupCard {}
                } else {
                    BchBalanceHero {
                        on_select_settings: move |_| switch_tab(WalletTab::Settings),
                        on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        on_prefill: route_prefill,
                    }

                    BchInFlightStrip {}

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
                                            "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-emerald-500 -mb-px transition whitespace-nowrap cursor-pointer"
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
                            BchHomeTab {
                                on_open_activity: move |_| switch_tab(WalletTab::Activity),
                                on_open_settings: move |_| switch_tab(WalletTab::Settings),
                            }
                        },
                        WalletTab::Transfer => rsx! {
                            BchTransferTab {
                                prefill: prefill_action,
                                on_open_qr_scanner: move |_| qr_modal_open.set(true),
                            }
                        },
                        WalletTab::Activity => rsx! {
                            BchActivityTab {}
                        },
                        WalletTab::Settings => rsx! {
                            BchSettingsTab {}
                        },
                    }
                }
            }

            BchQrScanModal {
                open: qr_modal_open,
                on_close: move |_| qr_modal_open.set(false),
                on_routed: route_prefill,
            }
        }
    }
}
