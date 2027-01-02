//! Embeddable chrome-free Bitcoin Cash (`BCH`) wallet workspace mounted inside
//! `/wallet?asset=bch`.

use dioxus::prelude::*;

use super::{
    BchActivityTab, BchBalanceHero, BchHomeTab, BchInFlightStrip, BchPrefillAction, BchQrScanModal,
    BchSettingsTab, BchSetupCard, BchTransferTab,
};
use crate::components::icons::RefreshIcon;
use crate::stores::bch::{
    self, BchDisplayUnit, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET,
};
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, nostr_client, onboarding};

/// Active tab inside [`BchWalletWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BchWalletTab {
    #[default]
    Home,
    Transfer,
    Activity,
    Settings,
}

impl BchWalletTab {
    pub fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("transfer") | Some("send") | Some("receive") | Some("sweep") => Self::Transfer,
            Some("activity") | Some("coins") | Some("history") => Self::Activity,
            Some("settings") | Some("tips") => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Transfer => Some("transfer".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Transfer => "Send & Receive",
            Self::Activity => "Coins & Activity",
            Self::Settings => "Settings",
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Home => tr("nav.home"),
            Self::Transfer => format!("{} & {}", tr("wallets.send"), tr("wallets.receive")),
            Self::Activity => tr("wallets.activity"),
            Self::Settings => tr("nav.settings"),
        }
    }
}

#[component]
pub fn BchWalletWorkspace(
    #[props(default)]
    initial_tab: Option<String>,
    #[props(default)]
    external_prefill: Option<Signal<Option<BchPrefillAction>>>,
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let mut local_tab = use_signal(|| BchWalletTab::from_param(initial_tab.as_deref()));
    let mut qr_modal_open = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let mut just_activated = use_signal(|| false);
    let local_prefill = use_signal(|| Option::<BchPrefillAction>::None);
    let mut init_attempted = use_signal(|| false);

    let mut prefill_action = external_prefill.unwrap_or(local_prefill);

    let tab_param = initial_tab.clone();
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != tab_param {
        last_tab_param.set(tab_param.clone());
        local_tab.set(BchWalletTab::from_param(tab_param.as_deref()));
    }

    let active_tab = *local_tab.read();

    let store = BCH_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == BchWalletStatus::Ready;
    let is_syncing = *syncing.read();
    let display_unit = store.prefs().read().display_unit;

    // Hydrate BCH fiat exchange rates on mount and refresh periodically while visible.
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

    let has_external_prefill = external_prefill.is_some_and(|s| s.read().is_some());
    if has_external_prefill && active_tab != BchWalletTab::Transfer {
        local_tab.set(BchWalletTab::Transfer);
    }

    let mut switch_tab = move |next: BchWalletTab| {
        local_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    };

    let route_prefill = use_callback(move |action: BchPrefillAction| {
        prefill_action.set(Some(action));
        switch_tab(BchWalletTab::Transfer);
    });

    rsx! {
        div { class: "space-y-5",
            if !is_ready {
                BchSetupCard {
                    on_activated: move |_| just_activated.set(true),
                }
            } else {
                // Compact BCH display-unit & sync toolbar
                div { class: "flex flex-wrap items-center justify-end gap-1.5 text-xs",
                    button {
                        r#type: "button",
                        title: "Toggle display unit between BCH and sats",
                        class: "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-mono font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            let next = match display_unit {
                                BchDisplayUnit::Bch => BchDisplayUnit::Sats,
                                BchDisplayUnit::Sats => BchDisplayUnit::Bch,
                            };
                            bch::update_bch_prefs(move |p| p.display_unit = next);
                        },
                        if display_unit == BchDisplayUnit::Bch { "BCH" } else { "sats" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Sync Bitcoin Cash wallet",
                        title: "Sync Bitcoin Cash wallet",
                        disabled: is_syncing,
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            syncing.set(true);
                            spawn(async move {
                                let _ = bch::sync_wallet().await;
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

                BchBalanceHero {
                    on_select_settings: move |_| switch_tab(BchWalletTab::Settings),
                    on_open_qr_scanner: move |_| qr_modal_open.set(true),
                    on_prefill: route_prefill,
                }

                BchInFlightStrip {}

                // Clean 4-tab underline bar
                nav {
                    class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                    role: "tablist",
                    aria_label: "Bitcoin Cash wallet tabs",
                    for t in [
                        BchWalletTab::Home,
                        BchWalletTab::Transfer,
                        BchWalletTab::Activity,
                        BchWalletTab::Settings,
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
                                    {t.display_label()}
                                }
                            }
                        }
                    }
                }

                match active_tab {
                    BchWalletTab::Home => rsx! {
                        BchHomeTab {
                            just_activated: *just_activated.read(),
                            on_open_activity: move |_| switch_tab(BchWalletTab::Activity),
                            on_open_settings: move |_| switch_tab(BchWalletTab::Settings),
                        }
                    },
                    BchWalletTab::Transfer => rsx! {
                        BchTransferTab {
                            prefill: prefill_action,
                            on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        }
                    },
                    BchWalletTab::Activity => rsx! {
                        BchActivityTab {}
                    },
                    BchWalletTab::Settings => rsx! {
                        BchSettingsTab {}
                    },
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
