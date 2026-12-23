//! Settings page for Mostro P2P exchange integration
//!
//! Lets the user:
//! - See Mostro key status (initialized, trade index, identity pubkey)
//! - Toggle privacy mode (identity == trade key, no reputation)
//! - Export/import the Mostro mnemonic
//! - Configure the Mostro daemon node (pubkey + relays)
//! - Restore session / request trade index from daemon
//! - Reset all Mostro state

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, ArrowsExchangeIcon, BellIcon, CheckCircleIcon,
    ChevronDownIcon, ChevronUpIcon, KeyIcon, RefreshIcon, ShieldIcon, WalletIcon,
};
use crate::components::{ClientInitializing, ConfirmModal, DaemonDiscoveryModal};
use crate::routes::Route;
use crate::stores::mostro::{
    self, admin_keys, MostroKeyState, ADMIN_KEYS, MOSTRO_KEYS, MOSTRO_NODE_CONFIG,
    MOSTRO_PRIVACY_MODE, RESTORE_STATE,
};
use crate::stores::onboarding;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::prelude::*;
use std::time::Duration;

#[derive(Clone, PartialEq)]
enum SettingsKeySnapshot {
    NotInitialized,
    Loading,
    Error(String),
    Ready {
        identity_npub: String,
        trade_index: u32,
    },
}

