//! Settings page for Mostro P2P exchange integration (`/settings/mostro`).
//!
//! Mounted inside the shared responsive [`SettingsShell`] under
//! `SettingsCategory::Payments` with [`SettingsSectionCard`], [`SettingsNavRow`],
//! [`SettingsToggleRow`], and [`SettingsSegmentedRow`].
//!
//! Detailed daemon capabilities, live kind-38389 telemetry, per-relay health,
//! and portable reputation controls live canonically on `/mostro/node`
//! (`Route::MostroNodeInfo`) to eliminate cross-route duplication.

use nostrblue_shared_ui::ports::{SettingsCategoryPort as SettingsCategory, SettingsShell};
use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, BellIcon, CheckCircleIcon, ChevronDownIcon,
    ChevronUpIcon, GlobeIcon, KeyIcon, RefreshIcon, ScrupleIcon, ShieldIcon, WalletIcon,
};
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::settings_ui::{
    SegmentedChoice, SettingsNavRow, SettingsSectionCard, SettingsSegmentedRow, SettingsStatusPill,
    SettingsToggleRow, SettingsTone,
};
use crate::components::{ClientInitializing, ConfirmModal, CopyButton, DaemonDiscoveryModal};
use crate::stores::mostro::i18n;
use crate::stores::mostro::{
    self, admin_keys, MostroKeyState, ADMIN_KEYS, MOSTRO_KEYS, MOSTRO_NODE_CONFIG,
    MOSTRO_PRIVACY_MODE, RESTORE_STATE,
};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, PartialEq)]
enum SettingsKeySnapshot {
    NotInitialized,
    Loading,
    Error(String),
    Ready {
        identity_npub: String,
        trade_index: u32,
        identity_epoch: u32,
    },
}

fn validate_scruple_endpoint_url(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} cannot be empty"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://localhost")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://[::1]")
    {
        return Ok(trimmed.trim_end_matches('/').to_string());
    }
    crate::utils::validation::validate_blossom_server_url(trimmed)
        .map_err(|e| format!("Invalid {label}: {e}"))
}

