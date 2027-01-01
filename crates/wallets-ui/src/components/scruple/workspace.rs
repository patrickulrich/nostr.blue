//! Embeddable chrome-free Scruple (`XSL`) dual-layer wallet workspace
//! mounted inside `/wallet?asset=xsl`.
//!
//! `scruple::prover::warmup()` runs strictly inside this workspace so opening
//! `/wallet` Portfolio Overview or Bitcoin never warms the STARK prover worker.

use dioxus::prelude::*;

use super::{
    ScrupleActivityTab, ScrupleBalanceHero, ScrupleHomeTab, ScrupleMoveTab,
    ScruplePayCheckoutModal, ScruplePrefillAction, ScrupleQrScanModal, ScrupleSavingTab,
    ScrupleSettingsTab, ScrupleSetupCard, ScrupleSpendingTab, SubSeedBanner,
};
use crate::components::icons::{RefreshIcon, SettingsIcon};
use crate::stores::scruple::{
    self, ElectrumTransportMode, ScrupleDisplayUnit, ScrupleWalletStatus,
    ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, nostr_client, onboarding};

/// Active tab inside [`ScrupleWalletWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrupleWalletTab {
    #[default]
    Home,
    Spending,
    Saving,
    Move,
    Activity,
    Settings,
}

impl ScrupleWalletTab {
    pub fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("spending") | Some("ecash") => Self::Spending,
            Some("saving") | Some("onchain") | Some("l1") => Self::Saving,
            Some("move") | Some("bridge") => Self::Move,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") | Some("mints") | Some("tips") => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Spending => Some("spending".to_string()),
            Self::Saving => Some("saving".to_string()),
            Self::Move => Some("move".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Spending => "Spending",
            Self::Saving => "Saving",
            Self::Move => "Move",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Home => tr("nav.home"),
            Self::Spending => "Spending".to_string(),
            Self::Saving => "Saving".to_string(),
            Self::Move => "Move".to_string(),
            Self::Activity => tr("wallets.activity"),
            Self::Settings => tr("nav.settings"),
        }
    }
}

