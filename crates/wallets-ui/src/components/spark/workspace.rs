//! Embeddable chrome-free Spark Bitcoin Layer-2 & Lightning wallet workspace
//! mounted inside `/wallet?asset=btc&wallet=spark`.

use dioxus::prelude::*;

use super::{
    SparkActivityTab, SparkBalanceHero, SparkHomeTab, SparkInFlightStrip, SparkPrefillAction,
    SparkQrScanModal, SparkSettingsTab, SparkSetupCard, SparkTransferTab,
};
use crate::components::icons::RefreshIcon;
use crate::stores::spark::{self, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, nostr_client, onboarding};

/// Active tab inside [`SparkWalletWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparkWalletTab {
    #[default]
    Home,
    Transfer,
    Activity,
    Settings,
}

impl SparkWalletTab {
    pub fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("transfer") | Some("send") | Some("receive") => Self::Transfer,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") => Self::Settings,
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
            Self::Activity => "Activity",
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
pub fn SparkWalletWorkspace(
    /// Initial tab name (`home`, `transfer`, `activity`, `settings`).
    #[props(default)]
    initial_tab: Option<String>,
    /// Optional external prefill signal (used by `/wallet` universal QR router).
    #[props(default)]
    external_prefill: Option<Signal<Option<SparkPrefillAction>>>,
    /// Optional callback invoked when the user switches tabs (for URL sync).
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let mut local_tab = use_signal(|| SparkWalletTab::from_param(initial_tab.as_deref()));
    let mut qr_modal_open = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let local_prefill = use_signal(|| Option::<SparkPrefillAction>::None);
    let mut init_attempted = use_signal(|| false);

    let mut prefill_action = external_prefill.unwrap_or(local_prefill);

    // Sync initial_tab changes when navigating externally.
    let tab_param = initial_tab.clone();
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != tab_param {
        last_tab_param.set(tab_param.clone());
        local_tab.set(SparkWalletTab::from_param(tab_param.as_deref()));
    }

    let active_tab = *local_tab.read();

    let store = SPARK_WALLET.resolve();
    let status = store.status().read().clone();
    let is_ready = status == SparkWalletStatus::Ready;
    let is_syncing = *syncing.read();
    let last_error = store.last_error().read().clone();
    let (conn_dot_cls, conn_label) = if is_ready && last_error.is_none() {
        ("bg-emerald-500", "Connected")
    } else if is_ready {
        ("bg-amber-500", "Sync warning")
    } else {
        ("bg-muted-foreground/50", "Disconnected")
    };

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

    // Ensure BTC fiat FX prices are fresh when viewing Spark.
    use_effect(move || {
        spawn(async move {
            crate::services::payments::btc_price::ensure_prices_fresh().await;
        });
    });

    // If an external prefill arrives from `/wallet` Universal QR, switch straight to Transfer.
    let has_external_prefill = external_prefill.is_some_and(|s| s.read().is_some());
    if has_external_prefill && active_tab != SparkWalletTab::Transfer {
        local_tab.set(SparkWalletTab::Transfer);
    }

    let mut switch_tab = move |next: SparkWalletTab| {
        local_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    };

    let route_prefill = use_callback(move |action: SparkPrefillAction| {
        prefill_action.set(Some(action));
        switch_tab(SparkWalletTab::Transfer);
    });

    rsx! {
        div { class: "space-y-5",
            if !is_ready {
                SparkSetupCard {}
            } else {
                // Compact Spark connection status & sync bar
                div { class: "flex flex-wrap items-center justify-between gap-2 text-xs",
                    span {
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card text-muted-foreground font-medium",
                        title: "Spark SDK status: {conn_label}",
                        span { class: "w-2 h-2 rounded-full {conn_dot_cls}" }
                        "Spark · {conn_label}"
                    }
                    button {
                        r#type: "button",
                        aria_label: "Sync Spark wallet",
                        title: "Sync Spark wallet",
                        disabled: is_syncing,
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            syncing.set(true);
                            spawn(async move {
                                let _ = spark::sync_wallet().await;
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

                SparkBalanceHero {
                    on_select_settings: move |_| switch_tab(SparkWalletTab::Settings),
                    on_open_qr_scanner: move |_| qr_modal_open.set(true),
                    on_prefill: route_prefill,
                }

                SparkInFlightStrip {}

                // Clean 4-tab underline bar
                nav {
                    class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                    role: "tablist",
                    aria_label: "Spark wallet tabs",
                    for t in [
                        SparkWalletTab::Home,
                        SparkWalletTab::Transfer,
                        SparkWalletTab::Activity,
                        SparkWalletTab::Settings,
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
                                    {t.display_label()}
                                }
                            }
                        }
                    }
                }

                match active_tab {
                    SparkWalletTab::Home => rsx! {
                        SparkHomeTab {
                            on_open_activity: move |_| switch_tab(SparkWalletTab::Activity),
                            on_open_settings: move |_| switch_tab(SparkWalletTab::Settings),
                        }
                    },
                    SparkWalletTab::Transfer => rsx! {
                        SparkTransferTab {
                            prefill: prefill_action,
                            on_open_qr_scanner: move |_| qr_modal_open.set(true),
                        }
                    },
                    SparkWalletTab::Activity => rsx! {
                        SparkActivityTab {}
                    },
                    SparkWalletTab::Settings => rsx! {
                        SparkSettingsTab {}
                    },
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
