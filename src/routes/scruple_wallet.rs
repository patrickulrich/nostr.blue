//! Flagship Opt-In Dual-Layer Scruple (`℈` / `XSL`) Wallet Route (`/scruplewallet?:tab`).
//!
//! Calm two-pocket architecture:
//! - **Home** · **Spending** (instant SIP-0002 eCash) · **Saving** (self-custodial L1) · **Move** · **Activity**
//! - Plus header-triggered **Settings** view (`Mints · Tips · Network · Restore`)
//! - Universal QR Scanner modal, live Electrum transport dot, and `℈ / gr` unit toggle.

use dioxus::prelude::*;

use crate::components::icons::{QrCodeIcon, RefreshIcon, ScrupleIcon, SettingsIcon};
use crate::components::scruple::{
    ScrupleActivityTab, ScrupleBalanceHero, ScrupleHomeTab, ScrupleMoveTab, ScruplePayCheckoutModal,
    ScruplePrefillAction, ScrupleQrScanModal, ScrupleSavingTab, ScrupleSettingsTab,
    ScrupleSetupCard, ScrupleSpendingTab,
};
use crate::components::PublishQueueIndicator;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::scruple::{
    self, ElectrumTransportMode, ScrupleDisplayUnit, ScrupleWalletStatus,
    ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::{auth_store, nostr_client, onboarding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalletTab {
    Home,
    Spending,
    Saving,
    Move,
    Activity,
    Settings,
}

impl WalletTab {
    fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("spending") | Some("ecash") => Self::Spending,
            Some("saving") | Some("onchain") | Some("l1") => Self::Saving,
            Some("move") | Some("bridge") => Self::Move,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") | Some("mints") | Some("tips") => Self::Settings,
            _ => Self::Home,
        }
    }

    fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Spending => Some("spending".to_string()),
            Self::Saving => Some("saving".to_string()),
            Self::Move => Some("move".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Spending => "Spending",
            Self::Saving => "Saving",
            Self::Move => "Move",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }
}