#[component]
pub fn SettingsMostro() -> Element {
    let key_snapshot = match &*MOSTRO_KEYS.read() {
        MostroKeyState::NotInitialized => SettingsKeySnapshot::NotInitialized,
        MostroKeyState::Loading => SettingsKeySnapshot::Loading,
        MostroKeyState::Error(e) => SettingsKeySnapshot::Error(e.clone()),
        MostroKeyState::Ready(keys) => SettingsKeySnapshot::Ready {
            identity_npub: keys.identity_keys.public_key().to_bech32().unwrap_or_default(),
            trade_index: keys.trade_index,
        },
    };
    let privacy = *MOSTRO_PRIVACY_MODE.read();
    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let admin_npub_snapshot = ADMIN_KEYS
        .read()
        .as_ref()
        .map(|a| a.keys.public_key().to_bech32().unwrap_or_default());
    let p2p_settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.read().clone();
    let _fk_modal_tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
    let has_funds_key = onboarding::load_funds_mnemonic().is_some();

    let mut privacy_saving = use_signal(|| false);
    let mut privacy_error = use_signal(|| Option::<String>::None);
    let mut import_text = use_signal(String::new);
    let mut import_error = use_signal(|| Option::<String>::None);
    let mut importing = use_signal(|| false);
    let mut import_confirm_modal = use_signal(|| false);
    let mut reset_confirm = use_signal(|| false);
    let mut reset_error = use_signal(|| Option::<String>::None);
    let mut prefs_dirty = use_signal(|| false);
    let mut notif_granted = use_signal(crate::stores::mostro::notifications::has_notification_permission);
    let mut scruple_testing = use_signal(|| false);
    let mut scruple_test_result = use_signal(|| Option::<Result<String, String>>::None);
    let mut scruple_open = use_signal(|| {
        p2p_settings.scruple_electrum_url.is_some()
            || p2p_settings.scruple_explorer_url.is_some()
            || p2p_settings.scruple_default_address.is_some()
            || p2p_settings
                .default_fiat_code
                .as_deref()
                .is_some_and(nostrblue_mostro::scruple::is_scruple_currency)
    });
    let mut solver_open = use_signal(|| admin_npub_snapshot.is_some());

    let mut node_pubkey = use_signal(|| {
        node_cfg.as_ref().map(|n| n.pubkey.clone()).unwrap_or_default()
    });
    let mut node_relays = use_signal(|| {
        node_cfg
            .as_ref()
            .map(|n| n.relays.join("\n"))
            .unwrap_or_default()
    });
    let mut node_label = use_signal(|| {
        node_cfg.as_ref().and_then(|n| n.label.clone()).unwrap_or_default()
    });
    let mut node_saving = use_signal(|| false);
    let mut node_error = use_signal(|| Option::<String>::None);

    let mut restore_busy = use_signal(|| false);
    let mut restore_error = use_signal(|| Option::<String>::None);
    let mut lti_busy = use_signal(|| false);
    let mut show_discover_modal = use_signal(|| false);
    let mut clear_confirm = use_signal(|| false);
    let mut clear_busy = use_signal(|| false);
    let mut daemon_switch_confirm = use_signal(|| false);

    // Mnemonic reveal + 30s auto-remask guard.
    let mut mnemonic_revealed = use_signal(|| false);
    let mut mnemonic_reveal_seq = use_signal(|| 0u64);

    // Solver / Admin key management.
    let mut admin_secret_input = use_signal(String::new);
    let mut admin_persist = use_signal(|| false);
    let mut admin_error = use_signal(|| Option::<String>::None);

    use_effect(move || {
        admin_keys::init();
    });

    use_effect(move || {
        let cfg = MOSTRO_NODE_CONFIG.read();
        if let Some(n) = cfg.as_ref() {
            if *node_pubkey.peek() != n.pubkey {
                node_pubkey.set(n.pubkey.clone());
            }
            if *node_relays.peek() != n.relays.join("\n") {
                node_relays.set(n.relays.join("\n"));
            }
            let label = n.label.clone().unwrap_or_default();
            if *node_label.peek() != label {
                node_label.set(label);
            }
        }
    });

    let on_privacy_toggle = move |_| {
        privacy_saving.set(true);
        privacy_error.set(None);
        let target = !*MOSTRO_PRIVACY_MODE.peek();
        spawn(async move {
            if let Err(e) = mostro::set_privacy_mode(target) {
                privacy_error.set(Some(e));
            }
            privacy_saving.set(false);
        });
    };

    let mut do_import_mnemonic = move || {
        let text = import_text.read().clone();
        if text.trim().is_empty() {
            import_error.set(Some("Please paste a mnemonic first.".to_string()));
            return;
        }
        importing.set(true);
        import_error.set(None);
        import_confirm_modal.set(false);
        spawn(async move {
            match mostro::import_mnemonic(&text) {
                Ok(()) => {
                    import_text.set(String::new());
                    // Reset daemon-scoped identity state and immediately hydrate
                    // the newly imported identity from the active daemon.
                    mostro::restore::clear_own_reputation();
                    mostro::restore::reset();
                    mostro::client::restart_monitors_for_daemon_switch().await;
                    let _ = mostro::request_restore().await;
                    let toast = consume_toast();
                    toast.info(
                        "Mnemonic imported".to_string(),
                        ToastOptions::new()
                            .description("Syncing trade history and reputation from daemon…".to_string())
                            .duration(Duration::from_secs(4)),
                    );
                }
                Err(e) => import_error.set(Some(e)),
            }
            importing.set(false);
        });
    };

    let on_import = move |_| {
        if import_text.read().trim().is_empty() {
            import_error.set(Some("Please paste a mnemonic first.".to_string()));
            return;
        }
        import_confirm_modal.set(true);
    };

    let on_reset = move || {
        spawn(async move {
            if let Err(e) = mostro::reset_mostro(true).await {
                reset_error.set(Some(e));
            } else {
                reset_error.set(None);
            }
        });
    };

    let mut do_save_node = move |force_switch: bool| {
        node_saving.set(true);
        node_error.set(None);
        let pk = node_pubkey.read().clone();
        let relays_text = node_relays.read().clone();
        let label = node_label.read().clone();
        spawn(async move {
            let relays: Vec<String> = relays_text
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            let label_opt = if label.trim().is_empty() {
                None
            } else {
                Some(label.trim().to_string())
            };
            match mostro::MostroNodeConfig::new(pk, relays, label_opt) {
                Ok(cfg) => {
                    let prev_pk = MOSTRO_NODE_CONFIG
                        .peek()
                        .as_ref()
                        .map(|n| n.pubkey.clone());
                    let daemon_changed = prev_pk
                        .as_deref()
                        .is_some_and(|prev| !prev.is_empty() && prev != cfg.pubkey);
                    let active_count = mostro::active_trades_for_daemon().len();
                    let unclaimed_bonds = mostro::all_trades_for_daemon()
                        .into_iter()
                        .filter(|t| {
                            t.status.is_terminal() && t.needs_bond_payout && !t.bond_payout_accepted
                        })
                        .count();
                    if daemon_changed && (active_count > 0 || unclaimed_bonds > 0) && !force_switch
                    {
                        daemon_switch_confirm.set(true);
                        node_error.set(Some(format!(
                            "You have {active_count} active trade(s) and {unclaimed_bonds} unclaimed bond payout(s) on the current daemon. Confirm switch below to proceed."
                        )));
                        node_saving.set(false);
                        return;
                    }
                    daemon_switch_confirm.set(false);

                    match mostro::discovery::switch_active_daemon(cfg, None, force_switch).await {
                        Ok(()) => {
                            let toast = consume_toast();
                            toast.info(
                                "Node saved".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(2)),
                            );
                        }
                        Err(e) => node_error.set(Some(e)),
                    }
                }
                Err(e) => node_error.set(Some(e)),
            }
            node_saving.set(false);
        });
    };

    let on_save_node = move |_| {
        do_save_node(false);
    };

    let on_restore_session = move |_| {
        restore_busy.set(true);
        restore_error.set(None);
        spawn(async move {
            match mostro::request_restore().await {
                Ok(()) => {
                    let toast = consume_toast();
                    toast.info(
                        "Session restore requested".to_string(),
                        ToastOptions::new()
                            .description("Waiting for daemon response…".to_string())
                            .duration(Duration::from_secs(3)),
                    );
                }
                Err(e) => {
                    restore_error.set(Some(e));
                }
            }
            restore_busy.set(false);
        });
    };

    let on_request_trade_index = move |_| {
        lti_busy.set(true);
        restore_error.set(None);
        spawn(async move {
            match mostro::request_last_trade_index().await {
                Ok(()) => {
                    let toast = consume_toast();
                    toast.info(
                        "Trade index synced".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    restore_error.set(Some(format!("Trade index request failed: {e}")));
                }
            }
            lti_busy.set(false);
        });
    };

    let mut do_clear_daemon = move || {
        clear_busy.set(true);
        node_error.set(None);
        spawn(async move {
            if let Err(e) = mostro::clear_node_config().await {
                node_error.set(Some(e));
            } else {
                node_pubkey.set(String::new());
                node_relays.set(String::new());
                node_label.set(String::new());
                let toast = consume_toast();
                toast.info(
                    "Daemon cleared".to_string(),
                    ToastOptions::new().duration(Duration::from_secs(2)),
                );
            }
            clear_busy.set(false);
            clear_confirm.set(false);
        });
    };

    let total_active_trade_count = mostro::active_trades().len();
    let active_trade_count = mostro::active_trades_for_daemon().len();
    let unclaimed_bond_count = mostro::all_trades_for_daemon()
        .into_iter()
        .filter(|t| t.status.is_terminal() && t.needs_bond_payout && !t.bond_payout_accepted)
        .count();
    let header_status_badge = if privacy {
        "Privacy Mode".to_string()
    } else if node_cfg.is_some() {
        "Daemon Connected".to_string()
    } else {
        "No Daemon".to_string()
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            if *import_confirm_modal.read() {
                ConfirmModal {
                    title: "Replace Mostro Mnemonic?".to_string(),
                    message: if total_active_trade_count > 0 || unclaimed_bond_count > 0 {
                        format!(
                            "You have {total_active_trade_count} active trade(s) and {unclaimed_bond_count} unclaimed bond payout(s) under your current keys. Replacing your mnemonic will disconnect you from those trades unless you have backed up your current phrase. Continue?"
                        )
                    } else {
                        "Importing a mnemonic replaces your current Mostro trading identity and resets your local trade index. Make sure you have backed up your current recovery phrase first.".to_string()
                    },
                    confirm_text: Some("Replace Mnemonic".to_string()),
                    destructive: true,
                    on_confirm: move |_| do_import_mnemonic(),
                    on_cancel: move |_| import_confirm_modal.set(false),
                }
            }
            if *clear_confirm.read() {
                ConfirmModal {
                    title: "Clear Configured Daemon?".to_string(),
                    message: if active_trade_count > 0 || unclaimed_bond_count > 0 {
                        format!(
                            "You still have {active_trade_count} active trade(s) and {unclaimed_bond_count} unclaimed bond payout(s) on this daemon. Clearing it pauses monitoring until you select a daemon again. Continue?"
                        )
                    } else {
                        "Clear the currently selected Mostro daemon configuration from this device and synced preferences?".to_string()
                    },
                    confirm_text: Some("Clear Daemon".to_string()),
                    destructive: true,
                    on_confirm: move |_| do_clear_daemon(),
                    on_cancel: move |_| clear_confirm.set(false),
                }
            }
            if *show_discover_modal.read() {
                DaemonDiscoveryModal {
                    on_close: move |_| show_discover_modal.set(false),
                    on_daemon_selected: move |_| {
                        let cfg = MOSTRO_NODE_CONFIG.read().clone();
                        if let Some(n) = cfg {
                            node_pubkey.set(n.pubkey.clone());
                            node_relays.set(n.relays.join("\n"));
                            node_label.set(n.label.unwrap_or_default());
                        }
                    },
                }
            }

            // Sticky 52px frosted back-header (aligned with Settings → Payments & Wallets)
            div { class: "sticky top-0 z-20 h-[52px] px-4 flex items-center justify-between gap-3 bg-background/85 backdrop-blur-md border-b border-border/60",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::Settings {},
                        class: "p-1.5 -ml-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                        aria_label: "Back to Settings",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "flex items-center gap-2 min-w-0",
                        ArrowsExchangeIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                        h1 { class: "text-base font-bold text-foreground truncate",
                            "Mostro P2P Settings"
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    span { class: "hidden sm:inline-flex text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-muted-foreground",
                        "{header_status_badge}"
                    }
                    Link {
                        to: Route::MostroHome {},
                        class: "text-xs font-medium px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-foreground transition",
                        "Order Book"
                    }
                }
            }

            div { class: "max-w-3xl mx-auto px-4 py-6",
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else {
                div { class: "space-y-6",
                    // Unified BIP-39 Funding Key & Wallets cross-link banner
                    section { class: "rounded-2xl border border-primary/25 bg-primary/5 p-5 flex flex-wrap items-center justify-between gap-4",
                        div { class: "flex items-start gap-3 min-w-0 flex-1",
                            div { class: "w-9 h-9 rounded-xl bg-primary/15 text-primary flex items-center justify-center shrink-0 mt-0.5",
                                WalletIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                            div { class: "space-y-0.5 min-w-0",
                                div { class: "flex items-center gap-2 flex-wrap",
                                    h2 { class: "text-sm font-semibold text-foreground",
                                        "Unified Funding Key & Payment Wallets"
                                    }
                                    span {
                                        class: if has_funds_key {
                                            "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                        } else {
                                            "text-[11px] font-medium px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                        },
                                        if has_funds_key { "Unified Seed Active" } else { "Not Configured" }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground leading-relaxed",
                                    "One BIP-39 phrase powers Cashu, Mostro trade keys, and Lightning rails. Manage NWC, WebLN, Cashu mints, and seed backups in Payments & Wallets."
                                }
                            }
                        }
                        Link {
                            to: Route::SettingsPayments {},
                            class: "px-3.5 py-2 rounded-xl bg-card border border-border hover:bg-accent text-xs font-semibold text-foreground transition shrink-0",
                            "Payments & Wallets"
                        }
                    }

                    // Key status card
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                        div { class: "flex items-center gap-2",
                            KeyIcon { class: "w-4.5 h-4.5 text-primary shrink-0".to_string() }
                            h2 { class: "text-base font-semibold", "Mostro Identity & Trade Keys" }
                        }
                        match &key_snapshot {
                            SettingsKeySnapshot::NotInitialized => rsx! {
                                div { class: "text-sm text-muted-foreground",
                                    "Keys not yet initialized. They will be generated on first use."
                                }
                            },
                            SettingsKeySnapshot::Loading => rsx! {
                                div { class: "text-sm text-muted-foreground", "Loading..." }
                            },
                            SettingsKeySnapshot::Error(e) => rsx! {
                                div { class: "text-sm text-red-500", "Error: {e}" }
                            },
                            SettingsKeySnapshot::Ready {
                                identity_npub,
                                trade_index,
                            } => rsx! {
                                div { class: "space-y-2 text-sm tabular-nums",
                                    div { class: "flex flex-col sm:flex-row sm:items-center sm:justify-between gap-1",
                                        span { class: "text-muted-foreground text-xs", "Identity pubkey" }
                                        span { class: "font-mono text-xs break-all text-foreground",
                                            "{identity_npub}"
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/60",
                                        span { class: "text-muted-foreground text-xs", "Next trade index" }
                                        span { class: "font-semibold font-mono text-xs px-2 py-0.5 rounded-md bg-muted", "{trade_index}" }
                                    }
                                }
                            },
                        }
                    }

                    // Privacy mode toggle
                    section { class: "p-5 bg-card border border-border rounded-2xl",
                        div { class: "flex items-start justify-between gap-4",
                            div { class: "flex items-start gap-2.5 flex-1",
                                ShieldIcon { class: "w-4.5 h-4.5 text-primary shrink-0 mt-0.5".to_string() }
                                div { class: "space-y-1",
                                    h2 { class: "text-base font-semibold", "Privacy Mode" }
                                    p { class: "text-xs text-muted-foreground leading-relaxed",
                                        "When enabled, your identity and trade keys are the same. You won't build reputation on the order book, but your trades are unlinkable."
                                    }
                                }
                            }
                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                input {
                                    r#type: "checkbox",
                                    class: "sr-only peer",
                                    checked: privacy,
                                    disabled: *privacy_saving.read(),
                                    onchange: on_privacy_toggle,
                                }
                                div { class: "w-11 h-6 bg-muted peer-focus:outline-hidden rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-primary" }
                            }
                        }
                        if let Some(err) = privacy_error.read().as_ref() {
                            p { class: "mt-2 text-xs text-red-500", "{err}" }
                        }
                    }

                    // Node configuration
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-4",
                        div { class: "flex items-start justify-between gap-3 flex-wrap",
                            div { class: "space-y-0.5",
                                h2 { class: "text-base font-semibold", "Active Mostro Daemon" }
                                p { class: "text-xs text-muted-foreground",
                                    "The Mostro daemon you trade with. Discover daemons on the network or configure one manually."
                                }
                            }
                            div { class: "flex gap-2 shrink-0",
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| show_discover_modal.set(true),
                                    "Discover Daemons"
                                }
                                if node_cfg.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 border border-border rounded-xl text-xs text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                                        disabled: *clear_busy.read(),
                                        onclick: move |_| clear_confirm.set(true),
                                        if *clear_busy.read() { "Clearing…" } else { "Clear" }
                                    }
                                }
                            }
                        }
                        div { class: "space-y-3",
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Daemon pubkey (hex or npub)" }
                                input {
                                    class: "w-full mt-1 p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "text",
                                    placeholder: "npub1... or hex",
                                    value: "{node_pubkey}",
                                    oninput: move |e| node_pubkey.set(e.value()),
                                }
                            }
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Relay URLs (one per line)" }
                                textarea {
                                    class: "w-full mt-1 p-2.5 border border-border rounded-xl bg-background text-sm font-mono min-h-20 focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    placeholder: "wss://relay.damus.io\nwss://relay.primal.net",
                                    value: "{node_relays}",
                                    oninput: move |e| node_relays.set(e.value()),
                                }
                            }
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Label (optional)" }
                                input {
                                    class: "w-full mt-1 p-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "text",
                                    placeholder: "Mostro Mainnet",
                                    value: "{node_label}",
                                    oninput: move |e| node_label.set(e.value()),
                                }
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl disabled:opacity-50 text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                                    disabled: *node_saving.read(),
                                    onclick: on_save_node,
                                    if *node_saving.read() { "Saving…" } else { "Save Node Config" }
                                }
                                if node_cfg.is_some() {
                                    Link {
                                        to: Route::MostroNodeInfo {},
                                        class: "px-3.5 py-2 border border-border rounded-xl text-xs font-medium hover:bg-accent transition",
                                        "View Full Node Info"
                                    }
                                }
                                if *daemon_switch_confirm.read() {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-amber-600 hover:bg-amber-700 text-white rounded-xl text-sm font-medium disabled:opacity-50 cursor-pointer",
                                        disabled: *node_saving.read(),
                                        onclick: move |_| do_save_node(true),
                                        "Switch Anyway"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 border border-border rounded-xl text-sm cursor-pointer",
                                        onclick: move |_| {
                                            daemon_switch_confirm.set(false);
                                            node_error.set(None);
                                        },
                                        "Cancel"
                                    }
                                }
                            }
                            if let Some(err) = node_error.read().as_ref() {
                                p { class: "text-xs text-red-500", "{err}" }
                            }
                        }
                    }

                    // Daemon Capabilities summary card
                    if let Some(cfg) = node_cfg.as_ref() {
                        section { class: "p-5 bg-card border border-border rounded-2xl",
                            div { class: "flex items-center justify-between gap-2 mb-3 flex-wrap",
                                h2 { class: "text-base font-semibold", "Daemon Capabilities" }
                                crate::components::mostro::daemon_health_badge::DaemonHealthBadge {
                                    daemon_pubkey: cfg.pubkey.clone(),
                                }
                            }
                            if let Some(health) = crate::stores::mostro::health_store::get_health(&cfg.pubkey) {
                                div { class: "p-3 mb-3 rounded-lg bg-muted/40 border border-border/70",
                                    crate::components::mostro::daemon_health_badge::DaemonHealthDetails {
                                        health,
                                    }
                                }
                            }
                            div { class: "space-y-2 text-sm",
                                // Maintenance status banner (mostro 0.20.5).
                                if cfg.maintenance_mode {
                                    div { class: "p-2.5 rounded-lg border border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-xs font-medium",
                                        "Maintenance mode active — new orders and taking are temporarily paused by this daemon."
                                    }
                                }
                                // Wire transport (protocol_version).
                                div { class: "flex justify-between",
                                    span { class: "text-muted-foreground", "Transport" }
                                    span {
                                        class: "font-medium",
                                        match cfg.protocol_version {
                                            2 => "NIP-44 direct (v2)",
                                            _ => "Gift-wrap (v1)",
                                        }
                                    }
                                }
                                if let Some(escrow) = &cfg.escrow_mode {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Escrow mode" }
                                        span { class: "font-medium capitalize", "{escrow}" }
                                    }
                                }
                                if !cfg.lnd_networks.is_empty() {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Lightning network" }
                                        span { class: "font-medium", {cfg.lnd_networks.join(", ")} }
                                    }
                                }
                                if let Some(hours) = cfg.expiration_hours {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Order expiration" }
                                        span { "{hours}h" }
                                    }
                                }
                                if cfg.serbero.is_some() {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Serbero verification" }
                                        span { class: "font-medium text-emerald-600 dark:text-emerald-400", "Enabled" }
                                    }
                                }
                                // Bond policy section.
                                if cfg.bond_enabled {
                                    div { class: "pt-2 mt-2 border-t border-border/50",
                                        p { class: "text-xs font-semibold text-muted-foreground uppercase mb-2",
                                            "Anti-Abuse Bond"
                                        }
                                        div { class: "space-y-1.5",
                                            if let Some(apply) = &cfg.bond_apply_to {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Applies to" }
                                                    span { "{apply}" }
                                                }
                                            }
                                            if let Some(pct) = cfg.bond_amount_pct {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Amount" }
                                                    span { {format!("{:.2}% of order", pct * 100.0)} }
                                                }
                                            }
                                            if let Some(base) = cfg.bond_base_amount_sats {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Minimum" }
                                                    span { "{base} sats" }
                                                }
                                            }
                                            if let Some(slash_timeout) = cfg.bond_slash_on_waiting_timeout {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Slash on timeout" }
                                                    span {
                                                        if slash_timeout { "Yes" } else { "No" }
                                                    }
                                                }
                                            }
                                            if let Some(share) = cfg.bond_slash_node_share_pct {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Node share" }
                                                    span { {format!("{:.0}%", share * 100.0)} }
                                                }
                                            }
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Claim window" }
                                                span { {format!("{} days", cfg.bond_payout_claim_window_days)} }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "flex justify-between text-muted-foreground",
                                        span { "Anti-abuse bonds" }
                                        span { "Disabled" }
                                    }
                                }
                                // Trade limits.
                                if let (Some(min), Some(max)) = (cfg.min_order_amount, cfg.max_order_amount) {
                                    div { class: "flex justify-between pt-2 mt-2 border-t border-border/50",
                                        span { class: "text-muted-foreground", "Order range" }
                                        span { "{min}–{max} sats" }
                                    }
                                }
                                if !cfg.fiat_currencies_accepted.is_empty() {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Currencies" }
                                        span { {cfg.fiat_currencies_accepted.join(", ")} }
                                    }
                                }
                                if let Some(fee) = cfg.fee {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Fee" }
                                        span { {format!("{:.2}%", fee * 100.0)} }
                                    }
                                }
                                if cfg.pow > 0 {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Required PoW" }
                                        span { {format!("{} bits", cfg.pow)} }
                                    }
                                }
                                if let Some(fc_pow) = cfg.pow_first_contact.filter(|&p| p > cfg.pow) {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "First-contact PoW" }
                                        span { "{fc_pow} bits" }
                                    }
                                }
                                if cfg.is_cashu_escrow() {
                                    {
                                        let mints = cfg.all_cashu_mint_urls();
                                        let mint_text = if mints.is_empty() {
                                            "Any Cashu mint".to_string()
                                        } else {
                                            mints.join(", ")
                                        };
                                        rsx! {
                                            div { class: "flex justify-between gap-2",
                                                span { class: "text-muted-foreground shrink-0", "Cashu Mints" }
                                                span { class: "text-right font-mono text-xs break-all", "{mint_text}" }
                                            }
                                            if let Some(days) = cfg.cashu_escrow_locktime_days {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Cashu Locktime" }
                                                    span { "{days} day(s)" }
                                                }
                                            }
                                        }
                                    }
                                }
                                if cfg.is_legacy_v1() {
                                    p { class: "text-xs text-red-500 pt-1",
                                        "Warning: this daemon advertises legacy protocol v1 (NIP-59), which is incompatible with protocol v2."
                                    }
                                }
                            }
                        }
                    }

                    // Portable Reputation (mostro v0.20.5)
                    crate::components::mostro::reputation_portability_card::ReputationPortabilityCard {}

                    // Session management
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                        div { class: "flex items-center gap-2",
                            RefreshIcon { class: "w-4.5 h-4.5 text-primary shrink-0".to_string() }
                            h2 { class: "text-base font-semibold", "Session & Recovery" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Restore active orders and disputes from the daemon, or sync your last trade index."
                        }
                        div { class: "flex items-center gap-2 flex-wrap",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl disabled:opacity-50 text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                                disabled: *restore_busy.read() || mostro::is_restore_in_progress(),
                                onclick: on_restore_session,
                                if *restore_busy.read() || mostro::is_restore_in_progress() {
                                    "Restoring…"
                                } else {
                                    "Restore Session"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 border border-border rounded-xl text-sm hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                                disabled: *lti_busy.read(),
                                onclick: on_request_trade_index,
                                if *lti_busy.read() { "Syncing…" } else { "Request Trade Index" }
                            }
                            {
                                let rs = RESTORE_STATE.read().clone();
                                match rs.stage {
                                    mostro::RestoreStage::Done => rsx! {
                                        span { class: "inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400",
                                            CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Restored {rs.restored_count} trade(s)"
                                        }
                                    },
                                    mostro::RestoreStage::Failed => rsx! {
                                        span { class: "text-xs text-red-500",
                                            {rs.last_error.unwrap_or_else(|| "Restore failed".to_string())}
                                        }
                                    },
                                    _ => rsx! {},
                                }
                            }
                        }
                        if let Some(err) = restore_error.read().as_ref() {
                            p { class: "text-xs text-red-500", "{err}" }
                        }
                    }

                    // Mnemonic import
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                        h2 { class: "text-base font-semibold", "Import Mostro Mnemonic" }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Paste a 12 or 24-word BIP-39 mnemonic from another device to sync. This replaces your current Mostro trading identity and resets the local trade index."
                        }
                        textarea {
                            class: "w-full p-2.5 border border-border rounded-xl bg-background text-foreground text-sm font-mono min-h-20 focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "word1 word2 word3 ...",
                            value: "{import_text}",
                            oninput: move |e| import_text.set(e.value()),
                        }
                        div { class: "flex items-center gap-3",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                disabled: *importing.read(),
                                onclick: on_import,
                                if *importing.read() { "Importing…" } else { "Import" }
                            }
                            if let Some(err) = import_error.read().as_ref() {
                                span { class: "text-xs text-red-500", "{err}" }
                            }
                        }
                    }

                    // Export (masked behind click-to-reveal + 30s auto-remask)
                    if matches!(key_snapshot, SettingsKeySnapshot::Ready { .. }) {
                        if let Some(mnemonic) = mostro::export_mnemonic() {
                            section { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                    h2 { class: "text-base font-semibold", "Backup Recovery Phrase" }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            class: "px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent transition cursor-pointer",
                                            r#type: "button",
                                            onclick: move |_| {
                                                let next = !*mnemonic_revealed.read();
                                                mnemonic_revealed.set(next);
                                                if next {
                                                    let seq = mnemonic_reveal_seq.peek().wrapping_add(1);
                                                    mnemonic_reveal_seq.set(seq);
                                                    spawn(async move {
                                                        crate::platform::timer::sleep(Duration::from_secs(30)).await;
                                                        if *mnemonic_reveal_seq.peek() == seq {
                                                            mnemonic_revealed.set(false);
                                                        }
                                                    });
                                                }
                                            },
                                            if *mnemonic_revealed.read() { "Hide" } else { "Reveal Phrase" }
                                        }
                                        if *mnemonic_revealed.read() {
                                            button {
                                                class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-xl text-xs font-semibold cursor-pointer",
                                                r#type: "button",
                                                onclick: {
                                                    let mnemonic = mnemonic.clone();
                                                    move |_| {
                                                        let mnemonic = mnemonic.clone();
                                                        let toast = consume_toast();
                                                        spawn(async move {
                                                            if crate::platform::clipboard::copy_to_clipboard(&mnemonic).await.is_ok() {
                                                                toast.info(
                                                                    "Recovery phrase copied".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            }
                                                        });
                                                    }
                                                },
                                                "Copy"
                                            }
                                        }
                                    }
                                }
                                {
                                    let word_count = mnemonic.split_whitespace().count().max(12);
                                    let using_unified = crate::stores::onboarding::load_funds_mnemonic()
                                        .is_some_and(|u| &*u == mnemonic.as_str());
                                    let blur_mask = std::iter::repeat_n("••••", word_count)
                                        .collect::<Vec<_>>()
                                        .join(" ");
                                    rsx! {
                                        div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                            span {
                                                "Back up your Mostro mnemonic. Anyone with this phrase can trade as you. Auto-hides after 30 seconds."
                                            }
                                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-foreground",
                                                if using_unified {
                                                    "Unified {word_count}-word Funding Key"
                                                } else {
                                                    "Dedicated {word_count}-word Mostro Phrase"
                                                }
                                            }
                                        }
                                        if *mnemonic_revealed.read() {
                                            div { class: "p-3 bg-muted rounded-xl font-mono text-xs break-all select-all",
                                                "{mnemonic}"
                                            }
                                        } else {
                                            div { class: "p-3 bg-muted rounded-xl font-mono text-xs text-muted-foreground select-none blur-[3px] pointer-events-none",
                                                "{blur_mask}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Trading Preferences & Notifications card
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-5",
                        div { class: "flex items-center gap-2",
                            BellIcon { class: "w-4.5 h-4.5 text-primary shrink-0".to_string() }
                            h2 { class: "text-base font-semibold", "Trading Preferences & Notifications" }
                        }

                        div { class: "space-y-4",
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                // Default fiat currency
                                div {
                                    label { class: "text-xs font-medium text-muted-foreground", "Default Fiat Currency" }
                                    input {
                                        class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono uppercase focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        r#type: "text",
                                        placeholder: "USD",
                                        value: "{p2p_settings.default_fiat_code.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            let val = if e.value().trim().is_empty() { None } else { Some(e.value().trim().to_uppercase()) };
                                            crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().default_fiat_code = val;
                                            prefs_dirty.set(true);
                                        },
                                    }
                                }
                                // Trade history expiration
                                div {
                                    label { class: "text-xs font-medium text-muted-foreground", "Trade History Retention" }
                                    select {
                                        class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        onchange: move |e| {
                                            let days = match e.value().as_str() {
                                                "7" => 7,
                                                "30" => 30,
                                                "90" => 90,
                                                "0" => 0,
                                                _ => 30,
                                            };
                                            crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().trade_history_expiration_days = days;
                                            prefs_dirty.set(true);
                                        },
                                        option { value: "7", selected: p2p_settings.trade_history_expiration_days == 7, "7 days" }
                                        option { value: "30", selected: p2p_settings.trade_history_expiration_days == 30, "30 days" }
                                        option { value: "90", selected: p2p_settings.trade_history_expiration_days == 90, "90 days" }
                                        option { value: "0", selected: p2p_settings.trade_history_expiration_days == 0, "Never expire" }
                                    }
                                }
                            }

                            // Default Lightning address
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Default Lightning Address" }
                                input {
                                    class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "text",
                                    placeholder: "you@walletofsatoshi.com",
                                    value: "{p2p_settings.default_ln_address.clone().unwrap_or_default()}",
                                    oninput: move |e| {
                                        let val = if e.value().trim().is_empty() { None } else { Some(e.value().trim().to_string()) };
                                        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().default_ln_address = val;
                                        prefs_dirty.set(true);
                                    },
                                }
                            }

                            // Opt-in Push Notification Server URL
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Push Wake Server URL (Optional)" }
                                input {
                                    class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "url",
                                    placeholder: "https://push.mostro.network (disabled by default)",
                                    value: "{p2p_settings.push_server_url.clone().unwrap_or_default()}",
                                    oninput: move |e| {
                                        let trimmed = e.value().trim().to_string();
                                        let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().push_server_url = val;
                                        prefs_dirty.set(true);
                                    },
                                }
                                p { class: "mt-1 text-[11px] text-muted-foreground",
                                    "Only used to wake sleeping mobile peers when you send a chat message. Disabled by default and automatically bypassed when a proxy/Tor is active."
                                }
                            }

                            // Notification toggles + Privacy lock-screen redaction toggle
                            div { class: "pt-3 border-t border-border/60 space-y-3",
                                p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                    "Notifications"
                                }
                                div { class: "space-y-2.5",
                                    {render_toggle(
                                        "Trade updates",
                                        None,
                                        p2p_settings.notify_trade_updates,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().notify_trade_updates = v; prefs_dirty.set(true); },
                                    )}
                                    {render_toggle(
                                        "Chat messages",
                                        None,
                                        p2p_settings.notify_chat_messages,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().notify_chat_messages = v; prefs_dirty.set(true); },
                                    )}
                                    {render_toggle(
                                        "Dispute updates",
                                        None,
                                        p2p_settings.notify_dispute_updates,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().notify_dispute_updates = v; prefs_dirty.set(true); },
                                    )}
                                    {render_toggle(
                                        "Hide sensitive details in OS notification previews",
                                        Some("Masks fiat amounts, payment methods, and order IDs on OS lock screens while keeping full detail inside the in-app Activity tab."),
                                        p2p_settings.hide_notification_previews,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().hide_notification_previews = v; prefs_dirty.set(true); },
                                    )}
                                    {render_toggle(
                                        "Sound",
                                        None,
                                        p2p_settings.notify_sound,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().notify_sound = v; prefs_dirty.set(true); },
                                    )}
                                    {render_toggle(
                                        "Vibration",
                                        None,
                                        p2p_settings.notify_vibration,
                                        move |v| { crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().notify_vibration = v; prefs_dirty.set(true); },
                                    )}
                                }
                            }

                            // Collapsible Scruple (XSL / ℈) On-Chain Verification settings
                            div { class: "pt-3 border-t border-border/60 space-y-3",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center justify-between gap-2 text-left cursor-pointer",
                                    onclick: move |_| {
                                        let cur = *scruple_open.read();
                                        scruple_open.set(!cur);
                                    },
                                    div {
                                        h3 { class: "text-sm font-semibold text-teal-700 dark:text-teal-300",
                                            "℈ Scruple (XSL) On-Chain Verification"
                                        }
                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                            "Configure scruple-electrum JSON-RPC, block explorer, and confirmation target for XSL ↔ BTC trades."
                                        }
                                    }
                                    if *scruple_open.read() {
                                        ChevronUpIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    } else {
                                        ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    }
                                }
                                if *scruple_open.read() {
                                    div { class: "space-y-3 pt-1",
                                        div {
                                            label { class: "text-xs font-medium", "Scruple Electrum JSON-RPC URL" }
                                            div { class: "mt-1 flex gap-2",
                                                input {
                                                    class: "flex-1 p-2 border border-border rounded-xl bg-background text-xs font-mono",
                                                    r#type: "url",
                                                    placeholder: "{nostrblue_mostro::scruple::DEFAULT_SCRUPLE_ELECTRUM_URL}",
                                                    value: "{p2p_settings.scruple_electrum_url.clone().unwrap_or_default()}",
                                                    oninput: move |e| {
                                                        let trimmed = e.value().trim().to_string();
                                                        let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                                        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().scruple_electrum_url = val;
                                                        prefs_dirty.set(true);
                                                        scruple_test_result.set(None);
                                                    },
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent disabled:opacity-50 shrink-0 cursor-pointer",
                                                    disabled: *scruple_testing.read(),
                                                    onclick: move |_| {
                                                        let url = crate::stores::ui::p2p_settings::effective_scruple_electrum_url();
                                                        scruple_testing.set(true);
                                                        scruple_test_result.set(None);
                                                        spawn(async move {
                                                            match nostrblue_services_api::scruple_electrum::get_health(&url).await {
                                                                Ok(h) => scruple_test_result.set(Some(Ok(format!(
                                                                    "Connected ({}, tip #{}, synced: {}, mempool: {})",
                                                                    h.network, h.height, h.synced, h.mempool_txs
                                                                )))),
                                                                Err(e) => scruple_test_result.set(Some(Err(e))),
                                                            }
                                                            scruple_testing.set(false);
                                                        });
                                                    },
                                                    if *scruple_testing.read() { "Testing…" } else { "Test Connection" }
                                                }
                                            }
                                            if let Some(ref res) = *scruple_test_result.read() {
                                                match res {
                                                    Ok(msg) => rsx! {
                                                        p { class: "mt-1 inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400",
                                                            CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                            "{msg}"
                                                        }
                                                    },
                                                    Err(err) => rsx! { p { class: "mt-1 text-xs text-red-500", "{err}" } },
                                                }
                                            }
                                            p { class: "mt-1 text-[11px] text-muted-foreground",
                                                "Privacy note: for maximum address privacy, point this to your own self-hosted scruple-electrum instance."
                                            }
                                        }
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                            div {
                                                label { class: "text-xs font-medium", "Scruple Block Explorer URL" }
                                                input {
                                                    class: "mt-1 w-full p-2 border border-border rounded-xl bg-background text-xs font-mono",
                                                    r#type: "url",
                                                    placeholder: "{nostrblue_mostro::scruple::DEFAULT_SCRUPLE_EXPLORER_URL}",
                                                    value: "{p2p_settings.scruple_explorer_url.clone().unwrap_or_default()}",
                                                    oninput: move |e| {
                                                        let trimmed = e.value().trim().to_string();
                                                        let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                                        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().scruple_explorer_url = val;
                                                        prefs_dirty.set(true);
                                                    },
                                                }
                                            }
                                            div {
                                                label { class: "text-xs font-medium", "Recommended Confirmations" }
                                                select {
                                                    class: "mt-1 w-full p-2 border border-border rounded-xl bg-background text-xs",
                                                    onchange: move |e| {
                                                        let confs = match e.value().as_str() {
                                                            "1" => 1,
                                                            "6" => 6,
                                                            _ => 2,
                                                        };
                                                        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().scruple_required_confs = confs;
                                                        prefs_dirty.set(true);
                                                    },
                                                    option { value: "1", selected: p2p_settings.scruple_required_confs == 1, "1 block (~5 min)" }
                                                    option { value: "2", selected: p2p_settings.scruple_required_confs == 2, "2 blocks (~10 min · Recommended)" }
                                                    option { value: "6", selected: p2p_settings.scruple_required_confs == 6, "6 blocks (~30 min · High Value)" }
                                                }
                                            }
                                        }
                                        div {
                                            label { class: "text-xs font-medium", "Default Scruple Receive Address (Optional)" }
                                            {
                                                let cur_addr = p2p_settings
                                                    .scruple_default_address
                                                    .clone()
                                                    .unwrap_or_default();
                                                let validation = if cur_addr.trim().is_empty() {
                                                    None
                                                } else {
                                                    Some(nostrblue_mostro::scruple::ScrupleAddress::parse(&cur_addr))
                                                };
                                                rsx! {
                                                    input {
                                                        class: "mt-1 w-full p-2 border border-border rounded-xl bg-background text-xs font-mono",
                                                        r#type: "text",
                                                        placeholder: "xsl1p... or xsl1z...",
                                                        value: "{cur_addr}",
                                                        oninput: move |e| {
                                                            let trimmed = e.value().trim().to_string();
                                                            let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                                            crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write().scruple_default_address = val;
                                                            prefs_dirty.set(true);
                                                        },
                                                    }
                                                    if let Some(res) = validation {
                                                        match res {
                                                            Ok(addr) => rsx! {
                                                                p { class: "mt-1 inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400",
                                                                    CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                    "Valid {addr.network.label()} {addr.kind.label()} address. For stronger privacy, prefer a fresh address per trade."
                                                                }
                                                            },
                                                            Err(err) => rsx! {
                                                                p { class: "mt-1 text-[11px] text-red-500", "{err}" }
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Save button + unsaved indicator
                            div { class: "flex items-center gap-3 flex-wrap pt-2",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| {
                                        let toast = consume_toast();
                                        spawn(async move {
                                            match crate::stores::ui::p2p_settings::publish().await {
                                                Ok(()) => {
                                                    prefs_dirty.set(false);
                                                    toast.info(
                                                        "Saved".to_string(),
                                                        ToastOptions::new()
                                                            .description("Mostro preferences saved.")
                                                            .duration(Duration::from_secs(3)),
                                                    );
                                                }
                                                Err(e) => {
                                                    toast.error(
                                                        "Save failed".to_string(),
                                                        ToastOptions::new()
                                                            .description(e)
                                                            .duration(Duration::from_secs(5)),
                                                    );
                                                }
                                            }
                                        });
                                    },
                                    "Save Preferences"
                                }
                                if *prefs_dirty.read() {
                                    span { class: "text-xs text-amber-600 dark:text-amber-400 font-medium",
                                        "Unsaved changes"
                                    }
                                }
                            }

                            // Reactive browser/OS notification permission request.
                            div { class: "pt-3 border-t border-border/60",
                                if *notif_granted.read() {
                                    p { class: "inline-flex items-center gap-1.5 text-xs text-emerald-600 dark:text-emerald-400 font-medium",
                                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        "Browser & OS notifications are enabled"
                                    }
                                } else {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            crate::stores::mostro::notifications::request_permission();
                                            notif_granted.set(crate::stores::mostro::notifications::has_notification_permission());
                                            spawn(async move {
                                                for _ in 0..8 {
                                                    crate::platform::timer::sleep(Duration::from_millis(500)).await;
                                                    if crate::stores::mostro::notifications::has_notification_permission() {
                                                        notif_granted.set(true);
                                                        break;
                                                    }
                                                }
                                            });
                                        },
                                        "Enable Notifications"
                                    }
                                    p { class: "mt-1 text-xs text-muted-foreground",
                                        "Allow browser notifications to get trade updates even when this tab is in the background."
                                    }
                                }
                            }
                        }
                    }

                    // Collapsible Solver / Admin Key card
                    section { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                        button {
                            r#type: "button",
                            class: "w-full flex items-center justify-between gap-2 text-left cursor-pointer",
                            onclick: move |_| {
                                let cur = *solver_open.read();
                                solver_open.set(!cur);
                            },
                            div { class: "flex items-center gap-2 flex-wrap",
                                h2 { class: "text-base font-semibold", "Dispute Solver / Admin Key" }
                                if admin_npub_snapshot.is_some() {
                                    span { class: "text-[11px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400",
                                        "Active"
                                    }
                                }
                            }
                            if *solver_open.read() {
                                ChevronUpIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            } else {
                                ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            }
                        }
                        if *solver_open.read() {
                            p { class: "text-xs text-muted-foreground",
                                "Load a Mostro solver or admin Nostr secret key (nsec or hex) to mediate disputes on the configured daemon."
                            }
                            if let Some(ref admin_npub) = admin_npub_snapshot {
                                div { class: "p-3 rounded-xl bg-muted/60 border border-border/60 space-y-2 text-xs",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        span { class: "text-muted-foreground", "Solver pubkey:" }
                                        span { class: "font-mono break-all",
                                            "{admin_npub}"
                                        }
                                    }
                                    div { class: "flex items-center gap-2 pt-1",
                                        Link {
                                            to: Route::MostroAdminDisputes {},
                                            class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-xl text-xs font-semibold",
                                            "Open Disputes Console"
                                        }
                                        button {
                                            class: "px-3 py-1.5 border border-destructive/30 text-destructive rounded-xl text-xs hover:bg-destructive/10 cursor-pointer",
                                            r#type: "button",
                                            onclick: move |_| {
                                                admin_keys::clear();
                                                admin_error.set(None);
                                            },
                                            "Clear Solver Key"
                                        }
                                    }
                                }
                            }
                            div { class: "space-y-3",
                                input {
                                    class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono",
                                    r#type: "password",
                                    autocomplete: "off",
                                    placeholder: "nsec1... or 64-char hex secret key",
                                    value: "{admin_secret_input}",
                                    oninput: move |e| admin_secret_input.set(e.value()),
                                }
                                label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "w-4 h-4",
                                        checked: *admin_persist.read(),
                                        onchange: move |e| admin_persist.set(e.value() == "true"),
                                    }
                                    "Remember on this device (encrypted/secure storage)"
                                }
                                div { class: "flex items-center gap-2",
                                    button {
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold disabled:opacity-50 cursor-pointer",
                                        r#type: "button",
                                        disabled: admin_secret_input.read().trim().is_empty(),
                                        onclick: move |_| {
                                            let raw = admin_secret_input.read().clone();
                                            let persist = *admin_persist.read();
                                            match admin_keys::set_from_secret(&raw, persist) {
                                                Ok(_) => {
                                                    admin_secret_input.set(String::new());
                                                    admin_error.set(None);
                                                    let toast = consume_toast();
                                                    toast.info(
                                                        "Solver key loaded".to_string(),
                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                    );
                                                }
                                                Err(e) => admin_error.set(Some(e)),
                                            }
                                        },
                                        "Load Solver Key"
                                    }
                                }
                                if let Some(err) = admin_error.read().as_ref() {
                                    p { class: "text-xs text-red-500", "{err}" }
                                }
                            }
                        }
                    }

                    // Danger Zone: Reset
                    section { class: "p-5 bg-card border border-destructive/30 rounded-2xl space-y-3",
                        div { class: "flex items-center gap-2 text-destructive",
                            AlertTriangleIcon { class: "w-4.5 h-4.5 shrink-0".to_string() }
                            h2 { class: "text-base font-semibold", "Reset Mostro" }
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Delete all Mostro keys, trade index, and terms agreement on this device. Your published orders and ratings on Nostr remain visible."
                        }
                        if *reset_confirm.read() {
                            div { class: "flex items-center gap-2.5",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-destructive text-destructive-foreground rounded-xl text-sm font-semibold cursor-pointer",
                                    onclick: move |_| {
                                        on_reset();
                                        reset_confirm.set(false);
                                    },
                                    "Yes, reset everything"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 border border-border rounded-xl text-sm cursor-pointer",
                                    onclick: move |_| reset_confirm.set(false),
                                    "Cancel"
                                }
                            }
                        } else {
                            button {
                                r#type: "button",
                                class: "px-4 py-2 border border-destructive/30 text-destructive rounded-xl text-sm font-medium hover:bg-destructive/10 transition cursor-pointer",
                                onclick: move |_| reset_confirm.set(true),
                                "Reset Mostro"
                            }
                        }
                        if let Some(err) = reset_error.read().as_ref() {
                            p { class: "text-xs text-red-500", "{err}" }
                        }
                    }
                }
            }
            }
        }
    }
}

/// Sliding switch toggle matching `SettingsPayments` visual style.
fn render_toggle(
    label: &str,
    description: Option<&str>,
    is_checked: bool,
    mut write: impl FnMut(bool) + 'static,
) -> Element {
    rsx! {
        div { class: "flex items-start justify-between gap-4 py-1",
            div { class: "min-w-0",
                span { class: "text-sm font-medium text-foreground block", "{label}" }
                if let Some(desc) = description {
                    span { class: "text-xs text-muted-foreground leading-snug block mt-0.5", "{desc}" }
                }
            }
            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                input {
                    r#type: "checkbox",
                    class: "sr-only peer",
                    checked: is_checked,
                    onchange: move |e| write(e.checked()),
                }
                div { class: "w-10 h-5.5 bg-muted peer-focus:outline-hidden rounded-full peer peer-checked:after:translate-x-[18px] after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4.5 after:w-4.5 after:transition-all peer-checked:bg-primary" }
            }
        }
    }
}