fn validate_lud16_address(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Lightning address cannot contain whitespace.".to_string());
    }
    let mut parts = trimmed.split('@');
    let user = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    if user.is_empty()
        || domain.is_empty()
        || parts.next().is_some()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return Err("Default Lightning address must be a valid LUD-16 address (user@domain.tld).".to_string());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_mostro_settings_draft(
    draft: &crate::stores::ui::p2p_settings::MostroSettings,
    blossom_servers_text: &str,
) -> Result<crate::stores::ui::p2p_settings::MostroSettings, String> {
    let mut validated = draft.clone();
    if let Some(ref addr) = validated.default_ln_address {
        validated.default_ln_address = Some(validate_lud16_address(addr)?);
    }
    if let Some(ref url) = validated.push_server_url {
        validated.push_server_url = Some(
            crate::utils::validation::validate_blossom_server_url(url)
                .map_err(|e| format!("Invalid Outbound Peer-Wake Push URL: {e}"))?,
        );
    }
    if let Some(ref url) = validated.scruple_electrum_url {
        validated.scruple_electrum_url =
            Some(validate_scruple_endpoint_url(url, "Scruple Electrum JSON-RPC URL")?);
    }
    if let Some(ref url) = validated.scruple_explorer_url {
        validated.scruple_explorer_url =
            Some(validate_scruple_endpoint_url(url, "Scruple Block Explorer URL")?);
    }
    if let Some(ref addr) = validated.scruple_default_address {
        nostrblue_mostro::scruple::ScrupleAddress::parse(addr)
            .map_err(|e| format!("Invalid Default Scruple Receive Address: {e}"))?;
    }
    let mut servers = Vec::new();
    for line in blossom_servers_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let valid = crate::utils::validation::validate_blossom_server_url(trimmed)
            .map_err(|e| format!("Invalid Blossom server '{trimmed}': {e}"))?;
        if !servers.iter().any(|s: &String| s.eq_ignore_ascii_case(&valid)) {
            servers.push(valid);
        }
    }
    validated.blossom_servers = servers;
    Ok(validated)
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
            identity_epoch: keys.identity_epoch,
        },
    };
    let privacy = *MOSTRO_PRIVACY_MODE.read();
    let toast = consume_toast();
    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let admin_npub_snapshot = ADMIN_KEYS
        .read()
        .as_ref()
        .map(|a| a.keys.public_key().to_bech32().unwrap_or_default());
    let _fk_modal_tick = nostrblue_core::lifecycle::mostro_host_port()
        .is_some_and(|p| p.funds_key_modal_open_reactive());
    let has_funds_key = nostrblue_core::lifecycle::mostro_host_port()
        .and_then(|p| p.load_funds_mnemonic())
        .is_some();

    let mut privacy_saving = use_signal(|| false);
    let mut privacy_error = use_signal(|| Option::<String>::None);
    let mut import_text = use_signal(String::new);
    let mut import_error = use_signal(|| Option::<String>::None);
    let mut importing = use_signal(|| false);
    let mut import_confirm_modal = use_signal(|| false);
    let mut reset_confirm = use_signal(|| false);
    let mut reset_busy = use_signal(|| false);
    let mut reset_error = use_signal(|| Option::<String>::None);
    let mut epoch_confirm_target = use_signal(|| Option::<u32>::None);
    let mut epoch_busy = use_signal(|| false);
    let mut epoch_error = use_signal(|| Option::<String>::None);
    let mut draft_settings =
        use_signal(|| crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.peek().clone());
    let mut blossom_servers_text = use_signal(|| {
        crate::stores::ui::p2p_settings::MOSTRO_SETTINGS
            .peek()
            .blossom_servers
            .join("\n")
    });
    let mut prefs_dirty = use_signal(|| false);
    let mut prefs_saving = use_signal(|| false);
    let mut prefs_error = use_signal(|| Option::<String>::None);
    let mut notif_granted =
        use_signal(crate::stores::mostro::notifications::has_notification_permission);
    let mut scruple_testing = use_signal(|| false);
    let mut scruple_test_result = use_signal(|| Option::<Result<String, String>>::None);
    let mut manual_daemon_open = use_signal(|| node_cfg.is_none());
    let p2p_settings = draft_settings.read().clone();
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

    // Keep buffered preferences draft in sync with remote NIP-78 updates whenever
    // the user does not have unsaved local edits (`M16`).
    use_effect(move || {
        let live = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.read().clone();
        if !*prefs_dirty.peek() {
            blossom_servers_text.set(live.blossom_servers.join("\n"));
            draft_settings.set(live);
        }
    });

    let mut node_pubkey = use_signal(|| {
        node_cfg
            .as_ref()
            .map(|n| n.pubkey.clone())
            .unwrap_or_default()
    });
    let mut node_relays = use_signal(|| {
        node_cfg
            .as_ref()
            .map(|n| n.relays.join("\n"))
            .unwrap_or_default()
    });
    let mut node_label = use_signal(|| {
        node_cfg
            .as_ref()
            .and_then(|n| n.label.clone())
            .unwrap_or_default()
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
    let mnemonic_stale = crate::hooks::use_stale_guard();

    // Solver / Admin key management.
    let mut admin_secret_input = use_signal(String::new);
    let mut admin_persist = use_signal(|| false);
    let mut admin_error = use_signal(|| Option::<String>::None);

    // Register modal back/Escape dismissal.
    use_mostro_back_dismiss(
        *import_confirm_modal.read(),
        use_callback(move |()| import_confirm_modal.set(false)),
    );
    use_mostro_back_dismiss(
        *clear_confirm.read(),
        use_callback(move |()| clear_confirm.set(false)),
    );
    use_mostro_back_dismiss(
        *show_discover_modal.read(),
        use_callback(move |()| show_discover_modal.set(false)),
    );
    use_mostro_back_dismiss(
        *reset_confirm.read(),
        use_callback(move |()| reset_confirm.set(false)),
    );
    use_mostro_back_dismiss(
        epoch_confirm_target.read().is_some(),
        use_callback(move |()| epoch_confirm_target.set(None)),
    );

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

    let on_privacy_change = move |target: bool| {
        privacy_saving.set(true);
        privacy_error.set(None);
        spawn(async move {
            if let Err(e) = mostro::set_privacy_mode(target) {
                privacy_error.set(Some(e));
            }
            privacy_saving.set(false);
        });
    };

    let mut do_import_mnemonic = move || {
        let text = import_text.peek().clone();
        if text.trim().is_empty() {
            import_error.set(Some("Please paste a mnemonic first.".to_string()));
            return;
        }
        importing.set(true);
        import_error.set(None);
        import_confirm_modal.set(false);
        spawn(async move {
            match mostro::keys::replace_identity_session(&text).await {
                Ok(()) => {
                    import_text.set(String::new());
                    toast.info(
                        "Recovery phrase imported".to_string(),
                        ToastOptions::new()
                            .description(
                                "Previous local session wiped. Syncing trade history and trade index from daemon…"
                                    .to_string(),
                            )
                            .duration(Duration::from_secs(4)),
                    );
                }
                Err(e) => import_error.set(Some(e)),
            }
            importing.set(false);
        });
    };

    let on_import = move |_| {
        if import_text.peek().trim().is_empty() {
            import_error.set(Some("Please paste a mnemonic first.".to_string()));
            return;
        }
        import_confirm_modal.set(true);
    };

    let mut on_reset = move || {
        if *reset_busy.peek() {
            return;
        }
        reset_busy.set(true);
        reset_error.set(None);
        spawn(async move {
            match mostro::reset_mostro(true).await {
                Ok(()) => {
                    reset_confirm.set(false);
                    toast.info(
                        "Mostro session reset".to_string(),
                        ToastOptions::new()
                            .description(
                                "Local Mostro session cleared. Your 24-word Funding Key and monotonic trade_index floor were preserved."
                                    .to_string(),
                            )
                            .duration(Duration::from_secs(4)),
                    );
                }
                Err(e) => {
                    reset_error.set(Some(e));
                }
            }
            reset_busy.set(false);
        });
    };

    let mut on_confirm_epoch_switch = move |target_epoch: u32| {
        if *epoch_busy.peek() {
            return;
        }
        epoch_busy.set(true);
        epoch_error.set(None);
        epoch_confirm_target.set(None);
        spawn(async move {
            match mostro::keys::switch_identity_epoch_session(target_epoch).await {
                Ok(applied) => {
                    let msg = if applied == 0 {
                        "Switched back to Standard Mostro Identity (Epoch #0) from your Funding Key."
                            .to_string()
                    } else {
                        format!(
                            "Switched to Fresh Mostro Identity (Epoch #{applied}) derived from your Funding Key."
                        )
                    };
                    toast.info(
                        "Mostro identity updated".to_string(),
                        ToastOptions::new()
                            .description(msg)
                            .duration(Duration::from_secs(4)),
                    );
                }
                Err(e) => {
                    epoch_error.set(Some(e));
                }
            }
            epoch_busy.set(false);
        });
    };

    let mut do_save_node = move |force_switch: bool| {
        node_saving.set(true);
        node_error.set(None);
        let pk = node_pubkey.peek().clone();
        let relays_text = node_relays.peek().clone();
        let label = node_label.peek().clone();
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
                    let prev_pk_hex = MOSTRO_NODE_CONFIG
                        .peek()
                        .as_ref()
                        .and_then(|n| mostro::parse_node_pubkey(&n.pubkey).ok())
                        .map(|p| p.to_hex());
                    let target_pk_hex = mostro::parse_node_pubkey(&cfg.pubkey)
                        .map(|p| p.to_hex())
                        .unwrap_or_else(|_| cfg.pubkey.to_ascii_lowercase());
                    let daemon_changed = prev_pk_hex
                        .as_deref()
                        .is_some_and(|prev| !prev.eq_ignore_ascii_case(&target_pk_hex));
                    let now = crate::platform::timestamp::now_secs() as i64;
                    let active_count = mostro::active_trades_for_daemon().len();
                    let unclaimed_bonds = mostro::all_trades_for_daemon()
                        .into_iter()
                        .filter(|t| t.has_unpaid_bond_claim(now))
                        .count();
                    if daemon_changed && (active_count > 0 || unclaimed_bonds > 0) && !force_switch
                    {
                        daemon_switch_confirm.set(true);
                        node_error.set(Some(format!(
                            "You have {active_count} active trade(s) and {unclaimed_bonds} unclaimed bond payout(s) on your current daemon. Background monitoring continues across daemons; confirm switch below to change the active Order Book daemon."
                        )));
                        node_saving.set(false);
                        return;
                    }
                    daemon_switch_confirm.set(false);

                    match mostro::discovery::switch_active_daemon(cfg, None, force_switch).await {
                        Ok(()) => {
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
                manual_daemon_open.set(true);
                toast.info(
                    "Daemon cleared".to_string(),
                    ToastOptions::new().duration(Duration::from_secs(2)),
                );
            }
            clear_busy.set(false);
            clear_confirm.set(false);
        });
    };

    let now_for_bonds = crate::platform::timestamp::now_secs() as i64;
    let total_active_trade_count = mostro::active_trades().len();
    let active_trade_count = mostro::active_trades_for_daemon().len();
    let unclaimed_bond_count = mostro::all_trades_for_daemon()
        .into_iter()
        .filter(|t| t.has_unpaid_bond_claim(now_for_bonds))
        .count();
    let total_unclaimed_bond_count = mostro::TRADES
        .read()
        .iter()
        .filter(|t| t.has_unpaid_bond_claim(now_for_bonds))
        .count();

    let daemon_summary = node_cfg.as_ref().map(|cfg| {
        let profile = crate::stores::profiles::get_profile_tracked(&cfg.pubkey);
        let community = mostro::find_by_pubkey(&cfg.pubkey);
        let name = profile
            .as_ref()
            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| community.map(|c| c.region.to_string()))
            .or_else(|| cfg.label.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| format_npub_short(&cfg.pubkey));
        let escrow = if cfg.is_cashu_escrow() {
            "Cashu Escrow"
        } else {
            "Lightning Escrow"
        };
        let fee = cfg
            .fee
            .map(|f| format!("{:.2}% fee", f * 100.0))
            .unwrap_or_else(|| "Fee n/a".to_string());
        let subtitle = format!(
            "{} · {} · {} · {} relay(s)",
            format_npub_short(&cfg.pubkey),
            escrow,
            fee,
            cfg.relays.len()
        );
        let (badge, badge_tone) = if cfg.is_legacy_v1() {
            ("v1 Unsupported".to_string(), SettingsTone::Destructive)
        } else if cfg.maintenance_mode {
            ("Maintenance".to_string(), SettingsTone::Amber)
        } else {
            ("Node Info".to_string(), SettingsTone::Emerald)
        };
        (name, subtitle, badge, badge_tone, cfg.maintenance_mode, cfg.is_legacy_v1())
    });

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Payments,
            page_title: "Mostro P2P Settings".to_string(),
            page_subtitle: Some("Daemon connection, trading keys, privacy mode, and preferences".to_string()),
            back_to: Some(crate::route_paths::settings_payments().into()),
            header_right: Some(rsx! {
                Link {
                    to: crate::route_paths::mostro_home(),
                    class: "text-xs font-medium px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-foreground transition whitespace-nowrap",
                    "Order Book"
                }
            }),

            if *import_confirm_modal.read() {
                ConfirmModal {
                    title: "Replace Mostro Mnemonic?".to_string(),
                    message: if total_active_trade_count > 0 || total_unclaimed_bond_count > 0 {
                        format!(
                            "You have {total_active_trade_count} active trade(s) and {total_unclaimed_bond_count} unclaimed bond payout(s) under your current keys. Replacing your mnemonic will disconnect you from those trades unless you have backed up your current phrase. Continue?"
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
                            "You still have {active_trade_count} active trade(s) and {unclaimed_bond_count} unclaimed bond payout(s) on this daemon. Clearing the active daemon hides the Order Book until you select one again. Continue?"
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
            if *reset_confirm.read() {
                ConfirmModal {
                    title: "Reset Local Mostro Session?".to_string(),
                    message: if total_active_trade_count > 0 || total_unclaimed_bond_count > 0 {
                        format!(
                            "You have {total_active_trade_count} active trade(s) and {total_unclaimed_bond_count} unclaimed bond payout(s). Resetting clears your local Mostro trades, chats, and daemon config on this device. Your 24-word Funding Key is NEVER modified or deleted, and your monotonic trade_index floor is preserved. Continue?"
                        )
                    } else {
                        "Reset local Mostro trades, chats, preferences, and daemon selection on this device? Your Unified 24-Word Funding Key is NEVER modified or deleted, and your monotonic trade_index floor is preserved so future trades will not collide.".to_string()
                    },
                    confirm_text: Some("Reset Mostro Session".to_string()),
                    destructive: true,
                    on_confirm: move |_| on_reset(),
                    on_cancel: move |_| reset_confirm.set(false),
                }
            }
            if let Some(target_epoch) = *epoch_confirm_target.read() {
                ConfirmModal {
                    title: if target_epoch == 0 {
                        "Return to Standard Mostro Identity (Epoch #0)?".to_string()
                    } else {
                        format!("Switch to Fresh Mostro Identity (Epoch #{target_epoch})?")
                    },
                    message: {
                        let base = if target_epoch == 0 {
                            "Switch back to the standard cross-client BIP-32 branch m/44'/1237'/38383'/0/{index} derived from your same 24-word Funding Key. Local cached trades for the current branch will be replaced and restored from your daemon.".to_string()
                        } else {
                            format!(
                                "Derive a fresh unlinkable Mostro identity at m/44'/1237'/38383'/{target_epoch}/{{index}} from your SAME 24-word Funding Key (your wallet seed is untouched). Note: Epoch #{target_epoch} is nostr.blue-specific; standard external Mostro clients only restore Epoch #0. You can switch back to Epoch #0 anytime."
                            )
                        };
                        if total_active_trade_count > 0 || total_unclaimed_bond_count > 0 {
                            format!(
                                "Warning: you have {total_active_trade_count} active trade(s) and {total_unclaimed_bond_count} unclaimed bond payout(s) on your current identity branch. Finish or claim them first if needed.\n\n{base}"
                            )
                        } else {
                            base
                        }
                    },
                    confirm_text: Some(if target_epoch == 0 {
                        "Switch to Epoch #0".to_string()
                    } else {
                        format!("Advance to Epoch #{target_epoch}")
                    }),
                    destructive: target_epoch > 0,
                    on_confirm: move |_| on_confirm_epoch_switch(target_epoch),
                    on_cancel: move |_| epoch_confirm_target.set(None),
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
                            manual_daemon_open.set(false);
                        }
                    },
                }
            }

            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else {
                div { class: "space-y-5",
                    // 1. Unified BIP-39 Funding Key & Wallets cross-link card
                    SettingsSectionCard {
                        title: "Unified Funding Key & Payment Wallets".to_string(),
                        description: Some(
                            "One 24-word BIP-39 Funding Key powers Cashu, Mostro P2P trade keys, Bitcoin Cash, Scruple, and Lightning rails. Manage NWC, WebLN, mints, and seed backups in Payments & Wallets."
                                .to_string(),
                        ),
                        icon: Some(rsx! { WalletIcon { class: "w-5 h-5".to_string() } }),
                        tone: if has_funds_key { SettingsTone::Emerald } else { SettingsTone::Amber },
                        header_action: Some(rsx! {
                            SettingsStatusPill {
                                label: if has_funds_key { "Unified Seed Active".to_string() } else { "Not Configured".to_string() },
                                tone: if has_funds_key { SettingsTone::Emerald } else { SettingsTone::Amber },
                            }
                        }),

                        SettingsNavRow {
                            to: crate::route_paths::settings_payments(),
                            title: "Payments & Wallets".to_string(),
                            subtitle: Some("Funding Key backup, NWC, Cashu mints, Bitcoin Cash & Scruple".to_string()),
                            icon: Some(rsx! { WalletIcon { class: "w-4 h-4".to_string() } }),
                            tone: SettingsTone::Primary,
                        }
                    }

                    // 2. Active Mostro Daemon (deduplicated: capabilities & portable rep live on /mostro/node)
                    SettingsSectionCard {
                        title: "Active Mostro Daemon".to_string(),
                        description: Some(
                            "Select the Mostro escrow daemon for your Order Book and new orders. Live telemetry, limits, relay health, and portable reputation live on Node Info."
                                .to_string(),
                        ),
                        protocol_tag: Some("NIP-69 · v2".to_string()),
                        icon: Some(rsx! { GlobeIcon { class: "w-5 h-5".to_string() } }),
                        tone: SettingsTone::Primary,
                        header_action: Some(rsx! {
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| show_discover_modal.set(true),
                                    "Discover Daemons"
                                }
                                if node_cfg.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1.5 border border-border rounded-xl text-xs text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                                        disabled: *clear_busy.read(),
                                        onclick: move |_| clear_confirm.set(true),
                                        if *clear_busy.read() { "Clearing…" } else { "Clear" }
                                    }
                                }
                            }
                        }),

                        if let Some((name, subtitle, badge, badge_tone, maintenance, legacy_v1)) = daemon_summary {
                            div { class: "space-y-2.5",
                                if maintenance {
                                    div { class: "p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs font-medium",
                                        "Maintenance mode active — new orders and taking are temporarily paused by this daemon."
                                    }
                                }
                                if legacy_v1 {
                                    div { class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive text-xs font-medium",
                                        "Warning: this daemon advertises legacy protocol v1 (NIP-59), which is incompatible with protocol v2."
                                    }
                                }
                                SettingsNavRow {
                                    to: crate::route_paths::mostro_node_info(),
                                    title: name,
                                    subtitle: Some(subtitle),
                                    icon: Some(rsx! { ArrowsExchangeIcon { class: "w-4 h-4".to_string() } }),
                                    tone: badge_tone,
                                    badge: Some(badge),
                                    badge_tone,
                                }
                            }
                        } else {
                            div { class: "p-3.5 rounded-xl border border-border/70 bg-muted/30 text-xs text-muted-foreground",
                                "No Mostro daemon configured yet. Click Discover Daemons above or enter a custom daemon pubkey below."
                            }
                        }

                        // Collapsible Manual Configuration
                        div { class: "pt-2 border-t border-border/60",
                            button {
                                r#type: "button",
                                class: "w-full flex items-center justify-between gap-2 text-left text-xs font-semibold text-muted-foreground hover:text-foreground transition cursor-pointer py-1",
                                onclick: move |_| {
                                    let cur = *manual_daemon_open.read();
                                    manual_daemon_open.set(!cur);
                                },
                                span { "Manual Daemon Configuration (Pubkey & Relays)" }
                                if *manual_daemon_open.read() {
                                    ChevronUpIcon { class: "w-4 h-4 shrink-0".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-4 h-4 shrink-0".to_string() }
                                }
                            }
                            if *manual_daemon_open.read() {
                                div { class: "space-y-3 pt-3",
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
                                            placeholder: "wss://relay.mostro.network\nwss://nos.lol",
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
                                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl disabled:opacity-50 text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                            disabled: *node_saving.read(),
                                            onclick: on_save_node,
                                            if *node_saving.read() { "Saving…" } else { "Save Node Config" }
                                        }
                                        if *daemon_switch_confirm.read() {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-2 bg-amber-600 hover:bg-amber-700 text-white rounded-xl text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                disabled: *node_saving.read(),
                                                onclick: move |_| do_save_node(true),
                                                "Switch Anyway"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-2 border border-border rounded-xl text-xs cursor-pointer hover:bg-accent transition",
                                                onclick: move |_| {
                                                    daemon_switch_confirm.set(false);
                                                    node_error.set(None);
                                                },
                                                "Cancel"
                                            }
                                        }
                                    }
                                    if let Some(err) = node_error.read().as_ref() {
                                        p { class: "text-xs text-destructive font-medium", "{err}" }
                                    }
                                }
                            }
                        }
                    }

                    // 3. Identity, Privacy Mode & Session Recovery
                    SettingsSectionCard {
                        title: "Mostro Identity, Privacy & Recovery".to_string(),
                        description: Some(
                            "Manage your derived Mostro trading identity, unlinkable Privacy Mode, session restore, and mnemonic backup."
                                .to_string(),
                        ),
                        icon: Some(rsx! { KeyIcon { class: "w-5 h-5".to_string() } }),
                        tone: SettingsTone::Violet,

                        match &key_snapshot {
                            SettingsKeySnapshot::NotInitialized => rsx! {
                                div { class: "p-3.5 rounded-xl bg-muted/35 border border-border/60 text-xs text-muted-foreground",
                                    "Keys not yet initialized. They will be derived automatically when you open or take your first order."
                                }
                            },
                            SettingsKeySnapshot::Loading => rsx! {
                                div { class: "p-3.5 rounded-xl bg-muted/35 border border-border/60 text-xs text-muted-foreground",
                                    "Loading trading keys…"
                                }
                            },
                            SettingsKeySnapshot::Error(e) => rsx! {
                                div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive font-medium",
                                    "Error: {e}"
                                }
                            },
                            SettingsKeySnapshot::Ready {
                                identity_npub,
                                trade_index,
                                identity_epoch,
                            } => rsx! {
                                div { class: "p-3.5 rounded-xl bg-muted/35 border border-border/60 space-y-2 text-xs tabular-nums",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        span { class: "text-muted-foreground", "Identity pubkey" }
                                        div { class: "flex items-center gap-1.5 min-w-0",
                                            code {
                                                class: "font-mono text-foreground",
                                                title: "{identity_npub}",
                                                "{format_npub_short(identity_npub)}"
                                            }
                                            CopyButton {
                                                value: identity_npub.clone(),
                                                class: "px-2 py-0.5 border border-border rounded-md text-[11px]".to_string(),
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/60",
                                        span { class: "text-muted-foreground", "HD Identity Branch" }
                                        span { class: "font-semibold font-mono px-2 py-0.5 rounded-md bg-background border border-border",
                                            if *identity_epoch == 0 {
                                                "Standard (Epoch #0)"
                                            } else {
                                                "Fresh Branch (Epoch #{identity_epoch})"
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/60",
                                        span { class: "text-muted-foreground", "Next trade index" }
                                        span { class: "font-semibold font-mono px-2 py-0.5 rounded-md bg-background border border-border", "{trade_index}" }
                                    }
                                }
                            },
                        }

                        SettingsToggleRow {
                            title: "Privacy Mode".to_string(),
                            description: Some(
                                "Uses an ephemeral trade key for every order so your trades are unlinkable. Reputation ratings are not accumulated while enabled."
                                    .to_string(),
                            ),
                            checked: privacy,
                            disabled: *privacy_saving.read(),
                            badge: Some(if privacy { "Unlinkable".to_string() } else { "Reputation".to_string() }),
                            on_change: on_privacy_change,
                        }
                        if let Some(err) = privacy_error.read().as_ref() {
                            p { class: "text-xs text-destructive font-medium", "{err}" }
                        }

                        // Session restore & trade index sync
                        div { class: "pt-3 border-t border-border/60 space-y-2.5",
                            div { class: "flex items-center gap-2",
                                RefreshIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                span { class: "text-xs font-semibold text-foreground", "Session & Trade Index Sync" }
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Restore active orders and disputes from the active daemon, or resync your last trade index."
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 bg-primary text-primary-foreground rounded-xl disabled:opacity-50 text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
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
                                    class: "px-3.5 py-2 border border-border rounded-xl text-xs font-medium hover:bg-accent transition disabled:opacity-50 cursor-pointer",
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
                                            span { class: "text-xs text-destructive font-medium",
                                                {rs.last_error.unwrap_or_else(|| "Restore failed".to_string())}
                                            }
                                        },
                                        _ => rsx! {},
                                    }
                                }
                            }
                            if let Some(err) = restore_error.read().as_ref() {
                                p { class: "text-xs text-destructive font-medium", "{err}" }
                            }
                        }

                        // Backup Recovery Phrase (masked behind click-to-reveal + 30s auto-remask)
                        if matches!(key_snapshot, SettingsKeySnapshot::Ready { .. }) {
                            if let Some(mnemonic) = mostro::export_mnemonic() {
                                div { class: "pt-3 border-t border-border/60 space-y-2.5",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        span { class: "text-xs font-semibold text-foreground", "Backup Recovery Phrase" }
                                        div { class: "flex items-center gap-2",
                                            button {
                                                class: "px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent transition cursor-pointer",
                                                r#type: "button",
                                                onclick: move |_| {
                                                    let next = !*mnemonic_revealed.read();
                                                    mnemonic_revealed.set(next);
                                                    let stamp = mnemonic_stale.bump();
                                                    if next {
                                                        spawn(async move {
                                                            crate::platform::timer::sleep(Duration::from_secs(30)).await;
                                                            if !mnemonic_stale.is_stale(stamp) {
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
                                        let using_unified = nostrblue_core::lifecycle::mostro_host_port()
                                            .and_then(|p| p.load_funds_mnemonic())
                                            .is_some_and(|u| *u == mnemonic.as_str());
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

                        // Mnemonic import
                        div { class: "pt-3 border-t border-border/60 space-y-2.5",
                            span { class: "text-xs font-semibold text-foreground block", "Import Mostro Mnemonic" }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Paste a 12 or 24-word BIP-39 mnemonic from another device to sync. This replaces your current Mostro trading identity and resets the local trade index."
                            }
                            textarea {
                                class: "w-full p-2.5 border border-border rounded-xl bg-background text-foreground text-sm font-mono min-h-20 focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "word1 word2 word3 ...",
                                value: "{import_text}",
                                oninput: move |e| import_text.set(e.value()),
                            }
                            div { class: "flex items-center gap-3 flex-wrap",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-xs font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                    disabled: *importing.read(),
                                    onclick: on_import,
                                    if *importing.read() { "Importing…" } else { "Import Phrase" }
                                }
                                if let Some(err) = import_error.read().as_ref() {
                                    span { class: "text-xs text-destructive font-medium", "{err}" }
                                }
                            }
                        }
                    }

                    // 4. Trading Preferences & Notifications
                    SettingsSectionCard {
                        title: i18n::tr("mostro.preferences"),
                        description: Some(
                            "Set default trading currency, Lightning payout address, history retention, Scruple verification, and trade alert preferences."
                                .to_string(),
                        ),
                        protocol_tag: Some("Synced · NIP-78".to_string()),
                        icon: Some(rsx! { BellIcon { class: "w-5 h-5".to_string() } }),
                        tone: SettingsTone::Primary,

                        div { class: "space-y-4",
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                div {
                                    label { class: "text-xs font-medium text-muted-foreground", {i18n::tr("mostro.default_fiat")} }
                                    input {
                                        class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono uppercase focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        r#type: "text",
                                        placeholder: "USD",
                                        value: "{p2p_settings.default_fiat_code.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            let val = if e.value().trim().is_empty() {
                                                None
                                            } else {
                                                Some(e.value().trim().to_uppercase())
                                            };
                                            draft_settings.write().default_fiat_code = val;
                                            prefs_dirty.set(true);
                                            prefs_error.set(None);
                                        },
                                    }
                                }
                                div {
                                    label { class: "text-xs font-medium text-muted-foreground", {i18n::tr("mostro.default_ln_address")} }
                                    input {
                                        class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        r#type: "text",
                                        placeholder: "you@walletofsatoshi.com",
                                        value: "{p2p_settings.default_ln_address.clone().unwrap_or_default()}",
                                        oninput: move |e| {
                                            let val = if e.value().trim().is_empty() {
                                                None
                                            } else {
                                                Some(e.value().trim().to_string())
                                            };
                                            draft_settings.write().default_ln_address = val;
                                            prefs_dirty.set(true);
                                            prefs_error.set(None);
                                        },
                                    }
                                }
                            }

                            SettingsSegmentedRow {
                                title: i18n::tr("mostro.history_expiration"),
                                description: Some("Controls how long terminal trades stay cached before local auto-pruning. Cloud NIP-78 sync keeps up to 50 prioritized trades.".to_string()),
                                options: vec![
                                    SegmentedChoice::new("7", "7 days"),
                                    SegmentedChoice::new("30", "30 days"),
                                    SegmentedChoice::new("90", "90 days"),
                                    SegmentedChoice::new("0", "Never"),
                                ],
                                selected: p2p_settings.trade_history_expiration_days.to_string(),
                                on_select: move |val: String| {
                                    let days = match val.as_str() {
                                        "7" => 7,
                                        "30" => 30,
                                        "90" => 90,
                                        "0" => 0,
                                        _ => 30,
                                    };
                                    draft_settings.write().trade_history_expiration_days = days;
                                    prefs_dirty.set(true);
                                    prefs_error.set(None);
                                },
                            }

                            // Opt-in Outbound Peer-Wake Push Server URL (WebPush / UnifiedPush deferred)
                            div {
                                label { class: "text-xs font-medium text-muted-foreground", "Outbound Peer-Wake Push URL (Optional)" }
                                input {
                                    class: "mt-1 w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "url",
                                    placeholder: "https://push.mostro.network (disabled by default)",
                                    value: "{p2p_settings.push_server_url.clone().unwrap_or_default()}",
                                    oninput: move |e| {
                                        let trimmed = e.value().trim().to_string();
                                        let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                        draft_settings.write().push_server_url = val;
                                        prefs_dirty.set(true);
                                        prefs_error.set(None);
                                    },
                                }
                                p { class: "mt-1 text-[11px] text-muted-foreground leading-relaxed",
                                    "Outbound-only peer wake: optionally notifies a sleeping mobile peer when you send a trade chat message. Inbound WebPush / UnifiedPush registration is not active yet; this device relies on local OS notifications while open (or Android background relay service). Disabled by default and automatically bypassed when Tor or a proxy is active."
                                }
                            }

                            // Encrypted Chat Attachment Blossom Servers (opaque application/octet-stream blobs, M21)
                            div { class: "pt-3 border-t border-border/60 space-y-2.5",
                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                    label { class: "text-xs font-semibold text-foreground",
                                        "Encrypted Chat Attachment Blossom Servers"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 border border-border rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            blossom_servers_text.set(String::new());
                                            draft_settings.write().blossom_servers.clear();
                                            draft_settings.write().blossom_fallback_social = false;
                                            prefs_dirty.set(true);
                                            prefs_error.set(None);
                                        },
                                        "Restore Defaults"
                                    }
                                }
                                textarea {
                                    class: "w-full p-2.5 border border-border rounded-xl bg-background text-xs font-mono min-h-24 focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    placeholder: "{crate::stores::ui::p2p_settings::DEFAULT_MOSTRO_BLOSSOM_SERVERS.join(\"\\n\")}",
                                    value: "{blossom_servers_text}",
                                    oninput: move |e| {
                                        blossom_servers_text.set(e.value());
                                        prefs_dirty.set(true);
                                        prefs_error.set(None);
                                    },
                                }
                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                    "Mostro trade & dispute chat files are encrypted end-to-end as opaque application/octet-stream blobs. Leave blank to use the built-in opaque-blob public servers, or list custom https:// Blossom URLs (one per line)."
                                }
                                SettingsToggleRow {
                                    title: "Fallback to social Blossom servers".to_string(),
                                    description: Some("Off by default. Only enable if opaque-blob servers are unreachable — social media Blossom servers frequently reject encrypted octet-stream blobs and link uploads to your social server list.".to_string()),
                                    checked: p2p_settings.blossom_fallback_social,
                                    on_change: move |v| {
                                        draft_settings.write().blossom_fallback_social = v;
                                        prefs_dirty.set(true);
                                        prefs_error.set(None);
                                    },
                                }
                            }

                            // Notification toggles + Privacy lock-screen redaction toggle
                            div { class: "pt-3 border-t border-border/60 space-y-2.5",
                                p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                    {i18n::tr("mostro.notifications_label")}
                                }
                                SettingsToggleRow {
                                    title: i18n::tr("mostro.trade_updates"),
                                    checked: p2p_settings.notify_trade_updates,
                                    on_change: move |v| {
                                        draft_settings.write().notify_trade_updates = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                                SettingsToggleRow {
                                    title: i18n::tr("mostro.chat_messages"),
                                    checked: p2p_settings.notify_chat_messages,
                                    on_change: move |v| {
                                        draft_settings.write().notify_chat_messages = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                                SettingsToggleRow {
                                    title: i18n::tr("mostro.dispute_updates"),
                                    checked: p2p_settings.notify_dispute_updates,
                                    on_change: move |v| {
                                        draft_settings.write().notify_dispute_updates = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                                SettingsToggleRow {
                                    title: "Hide sensitive details in OS notification previews".to_string(),
                                    description: Some("Masks fiat amounts, payment methods, and order IDs on OS lock screens while keeping full detail inside the in-app Activity tab.".to_string()),
                                    checked: p2p_settings.hide_notification_previews,
                                    on_change: move |v| {
                                        draft_settings.write().hide_notification_previews = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                                SettingsToggleRow {
                                    title: i18n::tr("mostro.sound"),
                                    checked: p2p_settings.notify_sound,
                                    on_change: move |v| {
                                        draft_settings.write().notify_sound = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                                SettingsToggleRow {
                                    title: i18n::tr("mostro.vibration"),
                                    checked: p2p_settings.notify_vibration,
                                    on_change: move |v| {
                                        draft_settings.write().notify_vibration = v;
                                        prefs_dirty.set(true);
                                    },
                                }
                            }

                            // Collapsible Scruple (XSL) On-Chain Verification settings
                            div { class: "pt-3 border-t border-border/60 space-y-3",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center justify-between gap-2 text-left cursor-pointer",
                                    onclick: move |_| {
                                        let cur = *scruple_open.read();
                                        scruple_open.set(!cur);
                                    },
                                    div { class: "flex items-start gap-2 min-w-0",
                                        ScrupleIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400 shrink-0 mt-0.5".to_string() }
                                        div {
                                            h3 { class: "text-sm font-semibold text-teal-700 dark:text-teal-300",
                                                "Scruple (XSL) On-Chain Verification"
                                            }
                                            p { class: "text-xs text-muted-foreground mt-0.5",
                                                "Configure scruple-electrum JSON-RPC, block explorer, and confirmation target for XSL ↔ BTC trades."
                                            }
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
                                            label { class: "text-xs font-medium text-foreground", "Scruple Electrum JSON-RPC URL" }
                                            div { class: "mt-1 flex gap-2",
                                                input {
                                                    class: "flex-1 p-2 border border-border rounded-xl bg-background text-xs font-mono",
                                                    r#type: "url",
                                                    placeholder: "{nostrblue_mostro::scruple::DEFAULT_SCRUPLE_ELECTRUM_URL}",
                                                    value: "{p2p_settings.scruple_electrum_url.clone().unwrap_or_default()}",
                                                    oninput: move |e| {
                                                        let trimmed = e.value().trim().to_string();
                                                        let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                                        draft_settings.write().scruple_electrum_url = val;
                                                        prefs_dirty.set(true);
                                                        prefs_error.set(None);
                                                        scruple_test_result.set(None);
                                                    },
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent disabled:opacity-50 shrink-0 cursor-pointer",
                                                    disabled: *scruple_testing.read(),
                                                    onclick: move |_| {
                                                        let url = draft_settings
                                                            .peek()
                                                            .scruple_electrum_url
                                                            .as_deref()
                                                            .map(str::trim)
                                                            .filter(|u| !u.is_empty())
                                                            .unwrap_or(nostrblue_mostro::scruple::DEFAULT_SCRUPLE_ELECTRUM_URL)
                                                            .to_string();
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
                                                    Err(err) => rsx! {
                                                        p { class: "mt-1 text-xs text-destructive font-medium", "{err}" }
                                                    },
                                                }
                                            }
                                            p { class: "mt-1 text-[11px] text-muted-foreground",
                                                "Privacy note: for maximum address privacy, point this to your own self-hosted scruple-electrum instance."
                                            }
                                        }
                                        div {
                                            label { class: "text-xs font-medium text-foreground", "Scruple Block Explorer URL" }
                                            input {
                                                class: "mt-1 w-full p-2 border border-border rounded-xl bg-background text-xs font-mono",
                                                r#type: "url",
                                                placeholder: "{nostrblue_mostro::scruple::DEFAULT_SCRUPLE_EXPLORER_URL}",
                                                value: "{p2p_settings.scruple_explorer_url.clone().unwrap_or_default()}",
                                                oninput: move |e| {
                                                    let trimmed = e.value().trim().to_string();
                                                    let val = if trimmed.is_empty() { None } else { Some(trimmed) };
                                                    draft_settings.write().scruple_explorer_url = val;
                                                    prefs_dirty.set(true);
                                                    prefs_error.set(None);
                                                },
                                            }
                                        }
                                        SettingsSegmentedRow {
                                            title: "Recommended Confirmations".to_string(),
                                            options: vec![
                                                SegmentedChoice::new("1", "1 block (~5m)"),
                                                SegmentedChoice::new("2", "2 blocks (~10m · Rec)"),
                                                SegmentedChoice::new("6", "6 blocks (~30m)"),
                                            ],
                                            selected: p2p_settings.scruple_required_confs.to_string(),
                                            on_select: move |val: String| {
                                                let confs = match val.as_str() {
                                                    "1" => 1,
                                                    "6" => 6,
                                                    _ => 2,
                                                };
                                                draft_settings.write().scruple_required_confs = confs;
                                                prefs_dirty.set(true);
                                            },
                                        }
                                        div {
                                            label { class: "text-xs font-medium text-foreground", "Default Scruple Receive Address (Optional)" }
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
                                                            draft_settings.write().scruple_default_address = val;
                                                            prefs_dirty.set(true);
                                                            prefs_error.set(None);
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
                                                                p { class: "mt-1 text-[11px] text-destructive font-medium", "{err}" }
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Save / Discard buttons + validation error + unsaved indicator (`M16`)
                            div { class: "space-y-2 pt-2",
                                div { class: "flex items-center gap-3 flex-wrap",
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-xs font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                        disabled: *prefs_saving.read(),
                                        onclick: move |_| {
                                            if *prefs_saving.peek() {
                                                return;
                                            }
                                            let draft_snap = draft_settings.peek().clone();
                                            let blossom_snap = blossom_servers_text.peek().clone();
                                            let validated = match validate_mostro_settings_draft(&draft_snap, &blossom_snap) {
                                                Ok(v) => v,
                                                Err(e) => {
                                                    prefs_error.set(Some(e));
                                                    return;
                                                }
                                            };
                                            prefs_error.set(None);
                                            prefs_saving.set(true);
                                            *crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write() = validated.clone();
                                            blossom_servers_text.set(validated.blossom_servers.join("\n"));
                                            draft_settings.set(validated);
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
                                                        prefs_error.set(Some(format!("Save failed: {e}")));
                                                        toast.error(
                                                            "Save failed".to_string(),
                                                            ToastOptions::new()
                                                                .description(e)
                                                                .duration(Duration::from_secs(5)),
                                                        );
                                                    }
                                                }
                                                prefs_saving.set(false);
                                            });
                                        },
                                        if *prefs_saving.read() { "Saving…" } else { {i18n::tr("mostro.save_preferences")} }
                                    }
                                    if *prefs_dirty.read() {
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 border border-border rounded-xl text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                            disabled: *prefs_saving.read(),
                                            onclick: move |_| {
                                                let live = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.peek().clone();
                                                blossom_servers_text.set(live.blossom_servers.join("\n"));
                                                draft_settings.set(live);
                                                prefs_dirty.set(false);
                                                prefs_error.set(None);
                                            },
                                            "Discard"
                                        }
                                        span { class: "text-xs text-amber-600 dark:text-amber-400 font-medium",
                                            "Unsaved changes"
                                        }
                                    }
                                }
                                if let Some(ref err) = *prefs_error.read() {
                                    p { class: "text-xs text-destructive font-medium", "{err}" }
                                }
                            }

                            // Browser/OS notification permission + cross-link to global Notifications settings
                            div { class: "pt-3 border-t border-border/60 space-y-2.5",
                                if !*notif_granted.read() {
                                    div { class: "flex items-center justify-between gap-3 flex-wrap p-3 rounded-xl bg-muted/35 border border-border/60",
                                        p { class: "text-xs text-muted-foreground",
                                            "Allow OS notifications so trade updates surface even when this tab is in the background."
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 border border-border bg-background rounded-xl text-xs font-semibold hover:bg-accent transition cursor-pointer shrink-0",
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
                                            {i18n::tr("mostro.enable_notifications")}
                                        }
                                    }
                                } else {
                                    p { class: "text-xs text-emerald-600 dark:text-emerald-400 font-medium",
                                        {i18n::tr("mostro.notifications_enabled")}
                                    }
                                }
                                SettingsNavRow {
                                    to: crate::route_paths::settings_notifications(),
                                    title: "Device OS Alerts & Quiet Hours".to_string(),
                                    subtitle: Some("Manage global OS alert permissions, quiet hours, and feed rules".to_string()),
                                    icon: Some(rsx! { BellIcon { class: "w-4 h-4".to_string() } }),
                                    tone: if *notif_granted.read() { SettingsTone::Emerald } else { SettingsTone::Amber },
                                    badge: Some(if *notif_granted.read() { "Enabled".to_string() } else { "Not Enabled".to_string() }),
                                    badge_tone: if *notif_granted.read() { SettingsTone::Emerald } else { SettingsTone::Amber },
                                }
                            }
                        }
                    }

                    // 5. Collapsible Dispute Solver / Admin Key card
                    SettingsSectionCard {
                        title: "Dispute Solver / Admin Key".to_string(),
                        description: Some(
                            "Load a Mostro solver or admin Nostr secret key (nsec or hex) to mediate disputes on the configured daemon."
                                .to_string(),
                        ),
                        icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                        tone: if admin_npub_snapshot.is_some() { SettingsTone::Emerald } else { SettingsTone::Neutral },
                        header_action: Some(rsx! {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-xl border border-border text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *solver_open.read();
                                    solver_open.set(!cur);
                                },
                                if admin_npub_snapshot.is_some() {
                                    SettingsStatusPill { label: "Active".to_string(), tone: SettingsTone::Emerald }
                                }
                                if *solver_open.read() {
                                    ChevronUpIcon { class: "w-4 h-4".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }),

                        if *solver_open.read() {
                            div { class: "space-y-3",
                                if let Some(ref admin_npub) = admin_npub_snapshot {
                                    div { class: "p-3.5 rounded-xl bg-muted/40 border border-border/60 space-y-2.5 text-xs",
                                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                                            span { class: "text-muted-foreground", "Loaded solver pubkey" }
                                            div { class: "flex items-center gap-1.5",
                                                code {
                                                    class: "font-mono text-foreground",
                                                    title: "{admin_npub}",
                                                    "{format_npub_short(admin_npub)}"
                                                }
                                                CopyButton {
                                                    value: admin_npub.clone(),
                                                    class: "px-2 py-0.5 border border-border rounded-md text-[11px]".to_string(),
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2 flex-wrap pt-1",
                                            Link {
                                                to: crate::route_paths::mostro_admin_disputes(),
                                                class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-xl text-xs font-semibold hover:bg-primary/90 transition",
                                                "Open Disputes Console"
                                            }
                                            button {
                                                class: "px-3 py-1.5 border border-destructive/30 text-destructive rounded-xl text-xs font-medium hover:bg-destructive/10 transition cursor-pointer",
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
                                        class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        r#type: "password",
                                        autocomplete: "off",
                                        placeholder: "nsec1... or 64-char hex secret key",
                                        value: "{admin_secret_input}",
                                        oninput: move |e| admin_secret_input.set(e.value()),
                                    }
                                    SettingsToggleRow {
                                        title: "Remember solver key on this device".to_string(),
                                        description: Some("Stores the solver secret in encrypted/secure device storage instead of memory only.".to_string()),
                                        checked: *admin_persist.read(),
                                        on_change: move |v| admin_persist.set(v),
                                    }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-xs font-semibold disabled:opacity-50 hover:bg-primary/90 transition cursor-pointer",
                                            r#type: "button",
                                            disabled: admin_secret_input.read().trim().is_empty(),
                                            onclick: move |_| {
                                                let raw = admin_secret_input.peek().clone();
                                                let persist = *admin_persist.peek();
                                                match admin_keys::set_from_secret(&raw, persist) {
                                                    Ok(_) => {
                                                        admin_secret_input.set(String::new());
                                                        admin_error.set(None);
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
                                        p { class: "text-xs text-destructive font-medium", "{err}" }
                                    }
                                }
                            }
                        }
                    }

                    // 6. Danger Zone: Funding-Key-Safe Reset & Fresh HD Identity Branch (`H5`)
                    SettingsSectionCard {
                        title: "Reset Mostro Session & HD Identity".to_string(),
                        description: Some(
                            "Clear local Mostro session caches or step forward to a fresh BIP-32 identity branch — your Unified 24-Word Funding Key is NEVER modified or deleted."
                                .to_string(),
                        ),
                        icon: Some(rsx! { AlertTriangleIcon { class: "w-5 h-5".to_string() } }),
                        danger: true,

                        div { class: "space-y-4",
                            div { class: "space-y-2",
                                p { class: "text-xs font-semibold text-foreground", "Reset Mostro Session" }
                                p { class: "text-xs text-muted-foreground leading-relaxed",
                                    "Clears local Mostro trades, chats, preferences, and daemon selection on this device. Your Unified 24-Word Funding Key stays intact, and your monotonic trade_index floor is preserved so future trades never collide."
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 border border-destructive/30 text-destructive rounded-xl text-xs font-semibold hover:bg-destructive/10 transition disabled:opacity-50 cursor-pointer",
                                    disabled: *reset_busy.read(),
                                    onclick: move |_| reset_confirm.set(true),
                                    if *reset_busy.read() { "Resetting…" } else { "Reset Mostro Session" }
                                }
                                if let Some(err) = reset_error.read().as_ref() {
                                    p { class: "text-xs text-destructive font-medium", "{err}" }
                                }
                            }

                            if let SettingsKeySnapshot::Ready { identity_epoch, .. } = key_snapshot {
                                {
                                    let next_epoch = identity_epoch.saturating_add(1);
                                    rsx! {
                                        div { class: "pt-3 border-t border-border/60 space-y-2",
                                            p { class: "text-xs font-semibold text-foreground",
                                                "Fresh Mostro Identity (Advance HD Key Index)"
                                            }
                                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                                "Derives a brand-new unlinkable Mostro identity at "
                                                code { class: "font-mono text-foreground", "m/44'/1237'/38383'/{next_epoch}/{{index}}" }
                                                " rooted in the SAME 24-word Funding Key. Reputation starts fresh on the new branch; standard external Mostro clients only restore Epoch #0, and you can switch back to Epoch #0 anytime."
                                            }
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                button {
                                                    r#type: "button",
                                                    class: "px-3.5 py-2 border border-amber-500/40 text-amber-700 dark:text-amber-300 bg-amber-500/10 hover:bg-amber-500/20 rounded-xl text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                                    disabled: *epoch_busy.read() || identity_epoch >= mostro::keys::MAX_IDENTITY_EPOCH,
                                                    onclick: move |_| epoch_confirm_target.set(Some(next_epoch)),
                                                    if *epoch_busy.read() {
                                                        "Switching…"
                                                    } else {
                                                        "Advance to Epoch #{next_epoch}"
                                                    }
                                                }
                                                if identity_epoch > 0 {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3.5 py-2 border border-border rounded-xl text-xs font-medium text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                                                        disabled: *epoch_busy.read(),
                                                        onclick: move |_| epoch_confirm_target.set(Some(0)),
                                                        "Return to Standard Identity (Epoch #0)"
                                                    }
                                                }
                                            }
                                            if let Some(err) = epoch_error.read().as_ref() {
                                                p { class: "text-xs text-destructive font-medium", "{err}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::ui::p2p_settings::MostroSettings;

    #[test]
    fn validate_mostro_settings_draft_enforces_urls_lud16_and_scruple_address() {
        let valid = validate_mostro_settings_draft(
            &MostroSettings {
                default_ln_address: Some("alice@wallet.example".to_string()),
                push_server_url: Some("https://push.mostro.network".to_string()),
                scruple_electrum_url: Some("http://127.0.0.1:50001".to_string()),
                scruple_explorer_url: Some("https://explorer.scruple.example".to_string()),
                ..Default::default()
            },
            "https://cdn.hzrd149.com\nhttps://nostr.download\n",
        )
        .expect("valid draft must pass");
        assert_eq!(valid.blossom_servers.len(), 2);

        // Invalid LUD-16 address rejected.
        let mut bad_lud16 = MostroSettings::default();
        bad_lud16.default_ln_address = Some("not-an-address".to_string());
        assert!(validate_mostro_settings_draft(&bad_lud16, "").is_err());

        // Plain HTTP push server rejected.
        let mut bad_push = MostroSettings::default();
        bad_push.push_server_url = Some("http://push.insecure.example".to_string());
        assert!(validate_mostro_settings_draft(&bad_push, "").is_err());

        // Loopback Blossom server rejected.
        assert!(
            validate_mostro_settings_draft(&MostroSettings::default(), "https://127.0.0.1")
                .is_err()
        );

        // Invalid Scruple address rejected.
        let mut bad_xsl = MostroSettings::default();
        bad_xsl.scruple_default_address = Some("invalid-xsl-addr".to_string());
        assert!(validate_mostro_settings_draft(&bad_xsl, "").is_err());
    }
}