#[component]
pub fn ScrupleWallet(tab: Option<String>, uri: Option<String>) -> Element {
    let navigator = use_navigator();
    let active_tab = WalletTab::from_param(tab.as_deref());
    let mut refreshing = use_signal(|| false);
    let mut init_attempted = use_signal(|| false);
    let mut qr_modal_open = use_signal(|| false);
    let mut prefill_action = use_signal(|| Option::<ScruplePrefillAction>::None);
    let mut scruplepay_modal_open = use_signal(|| false);
    let mut scruplepay_target = use_signal(|| Option::<(String, String)>::None);
    let mut last_handled_uri = use_signal(|| Option::<String>::None);

    let store = SCRUPLE_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == ScrupleWalletStatus::Ready;
    let unit = store.prefs().read().display_unit;
    let fed_count = store.federations().read().len();
    let transport_mode = *store.electrum_transport_mode().read();

    // Pre-warm the lazy Web Worker WASM STARK prover sidecar when `/scruplewallet` mounts (`P3-1`).
    use_effect(move || {
        scruple::prover::warmup();
    });

    // Auto-initialize once authenticated, relays applied, and terms accepted.
    // Reading `FUNDS_SCHEMA_VERSION` and `terms_accepted` INSIDE `use_effect` ensures
    // accepting terms or upgrading from 12 -> 24 words reactively triggers initialization!
    use_effect(move || {
        let funds_schema = *onboarding::FUNDS_SCHEMA_VERSION.read();
        let terms_signal = *SCRUPLE_WALLET.resolve().terms_accepted().read();
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !auth_store::is_authenticated() || !client_ok || !has_signer || !relays_ok {
            return;
        }
        let terms_ok = terms_signal == Some(true) || scruple::check_terms_accepted();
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
            uri: None,
        });
    };

    let mut route_prefill = move |action: ScruplePrefillAction| {
        if let ScruplePrefillAction::OpenScruplePayCheckout {
            origin,
            invoice_id,
            ..
        } = action
        {
            scruplepay_target.set(Some((origin, invoice_id)));
            scruplepay_modal_open.set(true);
            return;
        }
        let dest = match &action {
            ScruplePrefillAction::OpenSpendingSend
            | ScruplePrefillAction::OpenSpendingReceive
            | ScruplePrefillAction::ReceiveEcashToken(_)
            | ScruplePrefillAction::PayEcashRequest { .. } => WalletTab::Spending,
            ScruplePrefillAction::PayL1Request { .. } => WalletTab::Saving,
            ScruplePrefillAction::OpenMoveDeposit
            | ScruplePrefillAction::OpenMoveWithdraw { .. } => WalletTab::Move,
            ScruplePrefillAction::JoinMintUrl(_) => WalletTab::Settings,
            ScruplePrefillAction::OpenScruplePayCheckout { .. } => WalletTab::Home,
        };
        prefill_action.set(Some(action));
        switch_tab(dest);
    };

    // Handle incoming deep-link URI payloads (e.g. `scruple:`, `scash:`, `scruple-ecash:`
    // forwarded from Android `ACTION_VIEW` intents).
    let deep_link_uri = uri.filter(|s| !s.trim().is_empty());
    use_effect(use_reactive((&deep_link_uri,), move |(incoming_uri,)| {
        let Some(raw) = incoming_uri else {
            return;
        };
        if last_handled_uri.peek().as_deref() == Some(raw.as_str()) {
            return;
        }
        last_handled_uri.set(Some(raw.clone()));
        use nostrblue_protocol::scruple_uri::{parse_scruple_input, ParsedScrupleInput};
        match parse_scruple_input(&raw) {
            Ok(ParsedScrupleInput::EcashToken { raw_token }) => {
                route_prefill(ScruplePrefillAction::ReceiveEcashToken(raw_token));
            }
            Ok(ParsedScrupleInput::EcashPaymentRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            }) => {
                route_prefill(ScruplePrefillAction::PayEcashRequest {
                    fed_id,
                    amount_grains,
                    mint_url,
                    memo,
                });
            }
            Ok(ParsedScrupleInput::L1PaymentRequest {
                address,
                amount_grains,
                memo,
            }) => {
                route_prefill(ScruplePrefillAction::PayL1Request {
                    address,
                    amount_grains,
                    memo,
                });
            }
            Ok(ParsedScrupleInput::ScruplePayCheckoutUrl {
                origin,
                invoice_id,
                raw_url,
            }) => {
                route_prefill(ScruplePrefillAction::OpenScruplePayCheckout {
                    origin,
                    invoice_id,
                    raw_url,
                });
            }
            Ok(ParsedScrupleInput::MintGatewayUrl { url }) => {
                route_prefill(ScruplePrefillAction::JoinMintUrl(url));
            }
            Err(e) => {
                log::warn!("Ignored invalid Scruple deep-link URI: {e}");
            }
        }
    }));

    let (dot_cls, dot_title) = match transport_mode {
        ElectrumTransportMode::LiveWebSocket => ("bg-emerald-500", "Electrum: Live WebSocket"),
        ElectrumTransportMode::LiveWebSocketTor => {
            ("bg-emerald-500", "Electrum: Live WebSocket via Tor/SOCKS5")
        }
        ElectrumTransportMode::HttpPolling => ("bg-amber-500", "Electrum: HTTP Polling"),
        ElectrumTransportMode::ProxiedHttpPolling => {
            ("bg-amber-500", "Electrum: Proxied HTTP Polling")
        }
        ElectrumTransportMode::Offline => ("bg-muted-foreground/50", "Electrum: Offline"),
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
                        div { class: "w-7 h-7 rounded-full bg-teal-500/12 text-teal-600 dark:text-teal-400 flex items-center justify-center shrink-0",
                            ScrupleIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Scruple Wallet"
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
                            // 1-tap XSL <-> grains unit toggle
                            button {
                                r#type: "button",
                                title: "Switch between XSL and grains",
                                class: "px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-[11px] font-mono font-semibold text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let next = match SCRUPLE_WALLET.resolve().prefs().peek().display_unit {
                                        ScrupleDisplayUnit::Xsl => ScrupleDisplayUnit::Grains,
                                        ScrupleDisplayUnit::Grains => ScrupleDisplayUnit::Xsl,
                                    };
                                    scruple::update_scruple_prefs(move |p| p.display_unit = next);
                                },
                                if unit == ScrupleDisplayUnit::Xsl { "℈ XSL" } else { "grains" }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Scan Scruple QR code",
                                title: "Scan QR",
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-teal-600 dark:text-teal-400 transition cursor-pointer",
                                onclick: move |_| qr_modal_open.set(true),
                                QrCodeIcon { class: "w-4 h-4".to_string() }
                            }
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
                            button {
                                r#type: "button",
                                title: "Mints, Nostr Tips & Wallet Settings",
                                class: if active_tab == WalletTab::Settings {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer"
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
                                span { class: "hidden sm:inline tabular-nums", "{fed_count} Mints" }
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
                    ScrupleSetupCard {}
                } else {
                    ScrupleBalanceHero {
                        on_select_spending: move |_| switch_tab(WalletTab::Spending),
                        on_select_saving: move |_| switch_tab(WalletTab::Saving),
                        on_select_settings: move |_| switch_tab(WalletTab::Settings),
                        on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        on_prefill: route_prefill,
                    }

                    // Clean 5-tab underline bar
                    nav {
                        class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                        role: "tablist",
                        for t in [
                            WalletTab::Home,
                            WalletTab::Spending,
                            WalletTab::Saving,
                            WalletTab::Move,
                            WalletTab::Activity,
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
                                            "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-teal-500 -mb-px transition whitespace-nowrap cursor-pointer"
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
                            ScrupleHomeTab {
                                on_open_activity: move |_| switch_tab(WalletTab::Activity),
                                on_open_settings: move |_| switch_tab(WalletTab::Settings),
                            }
                        },
                        WalletTab::Spending => rsx! {
                            ScrupleSpendingTab {
                                prefill: prefill_action,
                                on_open_qr_scanner: move |_| qr_modal_open.set(true),
                            }
                        },
                        WalletTab::Saving => rsx! {
                            ScrupleSavingTab {
                                prefill: prefill_action,
                                on_open_qr_scanner: move |_| qr_modal_open.set(true),
                            }
                        },
                        WalletTab::Move => rsx! {
                            ScrupleMoveTab {
                                prefill: prefill_action,
                            }
                        },
                        WalletTab::Activity => rsx! {
                            ScrupleActivityTab {}
                        },
                        WalletTab::Settings => rsx! {
                            ScrupleSettingsTab {
                                prefill: prefill_action,
                            }
                        },
                    }
                }
            }

            if is_ready {
                ScrupleQrScanModal {
                    open: qr_modal_open,
                    on_close: move |_| qr_modal_open.set(false),
                    on_routed: route_prefill,
                }
                if let Some((ref sp_origin, ref sp_inv)) = *scruplepay_target.read() {
                    ScruplePayCheckoutModal {
                        open: scruplepay_modal_open,
                        origin: sp_origin.clone(),
                        invoice_id: sp_inv.clone(),
                        on_close: move |_| {
                            scruplepay_modal_open.set(false);
                        },
                    }
                }
            }
        }
    }
}