#[component]
pub fn ScrupleWalletWorkspace(
    #[props(default)]
    initial_tab: Option<String>,
    #[props(default)]
    uri: Option<String>,
    #[props(default)]
    external_prefill: Option<Signal<Option<ScruplePrefillAction>>>,
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let mut local_tab = use_signal(|| ScrupleWalletTab::from_param(initial_tab.as_deref()));
    let mut qr_modal_open = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let mut just_activated = use_signal(|| false);
    let local_prefill = use_signal(|| Option::<ScruplePrefillAction>::None);
    let mut init_attempted = use_signal(|| false);
    let mut scruplepay_modal_open = use_signal(|| false);
    let mut scruplepay_target = use_signal(|| Option::<(String, String)>::None);
    let mut last_handled_uri = use_signal(|| Option::<String>::None);

    let mut prefill_action = external_prefill.unwrap_or(local_prefill);

    let tab_param = initial_tab.clone();
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != tab_param {
        last_tab_param.set(tab_param.clone());
        local_tab.set(ScrupleWalletTab::from_param(tab_param.as_deref()));
    }

    let active_tab = *local_tab.read();

    let store = SCRUPLE_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == ScrupleWalletStatus::Ready;
    let is_syncing = *syncing.read();
    let display_unit = store.prefs().read().display_unit;
    let fed_count = store.federations().read().len();
    let transport_mode = *store.electrum_transport_mode().read();
    let (transport_dot_cls, transport_label) = match transport_mode {
        ElectrumTransportMode::LiveWebSocket => ("bg-emerald-500", "Live WSS"),
        ElectrumTransportMode::LiveWebSocketTor => ("bg-emerald-500", "WSS via Tor"),
        ElectrumTransportMode::HttpPolling => ("bg-sky-500", "HTTP Polling"),
        ElectrumTransportMode::ProxiedHttpPolling => ("bg-sky-500", "Proxied HTTP"),
        ElectrumTransportMode::Offline => ("bg-muted-foreground/50", "Offline"),
    };

    // Pre-warm the lazy Web Worker WASM STARK prover sidecar ONLY when Scruple mounts.
    use_effect(move || {
        scruple::prover::warmup();
    });

    // Auto-initialize once authenticated, relays applied, and terms accepted.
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

    let mut switch_tab = move |next: ScrupleWalletTab| {
        local_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    };

    let route_prefill = use_callback(move |action: ScruplePrefillAction| {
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
            | ScruplePrefillAction::PayEcashRequest { .. } => ScrupleWalletTab::Spending,
            ScruplePrefillAction::PayL1Request { .. }
            | ScruplePrefillAction::HandleMultisigQr { .. } => ScrupleWalletTab::Saving,
            ScruplePrefillAction::OpenMoveDeposit
            | ScruplePrefillAction::OpenMoveWithdraw { .. } => ScrupleWalletTab::Move,
            ScruplePrefillAction::JoinMintUrl(_)
            | ScruplePrefillAction::ImportSubSeedToken { .. } => ScrupleWalletTab::Settings,
            ScruplePrefillAction::OpenScruplePayCheckout { .. } => ScrupleWalletTab::Home,
        };
        prefill_action.set(Some(action));
        switch_tab(dest);
    });

    // Route external prefill actions coming from `/wallet`'s universal QR scanner or `?uri=`.
    use_effect(move || {
        let Some(mut ext_sig) = external_prefill else {
            return;
        };
        let maybe_action = ext_sig.read().clone();
        let Some(action) = maybe_action else {
            return;
        };
        match action {
            ScruplePrefillAction::OpenScruplePayCheckout {
                origin,
                invoice_id,
                ..
            } => {
                ext_sig.set(None);
                scruplepay_target.set(Some((origin, invoice_id)));
                scruplepay_modal_open.set(true);
            }
            other => {
                let dest = match &other {
                    ScruplePrefillAction::OpenSpendingSend
                    | ScruplePrefillAction::OpenSpendingReceive
                    | ScruplePrefillAction::ReceiveEcashToken(_)
                    | ScruplePrefillAction::PayEcashRequest { .. } => ScrupleWalletTab::Spending,
                    ScruplePrefillAction::PayL1Request { .. }
                    | ScruplePrefillAction::HandleMultisigQr { .. } => ScrupleWalletTab::Saving,
                    ScruplePrefillAction::OpenMoveDeposit
                    | ScruplePrefillAction::OpenMoveWithdraw { .. } => ScrupleWalletTab::Move,
                    ScruplePrefillAction::JoinMintUrl(_)
                    | ScruplePrefillAction::ImportSubSeedToken { .. } => ScrupleWalletTab::Settings,
                    ScruplePrefillAction::OpenScruplePayCheckout { .. } => ScrupleWalletTab::Home,
                };
                if *local_tab.peek() != dest {
                    local_tab.set(dest);
                }
            }
        }
    });

    // Handle incoming deep-link URI payloads (`scruple:`, `scash:`, `scruple-ecash:`).
    let deep_link_uri = uri.filter(|s| !s.trim().is_empty());
    use_effect(use_reactive((&deep_link_uri,), move |(incoming_uri,)| {
        let Some(raw) = incoming_uri else {
            return;
        };
        if last_handled_uri.peek().as_deref() == Some(raw.as_str()) {
            return;
        }
        last_handled_uri.set(Some(raw.clone()));
        use nostrblue_protocol::scruple_uri::{
            parse_scruple_qr_input, ParsedScrupleInput, ParsedScrupleQrInput,
        };
        match parse_scruple_qr_input(&raw) {
            Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::EcashToken { raw_token })) => {
                route_prefill.call(ScruplePrefillAction::ReceiveEcashToken(raw_token));
            }
            Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::EcashPaymentRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            })) => {
                route_prefill.call(ScruplePrefillAction::PayEcashRequest {
                    fed_id,
                    amount_grains,
                    mint_url,
                    memo,
                });
            }
            Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::L1PaymentRequest {
                address,
                amount_grains,
                memo,
            })) => {
                route_prefill.call(ScruplePrefillAction::PayL1Request {
                    address,
                    amount_grains,
                    memo,
                });
            }
            Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::ScruplePayCheckoutUrl {
                origin,
                invoice_id,
                raw_url,
            })) => {
                route_prefill.call(ScruplePrefillAction::OpenScruplePayCheckout {
                    origin,
                    invoice_id,
                    raw_url,
                });
            }
            Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::MintGatewayUrl { url })) => {
                route_prefill.call(ScruplePrefillAction::JoinMintUrl(url));
            }
            Ok(ParsedScrupleQrInput::MultisigQr { raw_payload, kind }) => {
                route_prefill.call(ScruplePrefillAction::HandleMultisigQr { raw_payload, kind });
            }
            Ok(ParsedScrupleQrInput::SubSeedToken { raw_token, .. }) => {
                route_prefill.call(ScruplePrefillAction::ImportSubSeedToken { raw_token });
            }
            Err(e) => {
                log::warn!("Ignored invalid Scruple deep-link URI: {e}");
            }
        }
    }));

    rsx! {
        div { class: "space-y-5",
            if !is_ready {
                ScrupleSetupCard {
                    on_activated: move |_| just_activated.set(true),
                }
            } else {
                // Compact Scruple transport status, unit toggle, mints pill & sync bar
                div { class: "flex flex-wrap items-center justify-between gap-2 text-xs",
                    span {
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card text-muted-foreground font-medium",
                        title: "L1 Electrum transport: {transport_label}",
                        span { class: "w-2 h-2 rounded-full {transport_dot_cls}" }
                        "{transport_label}"
                    }
                    div { class: "flex flex-wrap items-center gap-1.5",
                        button {
                            r#type: "button",
                            title: "Toggle display unit between XSL and grains",
                            class: "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-mono font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let next = match display_unit {
                                    ScrupleDisplayUnit::Xsl => ScrupleDisplayUnit::Grains,
                                    ScrupleDisplayUnit::Grains => ScrupleDisplayUnit::Xsl,
                                };
                                scruple::update_scruple_prefs(move |p| p.display_unit = next);
                            },
                            if display_unit == ScrupleDisplayUnit::Xsl { "XSL" } else { "grains" }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Scruple mints and settings",
                            title: "Mints · Tips · Network · Restore",
                            class: if active_tab == ScrupleWalletTab::Settings {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-teal-500/40 bg-teal-500/12 text-teal-700 dark:text-teal-300 text-xs font-semibold transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| {
                                if active_tab == ScrupleWalletTab::Settings {
                                    switch_tab(ScrupleWalletTab::Home);
                                } else {
                                    switch_tab(ScrupleWalletTab::Settings);
                                }
                            },
                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "{fed_count} Mints" }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Sync Scruple wallet",
                            title: "Sync Scruple wallet",
                            disabled: is_syncing,
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                syncing.set(true);
                                spawn(async move {
                                    let _ = scruple::sync_all().await;
                                    syncing.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if is_syncing {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            if is_syncing { "Syncing…" } else { "Sync" }
                        }
                    }
                }

                SubSeedBanner {
                    on_open_settings: move |_| switch_tab(ScrupleWalletTab::Settings),
                }

                ScrupleBalanceHero {
                    on_select_spending: move |_| switch_tab(ScrupleWalletTab::Spending),
                    on_select_saving: move |_| switch_tab(ScrupleWalletTab::Saving),
                    on_select_settings: move |_| switch_tab(ScrupleWalletTab::Settings),
                    on_open_qr_scanner: move |_| qr_modal_open.set(true),
                    on_prefill: route_prefill,
                }

                // Clean 6-tab underline bar (includes Settings when embedded in `/wallet`)
                nav {
                    class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                    role: "tablist",
                    aria_label: "Scruple wallet tabs",
                    for t in [
                        ScrupleWalletTab::Home,
                        ScrupleWalletTab::Spending,
                        ScrupleWalletTab::Saving,
                        ScrupleWalletTab::Move,
                        ScrupleWalletTab::Activity,
                        ScrupleWalletTab::Settings,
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
                                    {t.display_label()}
                                }
                            }
                        }
                    }
                }

                match active_tab {
                    ScrupleWalletTab::Home => rsx! {
                        ScrupleHomeTab {
                            just_activated: *just_activated.read(),
                            on_open_activity: move |_| switch_tab(ScrupleWalletTab::Activity),
                            on_open_settings: move |_| switch_tab(ScrupleWalletTab::Settings),
                        }
                    },
                    ScrupleWalletTab::Spending => rsx! {
                        ScrupleSpendingTab {
                            prefill: prefill_action,
                            on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        }
                    },
                    ScrupleWalletTab::Saving => rsx! {
                        ScrupleSavingTab {
                            prefill: prefill_action,
                            on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        }
                    },
                    ScrupleWalletTab::Move => rsx! {
                        ScrupleMoveTab {
                            prefill: prefill_action,
                        }
                    },
                    ScrupleWalletTab::Activity => rsx! {
                        ScrupleActivityTab {}
                    },
                    ScrupleWalletTab::Settings => rsx! {
                        ScrupleSettingsTab {
                            prefill: prefill_action,
                        }
                    },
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
