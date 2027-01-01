//! Settings View (Federated Mints + Proof-of-Reserves + Soft Cap, Nostr Tips + Key Rotation +
//! B12 Stranded Recovery, Network / Electrum Live WS, Backup & Full 24-Word Restore Wizard).

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_grains_exact;
use nostrblue_protocol::scruple_types::{
    FederationStatus, ScrupleCompartmentRef, DEFAULT_FEDERATION_URL,
};
use nostrblue_ui::{ConfirmModal, Modal, ModalBody, ModalFooter, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::{
    federation_display_name, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
    ScruplePrefillAction, SubSeedExportModal, SubSeedImportModal,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, EyeIcon, EyeOffIcon, KeyIcon, LayersIcon, PlusIcon,
    RefreshIcon, ShieldIcon, SparklesIcon, TrashIcon,
};
use crate::hooks::use_stale_guard;
use crate::stores::onboarding;
use crate::stores::scruple::{
    self, ElectrumTransportMode, PendingTipStatus, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt,
    SCRUPLE_WALLET,
};

#[component]
pub fn ScrupleSettingsTab(prefill: Signal<Option<ScruplePrefillAction>>) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_xsl = unit == ScrupleDisplayUnit::Xsl;
    let feds = store.federations().read().clone();
    let prefs = store.prefs().read().clone();
    let my_cfg = store.my_tip_config().read().clone();
    let tip_pk = store.tip_sqisign_pk().read().clone();
    let current_l1_addr = store.current_l1_address().read().clone();
    let published_nipa3_l1 = scruple::get_own_nipa3_scruple_address_tracked()
        .or_else(|| prefs.last_published_l1_payto_address.clone());
    let pending_tips = store.pending_tips().read().clone();
    let unsent_tips = store.unsent_tips().read().clone();
    let transport_mode = *store.electrum_transport_mode().read();
    let chain_height = *store.l1_chain_height().read();
    let net_dsproofs = *store.l1_network_dsproof_count().read();
    let storage_persisted = *store.storage_persisted().read();
    let l1_pending_count = store.l1_pending_txs().read().len();
    let scruplepay_connector = store.scruplepay_connector().read().clone();
    let active_compartment = store.active_compartment().read().clone();
    let active_short_label = active_compartment.short_label();
    let next_subseed_index = *store.next_subseed_index().read();
    let needs_slot_confirm = *store.subseed_index_needs_confirmation().read();
    let imported_compartments = store.imported_compartments().read().clone();
    let is_sub_seed = active_compartment.is_sub_seed();
    let has_root_key = scruple::has_root_24word_key();
    let has_standalone_scruple_key = onboarding::try_load_standalone_scruple_mnemonic()
        .ok()
        .flatten()
        .is_some();
    let legacy_scruple_count = onboarding::load_legacy_scruple_mnemonics().len();

    // Join mint state
    let mut join_url = use_signal(String::new);
    let mut join_proxy = use_signal(String::new);
    let mut join_busy = use_signal(|| false);
    let mut mint_feedback = use_signal(|| Option::<Result<String, String>>::None);

    // Mint actions / modals
    let mut mint_busy_fed = use_signal(|| Option::<String>::None);
    let mut leave_confirm_fed = use_signal(|| Option::<(String, String)>::None);
    let mut reserves_modal_open = use_signal(|| false);
    let mut reserves_title = use_signal(String::new);
    let mut reserves_val = use_signal(|| Option::<serde_json::Value>::None);
    let mut reserves_json = use_signal(String::new);
    let mut reserves_action = use_action(move |(fid, nm): (String, String)| async move {
        let val = scruple::get_federation_reserves(&fid)
            .await
            .map_err(dioxus::CapturedError::from_display)?;
        Ok::<(String, serde_json::Value), dioxus::CapturedError>((nm, val))
    });
    use_effect(move || {
        let Some(res) = reserves_action.value() else {
            return;
        };
        match res {
            Ok(sig) => {
                let (nm, val) = sig.read().clone();
                reserves_title.set(format!("Proof of Reserves · {nm}"));
                reserves_json.set(
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
                );
                reserves_val.set(Some(val));
                reserves_modal_open.set(true);
            }
            Err(e) => mint_feedback.set(Some(Err(e.to_string()))),
        }
    });
    let mut cap_edit_fed = use_signal(|| Option::<String>::None);
    let mut cap_input = use_signal(String::new);
    let mut proxy_edit_fed = use_signal(|| Option::<String>::None);
    let mut proxy_input = use_signal(String::new);

    // Tips state — syncs cleanly with async NIP-78 hydration without clobbering active typing
    let mut relays_input = use_signal(|| prefs.tip_relays.join(", "));
    let mut last_synced_relays = use_signal(|| prefs.tip_relays.join(", "));
    let mut tips_publishing = use_signal(|| false);
    let mut tips_feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut rotate_confirm_open = use_signal(|| false);
    let mut rotating_key = use_signal(|| false);
    let mut copied_unsent_token = use_signal(|| Option::<String>::None);

    // Electrum state
    let mut electrum_input = use_signal(|| prefs.electrum_url.clone());
    let mut last_synced_electrum = use_signal(|| prefs.electrum_url.clone());
    let mut electrum_busy = use_signal(|| false);
    let mut electrum_msg = use_signal(|| Option::<Result<String, String>>::None);

    // Web WASM Global Default CORS Proxy state (`P1-8`, strictly wasm32-only in runtime)
    let mut global_cors_input =
        use_signal(|| prefs.default_cors_proxy_url.clone().unwrap_or_default());
    let mut last_synced_global_cors =
        use_signal(|| prefs.default_cors_proxy_url.clone().unwrap_or_default());
    let mut global_cors_busy = use_signal(|| false);
    let mut global_cors_msg = use_signal(|| Option::<Result<String, String>>::None);

    // Full 24-Word Restore Wizard Modal
    let mut restore_modal_open = use_signal(|| false);
    let mut restore_extra_mints = use_signal(String::new);
    let mut restore_busy = use_signal(|| false);
    let mut restore_error = use_signal(|| Option::<String>::None);

    // Guarded Release Stuck L1 Pending Locks escape hatch (`P1-3`)
    let mut release_locks_confirm_open = use_signal(|| false);
    let mut release_locks_busy = use_signal(|| false);
    let mut release_locks_msg = use_signal(|| Option::<Result<String, String>>::None);

    // Optional Merchant ScruplePay Connector (`P2-2`; API key stored strictly in encrypted vault)
    let mut sp_url_input = use_signal(String::new);
    let mut sp_store_id_input = use_signal(String::new);
    let mut sp_api_key_input = use_signal(String::new);
    let mut sp_busy = use_signal(|| false);
    let mut sp_msg = use_signal(|| Option::<Result<String, String>>::None);

    // SIP-0003 Sub-Seed Compartments state (`4.2a`)
    let mut subseed_busy = use_signal(|| false);
    let mut subseed_msg = use_signal(|| Option::<Result<String, String>>::None);
    let mut derive_label = use_signal(String::new);
    let mut derive_specific_idx = use_signal(String::new);
    let mut confirm_slot_input = use_signal(|| next_subseed_index.max(1).to_string());
    let mut show_archived_slots = use_signal(|| false);
    let mut renaming_target = use_signal(|| Option::<ScrupleCompartmentRef>::None);
    let mut rename_input = use_signal(String::new);
    let mut remove_imported_confirm = use_signal(|| Option::<(String, String)>::None);
    let mut export_modal_data = use_signal(|| Option::<(u32, String, Zeroizing<String>)>::None);
    let mut import_modal_open = use_signal(|| false);
    let mut import_modal_initial_token = use_signal(|| Option::<String>::None);

    // Standalone & Archived Legacy 24-Word Scruple Phrase Reveal Modals (`P0-13`)
    let mut standalone_key_modal_open = use_signal(|| false);
    let mut standalone_key_revealed = use_signal(|| false);
    let mut standalone_key_words = use_signal(|| Zeroizing::new(String::new()));
    let standalone_auto_hide_guard = use_stale_guard();

    let mut legacy_keys_modal_open = use_signal(|| false);
    let mut legacy_keys_revealed = use_signal(|| false);
    let mut legacy_keys_list = use_signal(Vec::<Zeroizing<String>>::new);
    let legacy_auto_hide_guard = use_stale_guard();

    use_drop(move || {
        if let Ok(mut g) = export_modal_data.try_write() {
            if let Some((_, _, ref mut tok)) = *g {
                tok.zeroize();
            }
            *g = None;
        }
        if let Ok(mut g) = standalone_key_words.try_write() {
            g.zeroize();
        }
        if let Ok(mut g) = legacy_keys_list.try_write() {
            for s in g.iter_mut() {
                s.zeroize();
            }
            g.clear();
        }
    });

    // Sync NIP-78 loaded preferences into inputs if user hasn't edited them away from last sync.
    {
        let current_relays_str = prefs.tip_relays.join(", ");
        let current_electrum_str = prefs.electrum_url.clone();
        let current_global_cors_str = prefs.default_cors_proxy_url.clone().unwrap_or_default();
        use_effect(use_reactive!(|(
            current_relays_str,
            current_electrum_str,
            current_global_cors_str
        )| {
            if *relays_input.peek() == *last_synced_relays.peek()
                && current_relays_str != *last_synced_relays.peek()
            {
                relays_input.set(current_relays_str.clone());
                last_synced_relays.set(current_relays_str);
            }
            if *electrum_input.peek() == *last_synced_electrum.peek()
                && current_electrum_str != *last_synced_electrum.peek()
            {
                electrum_input.set(current_electrum_str.clone());
                last_synced_electrum.set(current_electrum_str);
            }
            if *global_cors_input.peek() == *last_synced_global_cors.peek()
                && current_global_cors_str != *last_synced_global_cors.peek()
            {
                global_cors_input.set(current_global_cors_str.clone());
                last_synced_global_cors.set(current_global_cors_str);
            }
        }));
    }

    // Consume `JoinMintUrl` and `ImportSubSeedToken` prefills from Scan QR.
    use_effect(move || {
        let action = prefill.read().clone();
        match action {
            Some(ScruplePrefillAction::JoinMintUrl(url)) => {
                join_url.set(url);
                prefill.set(None);
            }
            Some(ScruplePrefillAction::ImportSubSeedToken { raw_token }) => {
                import_modal_initial_token.set(Some(raw_token));
                import_modal_open.set(true);
                prefill.set(None);
            }
            _ => {}
        }
    });

    let (tip_badge_text, tip_badge_cls) = if my_cfg.is_some() {
        (
            "Published",
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
        )
    } else if prefs.tips_enabled {
        (
            "Not Published Yet",
            "bg-amber-500/12 text-amber-700 dark:text-amber-300",
        )
    } else {
        ("Disabled", "bg-muted text-muted-foreground")
    };

    let transport_label = match transport_mode {
        ElectrumTransportMode::LiveWebSocket => "Live WebSocket",
        ElectrumTransportMode::LiveWebSocketTor => "Live WebSocket (Tor/SOCKS5)",
        ElectrumTransportMode::HttpPolling => "HTTP Polling",
        ElectrumTransportMode::ProxiedHttpPolling => "Proxied HTTP Polling",
        ElectrumTransportMode::Offline => "Offline",
    };

    rsx! {
        div { class: "space-y-5",
            // ══════════════════════════════════════════════════════════════
            // 1. Federated Mints (SIP-0002)
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        LayersIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Federated Mints ({feds.len()})"
                        }
                    }
                    span { class: "text-[11px] text-muted-foreground", "Mainnet · SIP-0002" }
                }
                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                    "Spending (eCash) is designed for everyday pocket change (default 100 XSL soft cap per mint). Periodically sweep larger balances to self-custodial Saving (L1) or native xsl1z… multisig vaults."
                }

                // Join new federation bar
                div { class: "grid grid-cols-1 sm:grid-cols-[1fr_200px_auto] gap-2",
                    input {
                        r#type: "text",
                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                        placeholder: "{DEFAULT_FEDERATION_URL}",
                        value: "{join_url.read()}",
                        oninput: move |evt| join_url.set(evt.value()),
                    }
                    input {
                        r#type: "text",
                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                        placeholder: "Optional Web CORS proxy",
                        value: "{join_proxy.read()}",
                        oninput: move |evt| join_proxy.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        disabled: *join_busy.read() || join_url.read().trim().is_empty(),
                        class: "inline-flex items-center justify-center gap-1 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let url = join_url.peek().trim().to_string();
                            let proxy = join_proxy.peek().trim().to_string();
                            join_busy.set(true);
                            mint_feedback.set(None);
                            spawn(async move {
                                let proxy_opt = (!proxy.is_empty()).then_some(proxy.as_str());
                                match scruple::join_federation(&url, proxy_opt).await {
                                    Ok(fid) => {
                                        mint_feedback.set(Some(Ok(format!(
                                            "Joined federation {}!",
                                            truncate_mid(&fid, 10, 6)
                                        ))));
                                        join_url.set(String::new());
                                        join_proxy.set(String::new());
                                    }
                                    Err(e) => mint_feedback.set(Some(Err(e))),
                                }
                                join_busy.set(false);
                            });
                        },
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        if *join_busy.read() { "Joining…" } else { "Join Mint" }
                    }
                }

                if let Some(ref fb) = *mint_feedback.read() {
                    match fb {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }

                if feds.is_empty() {
                    p { class: "py-4 text-center text-xs text-muted-foreground",
                        "No federations joined. Paste a mainnet gateway URL above (e.g. {DEFAULT_FEDERATION_URL})."
                    }
                } else {
                    div { class: "space-y-3",
                        for fed in feds.iter() {
                            {
                                let fid = fed.federation_id.clone();
                                let fid_res = fid.clone();
                                let fid_con = fid.clone();
                                let fid_mig = fid.clone();
                                let fid_scan = fid.clone();
                                let fid_cap = fid.clone();
                                let fid_proxy = fid.clone();
                                let fid_leave = fid.clone();
                                let name = federation_display_name(fed);
                                let name_res = name.clone();
                                let name_leave = name.clone();
                                let is_busy = mint_busy_fed.read().as_deref() == Some(fid.as_str());
                                let can_leave = fed.unspent_grains == 0
                                    && fed.pending_send_grains == 0
                                    && fed.pending_melt_grains == 0;
                                let cap_editing = cap_edit_fed.read().as_deref() == Some(fid.as_str());
                                let proxy_editing = proxy_edit_fed.read().as_deref() == Some(fid.as_str());
                                let cur_proxy = fed.cors_proxy_url.clone().unwrap_or_default();
                                rsx! {
                                    div {
                                        key: "{fid}",
                                        class: "rounded-xl border border-border bg-muted/20 p-4 space-y-3 text-xs",
                                        div { class: "flex flex-wrap items-start justify-between gap-2",
                                            div { class: "space-y-0.5 min-w-0",
                                                div { class: "flex items-center gap-2 flex-wrap",
                                                    span { class: "font-semibold text-sm text-foreground", "{name}" }
                                                    span { class: "px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-medium tabular-nums",
                                                        "{fed.custody_threshold}-of-{fed.custody_guardians_total} BFT"
                                                    }
                                                    span { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                                        "{fed.unspent_note_count} note(s)"
                                                    }
                                                }
                                                p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                    "{truncate_mid(&fid, 12, 8)} · cap {format_scruple_unit(fed.soft_balance_cap_grains, unit)} · swap fee {format_grains_exact(fed.swap_fee_grains)}"
                                                }
                                            }
                                            span { class: "font-mono font-bold text-sm text-foreground tabular-nums",
                                                "{format_scruple_unit(fed.unspent_grains, unit)}"
                                            }
                                        }

                                        if fed.status == FederationStatus::Migrating {
                                            div { class: "rounded-lg border border-amber-500/45 bg-amber-500/10 p-2.5 flex items-center justify-between gap-2 text-[11px] text-amber-800 dark:text-amber-200",
                                                span { class: "font-semibold",
                                                    "Federation is MIGRATING — withdraw eCash to Saving (L1) before shutdown."
                                                }
                                            }
                                        }
                                        if let Some(sunset) = fed.earliest_retired_sunset_unix {
                                            {
                                                let now_s = crate::platform::timestamp::now_secs();
                                                let days_left = sunset.saturating_sub(now_s) / 86_400;
                                                rsx! {
                                                    div { class: "rounded-lg border border-amber-500/35 bg-amber-500/[0.06] px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200 tabular-nums",
                                                        if sunset <= now_s {
                                                            "Retired commitment tree sunset reached — upgrade remaining notes immediately."
                                                        } else {
                                                            "Retired commitment tree sunset in ~{days_left} day(s) ({fed.retired_tree_note_count} note(s) affected)."
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        div { class: "flex flex-wrap items-center gap-1.5",
                                            button {
                                                r#type: "button",
                                                disabled: is_busy || reserves_action.pending(),
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    mint_feedback.set(None);
                                                    reserves_action.call((fid_res.clone(), name_res.clone()));
                                                },
                                                if reserves_action.pending() { "Auditing…" } else { "Reserves Audit" }
                                            }
                                            if fed.unspent_note_count > 1 {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_busy,
                                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let f = fid_con.clone();
                                                        mint_busy_fed.set(Some(f.clone()));
                                                        mint_feedback.set(None);
                                                        spawn(async move {
                                                            match scruple::consolidate_ecash_notes(Some(&f)).await {
                                                                Ok(swaps) => mint_feedback.set(Some(Ok(format!(
                                                                    "Consolidated notes in {swaps} swap(s)."
                                                                )))),
                                                                Err(e) => mint_feedback.set(Some(Err(e))),
                                                            }
                                                            mint_busy_fed.set(None);
                                                        });
                                                    },
                                                    "Consolidate"
                                                }
                                            }
                                            if fed.retired_tree_note_count > 0 {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_busy,
                                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let f = fid_mig.clone();
                                                        mint_busy_fed.set(Some(f.clone()));
                                                        mint_feedback.set(None);
                                                        spawn(async move {
                                                            match scruple::migrate_retired_ecash_notes(&f).await {
                                                                Ok(n) => mint_feedback.set(Some(Ok(format!(
                                                                    "Upgraded {n} retired note(s) to active tree."
                                                                )))),
                                                                Err(e) => mint_feedback.set(Some(Err(e))),
                                                            }
                                                            mint_busy_fed.set(None);
                                                        });
                                                    },
                                                    "Upgrade {fed.retired_tree_note_count} Retired"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: is_busy,
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    let f = fid_scan.clone();
                                                    mint_busy_fed.set(Some(f.clone()));
                                                    mint_feedback.set(None);
                                                    spawn(async move {
                                                        match scruple::restore_ecash_federation(Some(&f)).await {
                                                            Ok(sum) => mint_feedback.set(Some(Ok(format!(
                                                                "Seed scan complete: {} note(s) restored ({}).",
                                                                sum.unspent_notes_restored,
                                                                format_scruple_unit(sum.restored_balance_grains, unit)
                                                            )))),
                                                            Err(e) => mint_feedback.set(Some(Err(e))),
                                                        }
                                                        mint_busy_fed.set(None);
                                                    });
                                                },
                                                "Rescan Seed"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                onclick: move |_| {
                                                    cap_edit_fed.set(Some(fid_cap.clone()));
                                                    cap_input.set(String::new());
                                                },
                                                "Soft Cap"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                onclick: move |_| {
                                                    proxy_edit_fed.set(Some(fid_proxy.clone()));
                                                    proxy_input.set(cur_proxy.clone());
                                                },
                                                "CORS Proxy"
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: !can_leave || is_busy,
                                                title: if can_leave { "Remove this mint" } else { "Withdraw balance to 0 before leaving" },
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-medium text-destructive hover:bg-destructive/10 disabled:opacity-40 cursor-pointer",
                                                onclick: move |_| {
                                                    leave_confirm_fed.set(Some((fid_leave.clone(), name_leave.clone())));
                                                },
                                                TrashIcon { class: "w-3 h-3".to_string() }
                                                "Leave"
                                            }
                                        }

                                        if cap_editing {
                                            {
                                                let f = fid.clone();
                                                rsx! {
                                                    div { class: "flex items-center gap-2 pt-1",
                                                        input {
                                                            r#type: "text",
                                                            class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs",
                                                            placeholder: if in_xsl { "New soft cap in XSL (e.g. 100)" } else { "New soft cap in grains" },
                                                            value: "{cap_input.read()}",
                                                            oninput: move |evt| cap_input.set(evt.value()),
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                            onclick: move |_| {
                                                                let f = f.clone();
                                                                match parse_scruple_input_to_grains(&cap_input.peek(), in_xsl) {
                                                                    Ok(g) => {
                                                                        cap_edit_fed.set(None);
                                                                        spawn(async move {
                                                                            match scruple::set_soft_balance_cap(&f, g).await {
                                                                                Ok(()) => mint_feedback.set(Some(Ok("Updated soft balance limit.".to_string()))),
                                                                                Err(e) => mint_feedback.set(Some(Err(e))),
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => mint_feedback.set(Some(Err(e))),
                                                                }
                                                            },
                                                            "Save"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-1.5 text-[11px] text-muted-foreground hover:bg-accent rounded-lg cursor-pointer",
                                                            onclick: move |_| cap_edit_fed.set(None),
                                                            "Cancel"
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if proxy_editing {
                                            {
                                                let f = fid.clone();
                                                rsx! {
                                                    div { class: "flex items-center gap-2 pt-1",
                                                        input {
                                                            r#type: "text",
                                                            class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs",
                                                            placeholder: "https://your-cors-proxy.example (empty to clear)",
                                                            value: "{proxy_input.read()}",
                                                            oninput: move |evt| proxy_input.set(evt.value()),
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                            onclick: move |_| {
                                                                let f = f.clone();
                                                                let p = proxy_input.peek().trim().to_string();
                                                                proxy_edit_fed.set(None);
                                                                spawn(async move {
                                                                    let opt = (!p.is_empty()).then_some(p);
                                                                    match scruple::set_federation_cors_proxy(&f, opt).await {
                                                                        Ok(()) => mint_feedback.set(Some(Ok("Updated CORS proxy.".to_string()))),
                                                                        Err(e) => mint_feedback.set(Some(Err(e))),
                                                                    }
                                                                });
                                                            },
                                                            "Save"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-1.5 text-[11px] text-muted-foreground hover:bg-accent rounded-lg cursor-pointer",
                                                            onclick: move |_| proxy_edit_fed.set(None),
                                                            "Cancel"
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

            // ══════════════════════════════════════════════════════════════
            // 2. Nostr Scruple Tips (kind:10022 / kind:9322) + B12 Recovery
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        SparklesIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Nostr Scruple Tips"
                        }
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium {tip_badge_cls}",
                            if my_cfg.is_some() {
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                            }
                            "{tip_badge_text}"
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: *rotating_key.read() || is_sub_seed,
                        class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                        onclick: move |_| rotate_confirm_open.set(true),
                        "Rotate Tip Key"
                    }
                }

                if is_sub_seed {
                    div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-xs text-amber-900 dark:text-amber-100",
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        span {
                            "Nostr Tips (kind:10022 / kind:9322) and NIP-A3 publishing are paused on isolated SIP-0003 sub-seed compartments. Switch back to your Root Wallet to advertise tip keys or claim tips."
                        }
                    }
                }

                if let Some(ref pk) = tip_pk {
                    div { class: "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                        div { class: "min-w-0",
                            span { class: "text-[11px] text-muted-foreground block",
                                "Active SQIsign Receiving Lock Key (83 bytes)"
                            }
                            span { class: "font-mono text-foreground", "{truncate_mid(pk, 16, 12)}" }
                        }
                        CopyButton {
                            value: pk.clone(),
                            label: Some("Copy Key".to_string()),
                            icon: true,
                        }
                    }
                }

                // NIP-A3 Scruple L1 Payment Target (kind:10133)
                if let Some(addr) = published_nipa3_l1.as_ref().or(current_l1_addr.as_ref()) {
                    {
                        let addr_owned = addr.clone();
                        let l1_for_pub = current_l1_addr.clone();
                        let is_nipa3_published = published_nipa3_l1.is_some();
                        rsx! {
                            div { class: "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                div { class: "min-w-0",
                                    div { class: "flex items-center gap-1.5",
                                        span { class: "text-[11px] text-muted-foreground",
                                            "NIP-A3 Scruple L1 Target (kind:10133)"
                                        }
                                        if is_nipa3_published {
                                            span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-medium",
                                                "Published"
                                            }
                                        }
                                    }
                                    span { class: "font-mono text-foreground", "{truncate_mid(&addr_owned, 16, 10)}" }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    CopyButton {
                                        value: addr_owned,
                                        label: Some("Copy".to_string()),
                                        icon: true,
                                    }
                                    if let Some(target_l1) = l1_for_pub {
                                        button {
                                            r#type: "button",
                                            disabled: *tips_publishing.read(),
                                            class: "px-2.5 py-1 rounded-lg border border-teal-500/35 bg-teal-500/10 hover:bg-teal-500/20 text-teal-700 dark:text-teal-300 text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let a = target_l1.clone();
                                                tips_publishing.set(true);
                                                tips_feedback.set(None);
                                                spawn(async move {
                                                    match scruple::publish_my_l1_payto_address(&a).await {
                                                        Ok(canonical) => tips_feedback.set(Some(Ok(format!(
                                                            "Published NIP-A3 Scruple L1 address ({}) to relays & indexers!",
                                                            truncate_mid(&canonical, 14, 8)
                                                        )))),
                                                        Err(e) => tips_feedback.set(Some(Err(e))),
                                                    }
                                                    tips_publishing.set(false);
                                                });
                                            },
                                            if is_nipa3_published { "Re-Sync NIP-A3" } else { "Publish NIP-A3" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "space-y-2.5",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground",
                            "Optional Custom Tip Relays (leave blank to use your NIP-65 read relays)"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "wss://relay.damus.io, wss://nos.lol",
                            value: "{relays_input.read()}",
                            oninput: move |evt| relays_input.set(evt.value()),
                        }
                    }
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: prefs.tips_auto_claim,
                                onchange: move |evt| {
                                    let next = evt.checked();
                                    scruple::update_scruple_prefs(move |p| p.tips_auto_claim = next);
                                },
                            }
                            span { "Auto-claim incoming tips into Spending" }
                        }
                        button {
                            r#type: "button",
                            disabled: *tips_publishing.read() || feds.is_empty(),
                            class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                let raw = relays_input.peek().clone();
                                let list: Vec<String> = raw
                                    .split([',', '\n'])
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                tips_publishing.set(true);
                                tips_feedback.set(None);
                                spawn(async move {
                                    match scruple::publish_my_tip_config(Some(list)).await {
                                        Ok(_) => tips_feedback.set(Some(Ok(
                                            "Published kind:10022 Tip Config to relays & indexers!".to_string(),
                                        ))),
                                        Err(e) => tips_feedback.set(Some(Err(e))),
                                    }
                                    tips_publishing.set(false);
                                });
                            },
                            if *tips_publishing.read() {
                                "Publishing…"
                            } else if my_cfg.is_some() {
                                "Update kind:10022"
                            } else {
                                "Publish kind:10022"
                            }
                        }
                    }
                }

                if let Some(ref fb) = *tips_feedback.read() {
                    match fb {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }

                // B12 Stranded Unsent Tips Recovery List
                if !unsent_tips.is_empty() {
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        div { class: "flex items-center gap-2 text-xs font-semibold text-amber-700 dark:text-amber-300",
                            AlertTriangleIcon { class: "w-4 h-4".to_string() }
                            span { "Stranded Unsent Tips ({unsent_tips.len()})" }
                        }
                        for ut in unsent_tips.iter() {
                            {
                                let uid_retry = ut.id.clone();
                                let uid_copy = ut.id.clone();
                                let uid_reclaim = ut.id.clone();
                                let uid_dismiss = ut.id.clone();
                                rsx! {
                                    div {
                                        key: "{ut.id}",
                                        class: "rounded-xl border border-amber-500/35 bg-amber-500/[0.06] p-3 space-y-2 text-xs",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            div { class: "space-y-0.5",
                                                p { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{format_scruple_unit(ut.amount_grains, unit)} → {truncate_mid(&ut.recipient_pubkey, 10, 6)}"
                                                }
                                                p { class: "text-[11px] text-muted-foreground", "{ut.last_error}" }
                                            }
                                            div { class: "flex flex-wrap items-center gap-1.5",
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold cursor-pointer",
                                                    onclick: move |_| {
                                                        let id = uid_retry.clone();
                                                        tips_feedback.set(None);
                                                        spawn(async move {
                                                            match scruple::retry_publish_unsent_tip(&id).await {
                                                                Ok(()) => tips_feedback.set(Some(Ok("Published stranded tip to Nostr!".to_string()))),
                                                                Err(e) => tips_feedback.set(Some(Err(e))),
                                                            }
                                                        });
                                                    },
                                                    "Retry Publish"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                    onclick: move |_| {
                                                        let id = uid_copy.clone();
                                                        spawn(async move {
                                                            if let Ok(tok) = scruple::get_unsent_tip_token(&id).await {
                                                                copied_unsent_token.set(Some(tok));
                                                            }
                                                        });
                                                    },
                                                    "Show Token"
                                                }
                                                if ut.locktime > 0 {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                        onclick: move |_| {
                                                            let id = uid_reclaim.clone();
                                                            spawn(async move {
                                                                match scruple::reclaim_unsent_tip_refund(&id).await {
                                                                    Ok(amt) => tips_feedback.set(Some(Ok(format!(
                                                                        "Reclaimed {} refund!",
                                                                        format_scruple_unit(amt, unit)
                                                                    )))),
                                                                    Err(e) => tips_feedback.set(Some(Err(e))),
                                                                }
                                                            });
                                                        },
                                                        "Reclaim Refund"
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2 py-1 rounded-lg text-[11px] text-muted-foreground hover:text-destructive cursor-pointer",
                                                    onclick: move |_| {
                                                        let id = uid_dismiss.clone();
                                                        spawn(async move {
                                                            let _ = scruple::dismiss_unsent_tip(&id).await;
                                                        });
                                                    },
                                                    "Dismiss"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(ref raw_tok) = *copied_unsent_token.read() {
                            div { class: "p-2.5 rounded-xl bg-muted/40 border border-border space-y-2 text-[11px]",
                                p { class: "font-mono break-all select-all max-h-20 overflow-y-auto", "{raw_tok}" }
                                CopyButton {
                                    value: raw_tok.clone(),
                                    label: Some("Copy Stranded Token".to_string()),
                                    icon: true,
                                }
                            }
                        }
                    }
                }

                // Manual Incoming Tips Inbox (when any failed or pending)
                if !pending_tips.is_empty() {
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        h3 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Recent Incoming Tips ({pending_tips.len()})"
                        }
                        div { class: "divide-y divide-border/60",
                            for tip in pending_tips.iter().take(10) {
                                {
                                    let eid = tip.event_id.clone();
                                    let can_claim = matches!(
                                        tip.status,
                                        PendingTipStatus::Pending | PendingTipStatus::Failed(_)
                                    );
                                    let is_claiming =
                                        matches!(tip.status, PendingTipStatus::Claiming);
                                    let is_claimed =
                                        matches!(tip.status, PendingTipStatus::Claimed);
                                    let failed_reason = match &tip.status {
                                        PendingTipStatus::Failed(reason) => Some(reason.clone()),
                                        _ => None,
                                    };
                                    rsx! {
                                        div {
                                            key: "{tip.event_id}",
                                            class: "py-2 flex items-center justify-between gap-2 text-xs",
                                            div { class: "min-w-0 space-y-0.5",
                                                div { class: "flex items-center gap-2 min-w-0",
                                                    span { class: "font-mono font-semibold text-teal-600 dark:text-teal-400 tabular-nums shrink-0",
                                                        "+{format_scruple_unit(tip.amount_grains, unit)}"
                                                    }
                                                    if !tip.comment.trim().is_empty() {
                                                        span { class: "text-muted-foreground truncate", "{tip.comment}" }
                                                    }
                                                }
                                                if let Some(ref reason) = failed_reason {
                                                    p { class: "text-[11px] text-destructive truncate", "{reason}" }
                                                }
                                            }
                                            if is_claimed {
                                                span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold shrink-0",
                                                    "Claimed"
                                                }
                                            } else if can_claim || is_claiming {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_claiming || is_sub_seed,
                                                    title: if is_sub_seed {
                                                        "Switch back to Root compartment to claim incoming tips"
                                                    } else {
                                                        "Claim this incoming Scruple tip"
                                                    },
                                                    class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer disabled:opacity-50 shrink-0",
                                                    onclick: move |_| {
                                                        let event_id = eid.clone();
                                                        tips_feedback.set(None);
                                                        spawn(async move {
                                                            match scruple::claim_pending_tip(&event_id).await {
                                                                Ok(res) if res.already_claimed => {
                                                                    tips_feedback.set(Some(Ok(
                                                                        "Tip was already claimed.".to_string(),
                                                                    )));
                                                                }
                                                                Ok(res) => tips_feedback.set(Some(Ok(format!(
                                                                    "Claimed {} tip!",
                                                                    format_scruple_unit(res.amount_grains, unit)
                                                                )))),
                                                                Err(e) => tips_feedback.set(Some(Err(e))),
                                                            }
                                                        });
                                                    },
                                                    if is_claiming { "Claiming…" } else { "Claim" }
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

            // ══════════════════════════════════════════════════════════════
            // 3. Network & Electrum Endpoint
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        ShieldIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground", "Network & Electrum" }
                    }
                    span { class: "px-2.5 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium tabular-nums",
                        "{transport_label} · Block #{chain_height} · {net_dsproofs} network DSProof(s)"
                    }
                }
                div { class: "flex flex-col sm:flex-row gap-2",
                    input {
                        r#type: "text",
                        class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                        value: "{electrum_input.read()}",
                        oninput: move |evt| electrum_input.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        disabled: *electrum_busy.read(),
                        class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let url = electrum_input.peek().trim().to_string();
                            electrum_busy.set(true);
                            electrum_msg.set(None);
                            spawn(async move {
                                match scruple::set_electrum_url(&url).await {
                                    Ok(()) => electrum_msg.set(Some(Ok("Updated Electrum endpoint & reconnected!".to_string()))),
                                    Err(e) => electrum_msg.set(Some(Err(e))),
                                }
                                electrum_busy.set(false);
                            });
                        },
                        if *electrum_busy.read() { "Connecting…" } else { "Save & Reconnect" }
                    }
                }
                if let Some(ref msg) = *electrum_msg.read() {
                    match msg {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }

                // Web WASM Global Default CORS Proxy (opt-in, encrypted NIP-78 synced, ignored on Desktop/Android)
                div { class: "pt-3 border-t border-border/60 space-y-2",
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        span { class: "text-xs font-semibold text-foreground",
                            "Global Default Web CORS Proxy (Optional)"
                        }
                        span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium",
                            "Web Browser Only · Ignored on Desktop & Android"
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                        "Direct browser connections are always tried first when blank. If a federation gateway lacks browser CORS headers, configure your own HTTPS CORS proxy here (overridable per mint). Privacy note: a CORS proxy can observe your IP address and request timing, while M-of-N ML-DSA-65 attestations and STARK proofs still prevent fund theft or balance forgery."
                    }
                    div { class: "flex flex-col sm:flex-row gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "https://your-cors-proxy.example (leave blank for direct)",
                            value: "{global_cors_input.read()}",
                            oninput: move |evt| global_cors_input.set(evt.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: *global_cors_busy.read(),
                            class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                let proxy = global_cors_input.peek().trim().to_string();
                                let test_gw = feds
                                    .first()
                                    .and_then(|f| f.guardian_urls.first().cloned())
                                    .unwrap_or_else(|| DEFAULT_FEDERATION_URL.to_string());
                                global_cors_busy.set(true);
                                global_cors_msg.set(None);
                                spawn(async move {
                                    if proxy.is_empty() {
                                        match scruple::set_default_cors_proxy(None).await {
                                            Ok(()) => global_cors_msg.set(Some(Ok(
                                                "Cleared global CORS proxy (using direct browser fetch)."
                                                    .to_string(),
                                            ))),
                                            Err(e) => global_cors_msg.set(Some(Err(e))),
                                        }
                                    } else {
                                        match scruple::test_and_save_default_cors_proxy(&proxy, &test_gw).await {
                                            Ok(detail) => global_cors_msg.set(Some(Ok(detail))),
                                            Err(e) => global_cors_msg.set(Some(Err(e))),
                                        }
                                    }
                                    global_cors_busy.set(false);
                                });
                            },
                            if *global_cors_busy.read() { "Testing…" } else { "Test & Save" }
                        }
                        if !global_cors_input.read().trim().is_empty() || prefs.default_cors_proxy_url.is_some() {
                            button {
                                r#type: "button",
                                disabled: *global_cors_busy.read(),
                                class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    global_cors_busy.set(true);
                                    global_cors_msg.set(None);
                                    spawn(async move {
                                        match scruple::set_default_cors_proxy(None).await {
                                            Ok(()) => {
                                                global_cors_input.set(String::new());
                                                last_synced_global_cors.set(String::new());
                                                global_cors_msg.set(Some(Ok("Cleared global CORS proxy.".to_string())));
                                            }
                                            Err(e) => global_cors_msg.set(Some(Err(e))),
                                        }
                                        global_cors_busy.set(false);
                                    });
                                },
                                "Clear"
                            }
                        }
                    }
                    if let Some(ref msg) = *global_cors_msg.read() {
                        match msg {
                            Ok(ok) => rsx! {
                                p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                            },
                            Err(err) => rsx! {
                                p { class: "text-xs text-destructive break-words", "{err}" }
                            },
                        }
                    }
                }
            }

            // ══════════════════════════════════════════════════════════════
            // 3b. Merchant ScruplePay Store Connector (Optional, Encrypted Vault)
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        ShieldIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Merchant ScruplePay Connector (Optional)"
                        }
                    }
                    if scruplepay_connector.is_some() {
                        span { class: "px-2.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-semibold",
                            "Connected"
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Connect your self-hosted ScruplePay store with a least-privilege API key (invoices:write, invoices:read, store:read) to issue 1-click hosted checkouts in Marketplace Seller Orders with watch-only cold custody. Your sp_… key is stored strictly inside your encrypted Scruple vault."
                }
                if let Some(ref conn) = scruplepay_connector {
                    div { class: "rounded-xl border border-border bg-muted/25 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                        div { class: "space-y-0.5 min-w-0",
                            p { class: "font-semibold text-foreground truncate",
                                "{conn.store_name.as_deref().unwrap_or(&conn.store_id)}"
                            }
                            p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                "{conn.base_url} · store {conn.store_id}"
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *sp_busy.read(),
                            class: "px-3 py-1.5 rounded-lg border border-destructive/40 text-destructive hover:bg-destructive/10 text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                sp_busy.set(true);
                                sp_msg.set(None);
                                spawn(async move {
                                    match scruple::scruplepay::clear_merchant_scruplepay_connector().await {
                                        Ok(()) => sp_msg.set(Some(Ok("Disconnected ScruplePay merchant connector.".to_string()))),
                                        Err(e) => sp_msg.set(Some(Err(e))),
                                    }
                                    sp_busy.set(false);
                                });
                            },
                            "Disconnect"
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                        input {
                            r#type: "text",
                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "https://pay.yourstore.com",
                            value: "{sp_url_input.read()}",
                            oninput: move |evt| sp_url_input.set(evt.value()),
                        }
                        input {
                            r#type: "text",
                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "Store ID (e.g. st_01abc...)",
                            value: "{sp_store_id_input.read()}",
                            oninput: move |evt| sp_store_id_input.set(evt.value()),
                        }
                    }
                    div { class: "flex flex-col sm:flex-row gap-2",
                        input {
                            r#type: "password",
                            autocomplete: "off",
                            class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "Scoped API key (sp_...)",
                            value: "{sp_api_key_input.read()}",
                            oninput: move |evt| sp_api_key_input.set(evt.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: *sp_busy.read()
                                || sp_url_input.read().trim().is_empty()
                                || sp_store_id_input.read().trim().is_empty()
                                || sp_api_key_input.read().trim().is_empty(),
                            class: "px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                            onclick: move |_| {
                                let base = sp_url_input.peek().clone();
                                let sid = sp_store_id_input.peek().clone();
                                let key = sp_api_key_input.peek().clone();
                                sp_busy.set(true);
                                sp_msg.set(None);
                                spawn(async move {
                                    match scruple::scruplepay::save_merchant_scruplepay_connector(base, sid, key).await {
                                        Ok(summary) => {
                                            sp_api_key_input.set(String::new());
                                            sp_msg.set(Some(Ok(format!(
                                                "Verified & encrypted ScruplePay connector for {}.",
                                                summary.store_name.as_deref().unwrap_or(&summary.store_id)
                                            ))));
                                        }
                                        Err(e) => sp_msg.set(Some(Err(e))),
                                    }
                                    sp_busy.set(false);
                                });
                            },
                            if *sp_busy.read() { "Verifying…" } else { "Verify & Save" }
                        }
                    }
                }
                if let Some(ref msg) = *sp_msg.read() {
                    match msg {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }
            }

            // ══════════════════════════════════════════════════════════════
            // 3c. SIP-0003 Sub-Seed Compartments
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        KeyIcon { class: "w-4 h-4 text-amber-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Sub-Seed Compartments (SIP-0003)"
                        }
                    }
                    span {
                        class: if is_sub_seed {
                            "px-2.5 py-0.5 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-200 text-[11px] font-semibold font-mono"
                        } else {
                            "px-2.5 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[11px] font-semibold"
                        },
                        "Active: {active_short_label}"
                    }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Compartmentalize allowances, hot devices, or travel budgets with deterministic SIP-0003 sub-seeds (xslsubA…). Each compartment has isolated Spending eCash, Saving L1 keys, and local vault storage — compromising a sub-seed never exposes your 24-word Root Wallet or sibling slots."
                }

                // Active & Saved Compartments Switcher
                div { class: "space-y-2 text-xs",
                    // Primary Root Wallet Row
                    if has_root_key {
                        div {
                            class: if active_compartment.is_root() {
                                "rounded-xl border border-teal-500/45 bg-teal-500/[0.06] p-3 flex flex-wrap items-center justify-between gap-2"
                            } else {
                                "rounded-xl border border-border bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2"
                            },
                            div { class: "space-y-0.5",
                                div { class: "flex items-center gap-1.5",
                                    span { class: "font-semibold text-foreground", "Primary Root Wallet" }
                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-mono",
                                        "24-word Root"
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Full Nostr Tips, unified portfolio balance cache, and SIP-0003 child slot derivation."
                                }
                            }
                            if active_compartment.is_root() {
                                span { class: "px-2.5 py-1 rounded-lg bg-teal-500/15 text-teal-700 dark:text-teal-300 text-[11px] font-semibold",
                                    "Active"
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    disabled: *subseed_busy.read(),
                                    class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        subseed_busy.set(true);
                                        subseed_msg.set(None);
                                        spawn(async move {
                                            match scruple::switch_compartment(ScrupleCompartmentRef::Root).await {
                                                Ok(()) => subseed_msg.set(Some(Ok("Switched to Primary Root Wallet.".to_string()))),
                                                Err(e) => subseed_msg.set(Some(Err(e))),
                                            }
                                            subseed_busy.set(false);
                                        });
                                    },
                                    "Switch"
                                }
                            }
                        }
                    }

                    // Derived Compartments (secret-free metadata synced in prefs)
                    {
                        let show_arch = *show_archived_slots.read();
                        let archived_count = prefs.derived_compartments.iter().filter(|m| m.archived).count();
                        let visible_derived: Vec<_> = prefs
                            .derived_compartments
                            .iter()
                            .filter(|m| show_arch || !m.archived || m.target == active_compartment)
                            .cloned()
                            .collect();
                        rsx! {
                            if !visible_derived.is_empty() || archived_count > 0 {
                                div { class: "space-y-1.5 pt-1",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Derived Sub-Seed Slots ({prefs.derived_compartments.len()})"
                                        }
                                        if archived_count > 0 {
                                            button {
                                                r#type: "button",
                                                class: "text-[11px] text-teal-600 dark:text-teal-400 hover:underline cursor-pointer",
                                                onclick: move |_| {
                                                    let next = !*show_archived_slots.peek();
                                                    show_archived_slots.set(next);
                                                },
                                                if show_arch { "Hide Archived" } else { "Show Archived ({archived_count})" }
                                            }
                                        }
                                    }
                                    for meta in visible_derived.iter() {
                                        {
                                            let target = meta.target.clone();
                                            let target_switch = target.clone();
                                            let target_rename = target.clone();
                                            let slot_idx = target.subseed_index().unwrap_or(1);
                                            let lbl = meta.label.clone();
                                            let lbl_exp = lbl.clone();
                                            let lbl_ren = lbl.clone();
                                            let is_active = active_compartment == target;
                                            let is_arch = meta.archived;
                                            let is_renaming = renaming_target.read().as_ref() == Some(&target);
                                            rsx! {
                                                div {
                                                    key: "der-{slot_idx}",
                                                    class: if is_active {
                                                        "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2"
                                                    } else {
                                                        "rounded-xl border border-border bg-muted/15 p-3 space-y-2"
                                                    },
                                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                                        div { class: "min-w-0 space-y-0.5",
                                                            div { class: "flex items-center gap-1.5 flex-wrap",
                                                                span { class: "font-semibold text-foreground", "{lbl}" }
                                                                span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-800 dark:text-amber-200 text-[10px] font-mono font-semibold",
                                                                    "Slot #{slot_idx}"
                                                                }
                                                                if !meta.fingerprint_hex.is_empty() {
                                                                    span { class: "font-mono text-[10px] text-muted-foreground",
                                                                        "fp:{meta.fingerprint_hex}"
                                                                    }
                                                                }
                                                                if is_arch {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px]",
                                                                        "Archived"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex flex-wrap items-center gap-1.5",
                                                            if is_active {
                                                                span { class: "px-2 py-1 rounded-lg bg-amber-500/20 text-amber-900 dark:text-amber-200 text-[11px] font-semibold",
                                                                    "Active"
                                                                }
                                                            } else if has_root_key {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *subseed_busy.read(),
                                                                    class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let t = target_switch.clone();
                                                                        subseed_busy.set(true);
                                                                        subseed_msg.set(None);
                                                                        spawn(async move {
                                                                            match scruple::switch_compartment(t).await {
                                                                                Ok(()) => subseed_msg.set(Some(Ok(format!("Switched to Slot #{slot_idx}.")))),
                                                                                Err(e) => subseed_msg.set(Some(Err(e))),
                                                                            }
                                                                            subseed_busy.set(false);
                                                                        });
                                                                    },
                                                                    "Switch"
                                                                }
                                                            }
                                                            if active_compartment.is_root() {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *subseed_busy.read(),
                                                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                                                    onclick: move |_| {
                                                                        let l = lbl_exp.clone();
                                                                        subseed_busy.set(true);
                                                                        subseed_msg.set(None);
                                                                        spawn(async move {
                                                                            match scruple::derive_sub_seed_compartment(slot_idx, l.clone()).await {
                                                                                Ok((idx, tok)) => {
                                                                                    export_modal_data.set(Some((idx, l, tok)));
                                                                                }
                                                                                Err(e) => subseed_msg.set(Some(Err(e))),
                                                                            }
                                                                            subseed_busy.set(false);
                                                                        });
                                                                    },
                                                                    "Export Token"
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                                onclick: move |_| {
                                                                    renaming_target.set(Some(target_rename.clone()));
                                                                    rename_input.set(lbl_ren.clone());
                                                                },
                                                                "Rename"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                                onclick: move |_| {
                                                                    scruple::set_derived_compartment_archived(slot_idx, !is_arch);
                                                                },
                                                                if is_arch { "Restore" } else { "Archive" }
                                                            }
                                                        }
                                                    }
                                                    if is_renaming {
                                                        {
                                                            let t_save = target.clone();
                                                            rsx! {
                                                                div { class: "flex items-center gap-2 pt-1",
                                                                    input {
                                                                        r#type: "text",
                                                                        class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                                        value: "{rename_input.read()}",
                                                                        oninput: move |evt| rename_input.set(evt.value()),
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                                        onclick: move |_| {
                                                                            if let Err(e) = scruple::rename_compartment(&t_save, rename_input.peek().clone()) {
                                                                                subseed_msg.set(Some(Err(e)));
                                                                            } else {
                                                                                renaming_target.set(None);
                                                                            }
                                                                        },
                                                                        "Save"
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-1.5 text-[11px] text-muted-foreground cursor-pointer",
                                                                        onclick: move |_| renaming_target.set(None),
                                                                        "Cancel"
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
                    }

                    // Imported Sub-Seed Compartments (local device keychain only)
                    if !imported_compartments.is_empty() {
                        div { class: "space-y-1.5 pt-1",
                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                "Imported Sub-Seeds ({imported_compartments.len()} · Local Keychain Only)"
                            }
                            for meta in imported_compartments.iter() {
                                {
                                    let target = meta.target.clone();
                                    let target_switch = target.clone();
                                    let target_rename = target.clone();
                                    let cid = match &target {
                                        ScrupleCompartmentRef::Imported { compartment_id, .. } => {
                                            compartment_id.clone()
                                        }
                                        _ => String::new(),
                                    };
                                    let slot_idx = target.subseed_index().unwrap_or(1);
                                    let lbl = meta.label.clone();
                                    let lbl_ren = lbl.clone();
                                    let lbl_rm = lbl.clone();
                                    let is_active = active_compartment == target;
                                    let is_renaming = renaming_target.read().as_ref() == Some(&target);
                                    rsx! {
                                        div {
                                            key: "imp-{cid}",
                                            class: if is_active {
                                                "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2"
                                            } else {
                                                "rounded-xl border border-border bg-muted/15 p-3 space-y-2"
                                            },
                                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                                div { class: "min-w-0 flex items-center gap-1.5 flex-wrap",
                                                    span { class: "font-semibold text-foreground", "{lbl}" }
                                                    span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-800 dark:text-amber-200 text-[10px] font-mono font-semibold",
                                                        "Imported #{slot_idx}"
                                                    }
                                                    if !meta.fingerprint_hex.is_empty() {
                                                        span { class: "font-mono text-[10px] text-muted-foreground",
                                                            "fp:{meta.fingerprint_hex}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5",
                                                    if is_active {
                                                        span { class: "px-2 py-1 rounded-lg bg-amber-500/20 text-amber-900 dark:text-amber-200 text-[11px] font-semibold",
                                                            "Active"
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *subseed_busy.read(),
                                                            class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                let t = target_switch.clone();
                                                                subseed_busy.set(true);
                                                                subseed_msg.set(None);
                                                                spawn(async move {
                                                                    match scruple::switch_compartment(t).await {
                                                                        Ok(()) => subseed_msg.set(Some(Ok("Switched to imported compartment.".to_string()))),
                                                                        Err(e) => subseed_msg.set(Some(Err(e))),
                                                                    }
                                                                    subseed_busy.set(false);
                                                                });
                                                            },
                                                            "Switch"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                        onclick: move |_| {
                                                            renaming_target.set(Some(target_rename.clone()));
                                                            rename_input.set(lbl_ren.clone());
                                                        },
                                                        "Rename"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg border border-destructive/40 text-destructive hover:bg-destructive/10 text-[11px] font-medium cursor-pointer",
                                                        onclick: move |_| {
                                                            remove_imported_confirm.set(Some((cid.clone(), lbl_rm.clone())));
                                                        },
                                                        "Remove"
                                                    }
                                                }
                                            }
                                            if is_renaming {
                                                {
                                                    let t_save = target.clone();
                                                    rsx! {
                                                        div { class: "flex items-center gap-2 pt-1",
                                                            input {
                                                                r#type: "text",
                                                                class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                                value: "{rename_input.read()}",
                                                                oninput: move |evt| rename_input.set(evt.value()),
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                                onclick: move |_| {
                                                                    if let Err(e) = scruple::rename_compartment(&t_save, rename_input.peek().clone()) {
                                                                        subseed_msg.set(Some(Err(e)));
                                                                    } else {
                                                                        renaming_target.set(None);
                                                                    }
                                                                },
                                                                "Save"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2 py-1.5 text-[11px] text-muted-foreground cursor-pointer",
                                                                onclick: move |_| renaming_target.set(None),
                                                                "Cancel"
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

                // SIP-0003 Actions: Root can Derive/Allocate; Sub-Seed enforces §3.2 flat hierarchy
                if active_compartment.is_root() {
                    if needs_slot_confirm {
                        div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3.5 space-y-2 text-xs text-amber-950 dark:text-amber-100",
                            div { class: "flex items-start gap-2",
                                AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                div { class: "space-y-0.5",
                                    p { class: "font-semibold",
                                        "Confirm Next SIP-0003 Slot Index After Restore (§3.5)"
                                    }
                                    p { class: "text-[11px] opacity-90",
                                        "Your Root Wallet was restored from seed. Confirm the next unused slot index (≥ {next_subseed_index}) to avoid accidentally re-issuing a previously allocated compartment."
                                    }
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                input {
                                    r#type: "number",
                                    min: "{next_subseed_index}",
                                    class: "w-28 px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs text-foreground",
                                    value: "{confirm_slot_input.read()}",
                                    oninput: move |evt| confirm_slot_input.set(evt.value()),
                                }
                                button {
                                    r#type: "button",
                                    disabled: *subseed_busy.read(),
                                    class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        let parsed = confirm_slot_input.peek().trim().parse::<u32>();
                                        let Ok(idx) = parsed else {
                                            subseed_msg.set(Some(Err("Enter a valid slot index ≥ 1.".to_string())));
                                            return;
                                        };
                                        subseed_busy.set(true);
                                        subseed_msg.set(None);
                                        spawn(async move {
                                            match scruple::confirm_next_subseed_index(idx).await {
                                                Ok(()) => subseed_msg.set(Some(Ok(format!(
                                                    "Confirmed next SIP-0003 slot starting at #{idx}."
                                                )))),
                                                Err(e) => subseed_msg.set(Some(Err(e))),
                                            }
                                            subseed_busy.set(false);
                                        });
                                    },
                                    "Confirm Next Slot"
                                }
                            }
                        }
                    }

                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-2.5 text-xs",
                        div { class: "grid grid-cols-1 sm:grid-cols-[1fr_110px] gap-2",
                            input {
                                r#type: "text",
                                class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                placeholder: "Compartment label (e.g. Travel Phone, Allowance…)",
                                value: "{derive_label.read()}",
                                oninput: move |evt| derive_label.set(evt.value()),
                            }
                            input {
                                r#type: "number",
                                min: "1",
                                class: "px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                placeholder: "Slot # (opt)",
                                value: "{derive_specific_idx.read()}",
                                oninput: move |evt| derive_specific_idx.set(evt.value()),
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: *subseed_busy.read() || needs_slot_confirm,
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let lbl = derive_label.peek().clone();
                                    subseed_busy.set(true);
                                    subseed_msg.set(None);
                                    spawn(async move {
                                        match scruple::allocate_next_sub_seed_compartment(lbl.clone()).await {
                                            Ok((idx, tok)) => {
                                                let final_lbl = if lbl.trim().is_empty() {
                                                    format!("Sub-Seed #{idx}")
                                                } else {
                                                    lbl.trim().to_string()
                                                };
                                                derive_label.set(String::new());
                                                export_modal_data.set(Some((idx, final_lbl, tok)));
                                            }
                                            Err(e) => subseed_msg.set(Some(Err(e))),
                                        }
                                        subseed_busy.set(false);
                                    });
                                },
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                "Derive Next Sub-Seed (Slot #{next_subseed_index})"
                            }
                            if !derive_specific_idx.read().trim().is_empty() {
                                button {
                                    r#type: "button",
                                    disabled: *subseed_busy.read(),
                                    class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        let Ok(idx) = derive_specific_idx.peek().trim().parse::<u32>() else {
                                            subseed_msg.set(Some(Err("Slot index must be an integer ≥ 1.".to_string())));
                                            return;
                                        };
                                        if idx == 0 {
                                            subseed_msg.set(Some(Err("SIP-0003 slot index 0 is reserved; use ≥ 1.".to_string())));
                                            return;
                                        }
                                        let lbl = derive_label.peek().clone();
                                        subseed_busy.set(true);
                                        subseed_msg.set(None);
                                        spawn(async move {
                                            match scruple::derive_sub_seed_compartment(idx, lbl.clone()).await {
                                                Ok((i, tok)) => {
                                                    let final_lbl = if lbl.trim().is_empty() {
                                                        format!("Sub-Seed #{i}")
                                                    } else {
                                                        lbl.trim().to_string()
                                                    };
                                                    derive_label.set(String::new());
                                                    derive_specific_idx.set(String::new());
                                                    export_modal_data.set(Some((i, final_lbl, tok)));
                                                }
                                                Err(e) => subseed_msg.set(Some(Err(e))),
                                            }
                                            subseed_busy.set(false);
                                        });
                                    },
                                    "Derive Specific Slot"
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: *subseed_busy.read(),
                                class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    import_modal_initial_token.set(None);
                                    import_modal_open.set(true);
                                },
                                "Import Sub-Seed Token"
                            }
                        }
                    }
                } else {
                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-2.5 text-xs",
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "SIP-0003 §3.2 flat hierarchy: child compartments cannot derive sub-seeds. Switch back to your Primary Root Wallet to allocate new slots."
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: *subseed_busy.read(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let lbl = active_short_label.clone();
                                    subseed_busy.set(true);
                                    subseed_msg.set(None);
                                    spawn(async move {
                                        match scruple::export_active_sub_seed_token().await {
                                            Ok((idx, tok)) => {
                                                export_modal_data.set(Some((idx, lbl, tok)));
                                            }
                                            Err(e) => subseed_msg.set(Some(Err(e))),
                                        }
                                        subseed_busy.set(false);
                                    });
                                },
                                KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                "Backup Active Compartment Token"
                            }
                            button {
                                r#type: "button",
                                disabled: *subseed_busy.read(),
                                class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    import_modal_initial_token.set(None);
                                    import_modal_open.set(true);
                                },
                                "Import Another Sub-Seed"
                            }
                        }
                    }
                }

                if let Some(ref msg) = *subseed_msg.read() {
                    match msg {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }
            }

            // ══════════════════════════════════════════════════════════════
            // 4. Backup & Full 24-Word Wallet Restore
            // ══════════════════════════════════════════════════════════════
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        KeyIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground", "Backup & Seed Restore" }
                    }
                    if storage_persisted == Some(false) {
                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[11px] font-medium",
                            AlertTriangleIcon { class: "w-3 h-3".to_string() }
                            "Browser Storage Not Persistent — Back Up Your 24-Word Key"
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Both your Spending eCash notes and Saving L1 coins are derived deterministically from your 24-word Scruple key. Back it up offline, or run a full restore across all discovered mints, L1 Electrum, and Nostr tips."
                }
                if has_standalone_scruple_key {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-800 dark:text-amber-200 flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "This wallet is using a standalone 24-word Scruple phrase stored locally on this device (separate from your synced unified Funding Key). Write it down offline so you never lose access."
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                        onclick: move |_| {
                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                        },
                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                        "View 24-Word Funding Key"
                    }
                    if has_standalone_scruple_key {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-amber-500/45 bg-amber-500/10 hover:bg-amber-500/20 text-xs font-semibold text-amber-800 dark:text-amber-200 cursor-pointer",
                            onclick: move |_| {
                                standalone_auto_hide_guard.bump();
                                standalone_key_revealed.set(false);
                                if let Ok(mut g) = standalone_key_words.try_write() {
                                    g.zeroize();
                                }
                                standalone_key_modal_open.set(true);
                            },
                            KeyIcon { class: "w-3.5 h-3.5".to_string() }
                            "View Standalone 24-Word Scruple Phrase"
                        }
                    }
                    if legacy_scruple_count > 0 {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                            onclick: move |_| {
                                legacy_auto_hide_guard.bump();
                                legacy_keys_revealed.set(false);
                                if let Ok(mut g) = legacy_keys_list.try_write() {
                                    for s in g.iter_mut() {
                                        s.zeroize();
                                    }
                                    g.clear();
                                }
                                legacy_keys_modal_open.set(true);
                            },
                            KeyIcon { class: "w-3.5 h-3.5".to_string() }
                            "Archived Legacy Scruple Phrases ({legacy_scruple_count})"
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: is_sub_seed,
                        title: if is_sub_seed {
                            "Switch back to Root compartment to run a full 24-word seed restore"
                        } else {
                            "Restore Scruple eCash, L1 UTXOs, and Nostr tips from your 24-word key"
                        },
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            restore_error.set(None);
                            restore_modal_open.set(true);
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Restore Wallet from Seed"
                    }
                    if l1_pending_count > 0 {
                        button {
                            r#type: "button",
                            disabled: *release_locks_busy.read(),
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-amber-500/40 bg-amber-500/10 hover:bg-amber-500/20 text-amber-800 dark:text-amber-200 text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                release_locks_msg.set(None);
                                release_locks_confirm_open.set(true);
                            },
                            AlertTriangleIcon { class: "w-3.5 h-3.5".to_string() }
                            "Release Stuck Pending Locks ({l1_pending_count})"
                        }
                    }
                }
                if is_sub_seed {
                    p { class: "text-[11px] text-muted-foreground",
                        "Full 24-word seed restore is only available in the Root compartment. Switch back to Root first."
                    }
                }
                if let Some(ref msg) = *release_locks_msg.read() {
                    match msg {
                        Ok(ok) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }
            }

            // ── Proof-of-Reserves & Solvency Health Modal (`P3-4`) ──
            Modal {
                open: reserves_modal_open,
                title: Some(reserves_title.read().clone()),
                size: ModalSize::Lg,
                on_close: move |_| reserves_modal_open.set(false),
                ModalBody {
                    div { class: "space-y-3 text-xs",
                        if let Some(ref val) = *reserves_val.read() {
                            {
                                let is_solvent = val.get("is_solvent").and_then(|v| v.as_bool());
                                let deficit = val
                                    .get("deficit_grains")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0);
                                let cold = val
                                    .get("cold_vault_balance_grains")
                                    .or_else(|| val.get("cold_balance_grains"))
                                    .and_then(|v| v.as_u64());
                                let hot = val
                                    .get("hot_vault_balance_grains")
                                    .or_else(|| val.get("hot_balance_grains"))
                                    .and_then(|v| v.as_u64());
                                let liabilities = val
                                    .get("total_liabilities_grains")
                                    .or_else(|| val.get("outstanding_liabilities_grains"))
                                    .and_then(|v| v.as_u64());
                                let cb_tripped = val
                                    .get("circuit_breaker_tripped")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                let fast_paused = val
                                    .get("fast_confirmations_paused")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                rsx! {
                                    div { class: "space-y-2.5",
                                        if let Some(solvent) = is_solvent {
                                            div {
                                                class: if solvent && deficit == 0 {
                                                    "rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-3 flex items-center justify-between gap-2 text-emerald-700 dark:text-emerald-300 font-semibold"
                                                } else {
                                                    "rounded-xl border border-destructive/50 bg-destructive/10 p-3 flex items-center justify-between gap-2 text-destructive font-semibold"
                                                },
                                                span {
                                                    if solvent && deficit == 0 {
                                                        "✓ Federation Reports Fully Solvent"
                                                    } else {
                                                        "⚠ Solvency Deficit Reported: {format_grains_exact(deficit)}"
                                                    }
                                                }
                                            }
                                        }
                                        if cb_tripped {
                                            div { class: "rounded-xl border border-destructive/50 bg-destructive/10 p-2.5 text-destructive font-semibold",
                                                "Circuit breaker tripped — mint deposits/withdrawals may be temporarily restricted."
                                            }
                                        }
                                        if fast_paused {
                                            div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-2.5 text-amber-800 dark:text-amber-200 font-medium",
                                                "Fast 0-conf/1-conf mint confirmations are currently paused by guardians."
                                            }
                                        }
                                        if cold.is_some() || hot.is_some() || liabilities.is_some() {
                                            div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                                                if let Some(c) = cold {
                                                    div { class: "rounded-xl border border-border bg-muted/30 p-2.5 space-y-0.5",
                                                        span { class: "text-[10px] uppercase tracking-wider text-muted-foreground block", "Cold Vault" }
                                                        span { class: "font-mono font-semibold text-foreground tabular-nums", "{format_scruple_unit(c, unit)}" }
                                                    }
                                                }
                                                if let Some(h) = hot {
                                                    div { class: "rounded-xl border border-border bg-muted/30 p-2.5 space-y-0.5",
                                                        span { class: "text-[10px] uppercase tracking-wider text-muted-foreground block", "Hot Vault" }
                                                        span { class: "font-mono font-semibold text-foreground tabular-nums", "{format_scruple_unit(h, unit)}" }
                                                    }
                                                }
                                                if let Some(l) = liabilities {
                                                    div { class: "rounded-xl border border-border bg-muted/30 p-2.5 space-y-0.5",
                                                        span { class: "text-[10px] uppercase tracking-wider text-muted-foreground block", "Liabilities" }
                                                        span { class: "font-mono font-semibold text-foreground tabular-nums", "{format_scruple_unit(l, unit)}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        pre { class: "p-3 rounded-xl bg-muted/40 border border-border font-mono text-[11px] overflow-x-auto max-h-80 whitespace-pre-wrap",
                            "{reserves_json.read()}"
                        }
                    }
                }
            }

            // ── Full 24-Word Restore Wizard Modal ──
            Modal {
                open: restore_modal_open,
                title: Some("Full 24-Word Scruple Restore".to_string()),
                size: ModalSize::Md,
                dismissible: !*restore_busy.read(),
                on_close: move |_| {
                    if !*restore_busy.peek() {
                        restore_modal_open.set(false);
                    }
                },
                ModalBody {
                    div { class: "space-y-3 text-xs",
                        p { class: "text-muted-foreground leading-relaxed",
                            "Scans your kind:10022 mints, the default mainnet mint ({DEFAULT_FEDERATION_URL}), any custom mint URLs below (padded privacy restore with gap 200), L1 Electrum UTXOs, and unclaimed Nostr tips."
                        }
                        div { class: "space-y-1",
                            label { class: "font-medium text-foreground block",
                                "Extra Custom Mint URLs (optional, one per line)"
                            }
                            textarea {
                                class: "w-full min-h-[76px] p-2.5 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                placeholder: "https://mint.example.org",
                                value: "{restore_extra_mints.read()}",
                                oninput: move |evt| restore_extra_mints.set(evt.value()),
                            }
                        }
                        if let Some(ref err) = *restore_error.read() {
                            p { class: "text-destructive break-words", "{err}" }
                        }
                    }
                }
                ModalFooter {
                    button {
                        r#type: "button",
                        disabled: *restore_busy.read(),
                        class: "px-3.5 py-2 rounded-xl border border-border text-xs font-medium cursor-pointer",
                        onclick: move |_| restore_modal_open.set(false),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *restore_busy.read(),
                        class: "px-4 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let extra: Vec<String> = restore_extra_mints
                                .peek()
                                .lines()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            restore_busy.set(true);
                            restore_error.set(None);
                            spawn(async move {
                                match scruple::full_wallet_restore(extra).await {
                                    Ok(_) => {
                                        restore_modal_open.set(false);
                                        restore_extra_mints.set(String::new());
                                    }
                                    Err(e) => restore_error.set(Some(e)),
                                }
                                restore_busy.set(false);
                            });
                        },
                        if *restore_busy.read() { "Restoring Wallet…" } else { "Run Full Restore" }
                    }
                }
            }

            if let Some((ref fid, ref name)) = leave_confirm_fed.read().clone() {
                {
                    let f_confirm = fid.clone();
                    rsx! {
                        ConfirmModal {
                            title: format!("Leave {name}?"),
                            message: "This federation has a 0 balance and can be re-joined at any time using its gateway URL.".to_string(),
                            confirm_text: Some("Leave Mint".to_string()),
                            cancel_text: Some("Cancel".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                let f = f_confirm.clone();
                                leave_confirm_fed.set(None);
                                spawn(async move {
                                    match scruple::remove_federation(&f).await {
                                        Ok(()) => mint_feedback.set(Some(Ok("Removed federation.".to_string()))),
                                        Err(e) => mint_feedback.set(Some(Err(e))),
                                    }
                                });
                            },
                            on_cancel: move |_| leave_confirm_fed.set(None),
                        }
                    }
                }
            }

            if *release_locks_confirm_open.read() {
                ConfirmModal {
                    title: "Release Stuck Pending L1 Locks?".to_string(),
                    message: "Marks all unconfirmed outgoing L1 transactions as locally abandoned so their UTXOs can be spent again. Only use this if you confirmed the pending transaction was evicted from the mempool; if it confirms on-chain later, the next sync reconciles it automatically.".to_string(),
                    confirm_text: Some("Release Locks".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    destructive: true,
                    busy: *release_locks_busy.read(),
                    on_confirm: move |_| {
                        release_locks_busy.set(true);
                        spawn(async move {
                            match scruple::clear_all_stale_l1_pending().await {
                                Ok(n) => release_locks_msg.set(Some(Ok(format!(
                                    "Released {n} pending L1 transaction lock(s)."
                                )))),
                                Err(e) => release_locks_msg.set(Some(Err(e))),
                            }
                            release_locks_busy.set(false);
                            release_locks_confirm_open.set(false);
                        });
                    },
                    on_cancel: move |_| release_locks_confirm_open.set(false),
                }
            }

            if *rotate_confirm_open.read() {
                ConfirmModal {
                    title: "Rotate SQIsign Tip Receiving Key?".to_string(),
                    message: "A fresh deterministic SQIsign key will be published as your active kind:10022 key. All previous keys remain preserved in pubkey_prev so in-flight tips remain claimable.".to_string(),
                    confirm_text: Some("Rotate Key".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    destructive: false,
                    busy: *rotating_key.read(),
                    on_confirm: move |_| {
                        rotating_key.set(true);
                        spawn(async move {
                            match scruple::rotate_tip_lock_key().await {
                                Ok(_) => tips_feedback.set(Some(Ok(
                                    "Rotated SQIsign tip key & preserved previous keys!".to_string(),
                                ))),
                                Err(e) => tips_feedback.set(Some(Err(e))),
                            }
                            rotating_key.set(false);
                            rotate_confirm_open.set(false);
                        });
                    },
                    on_cancel: move |_| rotate_confirm_open.set(false),
                }
            }

            if let Some((idx, ref lbl, ref tok)) = *export_modal_data.read() {
                SubSeedExportModal {
                    index: idx,
                    label: lbl.clone(),
                    initial_token: tok.clone(),
                    on_close: move |_| {
                        if let Ok(mut g) = export_modal_data.try_write() {
                            if let Some((_, _, ref mut t)) = *g {
                                t.zeroize();
                            }
                            *g = None;
                        }
                    },
                }
            }

            if *import_modal_open.read() {
                SubSeedImportModal {
                    initial_token: import_modal_initial_token.read().clone(),
                    on_close: move |_| {
                        import_modal_open.set(false);
                        import_modal_initial_token.set(None);
                    },
                    on_imported: move |_| {
                        subseed_msg.set(Some(Ok(
                            "Imported SIP-0003 sub-seed compartment into local keychain.".to_string(),
                        )));
                    },
                }
            }

            if let Some((ref cid, ref lbl)) = remove_imported_confirm.read().clone() {
                {
                    let cid_del = cid.clone();
                    rsx! {
                        ConfirmModal {
                            title: format!("Remove Imported Sub-Seed \"{lbl}\"?"),
                            message: "Deletes the xslsubA… token from this device's local keychain. Make sure you still have the xslsubA… token or the originating 24-word Root Wallet backed up before removing.".to_string(),
                            confirm_text: Some("Remove Sub-Seed".to_string()),
                            cancel_text: Some("Cancel".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                let id = cid_del.clone();
                                remove_imported_confirm.set(None);
                                subseed_busy.set(true);
                                spawn(async move {
                                    match scruple::remove_imported_compartment(&id).await {
                                        Ok(()) => subseed_msg.set(Some(Ok("Removed imported sub-seed from device keychain.".to_string()))),
                                        Err(e) => subseed_msg.set(Some(Err(e))),
                                    }
                                    subseed_busy.set(false);
                                });
                            },
                            on_cancel: move |_| remove_imported_confirm.set(None),
                        }
                    }
                }
            }

            // ── Standalone 24-Word Scruple Recovery Phrase Reveal Modal (`P0-13`) ──
            Modal {
                open: standalone_key_modal_open,
                title: Some("Standalone 24-Word Scruple Phrase".to_string()),
                size: ModalSize::Md,
                on_close: move |_| {
                    standalone_auto_hide_guard.bump();
                    standalone_key_modal_open.set(false);
                    standalone_key_revealed.set(false);
                    if let Ok(mut g) = standalone_key_words.try_write() {
                        g.zeroize();
                    }
                },
                ModalBody {
                    div { class: "space-y-3 text-xs",
                        div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 text-amber-800 dark:text-amber-200 flex items-start gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            p {
                                "This 24-word phrase controls your active Scruple Spending and Saving wallets and is stored locally on this device (not synced via Nostr relays). Write it down offline and keep it secret."
                            }
                        }
                        if !*standalone_key_revealed.read() {
                            div { class: "rounded-xl border border-border bg-muted/30 p-5 text-center space-y-3",
                                p { class: "text-muted-foreground",
                                    "Phrase hidden to prevent shoulder-surfing. Auto-hides 30 seconds after reveal."
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                                    onclick: move |_| {
                                        if let Ok(Some(phrase)) =
                                            onboarding::try_load_standalone_scruple_mnemonic()
                                        {
                                            standalone_key_words
                                                .set(Zeroizing::new(phrase.to_string()));
                                            standalone_key_revealed.set(true);
                                            let stamp = standalone_auto_hide_guard.bump();
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(30_000).await;
                                                if !standalone_auto_hide_guard.is_stale(stamp) {
                                                    standalone_key_revealed.set(false);
                                                    if let Ok(mut g) =
                                                        standalone_key_words.try_write()
                                                    {
                                                        g.zeroize();
                                                    }
                                                }
                                            });
                                        }
                                    },
                                    EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Reveal 24-Word Phrase"
                                }
                            }
                        } else {
                            {
                                let phrase_str = standalone_key_words.read().as_str().to_string();
                                let words: Vec<String> = phrase_str
                                    .split_whitespace()
                                    .map(str::to_string)
                                    .collect();
                                rsx! {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-1.5 font-mono text-[11px]",
                                        for (idx, word) in words.iter().enumerate() {
                                            div {
                                                key: "sc-standalone-{idx}",
                                                class: "px-2 py-1.5 rounded-lg border border-border bg-muted/40 flex items-center gap-1.5",
                                                span { class: "text-muted-foreground tabular-nums select-none", "{idx + 1}." }
                                                span { class: "text-foreground font-semibold select-all", "{word}" }
                                            }
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center justify-between gap-2 pt-1",
                                        CopyButton {
                                            value: phrase_str,
                                            label: Some("Copy 24-Word Phrase".to_string()),
                                            icon: true,
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                standalone_auto_hide_guard.bump();
                                                standalone_key_revealed.set(false);
                                                if let Ok(mut g) = standalone_key_words.try_write() {
                                                    g.zeroize();
                                                }
                                            },
                                            EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Hide"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ModalFooter {
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                        onclick: move |_| {
                            standalone_auto_hide_guard.bump();
                            standalone_key_modal_open.set(false);
                            standalone_key_revealed.set(false);
                            if let Ok(mut g) = standalone_key_words.try_write() {
                                g.zeroize();
                            }
                        },
                        "Close"
                    }
                }
            }

            // ── Archived Legacy 24-Word Scruple Phrases Modal (`P0-13`) ──
            Modal {
                open: legacy_keys_modal_open,
                title: Some("Archived Legacy Scruple Phrases".to_string()),
                size: ModalSize::Md,
                on_close: move |_| {
                    legacy_auto_hide_guard.bump();
                    legacy_keys_modal_open.set(false);
                    legacy_keys_revealed.set(false);
                    if let Ok(mut g) = legacy_keys_list.try_write() {
                        for s in g.iter_mut() {
                            s.zeroize();
                        }
                        g.clear();
                    }
                },
                ModalBody {
                    div { class: "space-y-3 text-xs",
                        p { class: "text-muted-foreground leading-relaxed",
                            "Superseded 24-word Scruple phrases archived automatically before replacing a standalone phrase or resolving Funding Key updates, so older Scruple funds remain recoverable."
                        }
                        if !*legacy_keys_revealed.read() {
                            div { class: "rounded-xl border border-border bg-muted/30 p-5 text-center space-y-3",
                                p { class: "text-muted-foreground",
                                    "{legacy_scruple_count} archived phrase(s) hidden. Auto-hides 30 seconds after reveal."
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                                    onclick: move |_| {
                                        let loaded: Vec<Zeroizing<String>> =
                                            onboarding::load_legacy_scruple_mnemonics()
                                                .into_iter()
                                                .map(|m| Zeroizing::new(m.to_string()))
                                                .collect();
                                        legacy_keys_list.set(loaded);
                                        legacy_keys_revealed.set(true);
                                        let stamp = legacy_auto_hide_guard.bump();
                                        spawn(async move {
                                            crate::platform::timer::sleep_ms(30_000).await;
                                            if !legacy_auto_hide_guard.is_stale(stamp) {
                                                legacy_keys_revealed.set(false);
                                                if let Ok(mut g) = legacy_keys_list.try_write() {
                                                    for s in g.iter_mut() {
                                                        s.zeroize();
                                                    }
                                                    g.clear();
                                                }
                                            }
                                        });
                                    },
                                    EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Reveal Archived Phrases"
                                }
                            }
                        } else {
                            {
                                let phrases: Vec<String> = legacy_keys_list
                                    .read()
                                    .iter()
                                    .map(|p| p.as_str().to_string())
                                    .collect();
                                rsx! {
                                    div { class: "space-y-3 max-h-80 overflow-y-auto pr-1",
                                        for (p_idx, phrase_str) in phrases.iter().enumerate() {
                                            {
                                                let words: Vec<String> = phrase_str
                                                    .split_whitespace()
                                                    .map(str::to_string)
                                                    .collect();
                                                rsx! {
                                                    div {
                                                        key: "sc-legacy-phrase-{p_idx}",
                                                        class: "rounded-xl border border-border bg-muted/20 p-3 space-y-2",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            span { class: "font-semibold text-foreground",
                                                                "Archived Phrase #{p_idx + 1}"
                                                            }
                                                            CopyButton {
                                                                value: phrase_str.clone(),
                                                                label: Some("Copy".to_string()),
                                                                icon: true,
                                                            }
                                                        }
                                                        div { class: "grid grid-cols-2 sm:grid-cols-3 gap-1 font-mono text-[11px]",
                                                            for (w_idx, word) in words.iter().enumerate() {
                                                                div {
                                                                    key: "sc-legacy-{p_idx}-{w_idx}",
                                                                    class: "px-2 py-1 rounded bg-background border border-border/70 flex items-center gap-1",
                                                                    span { class: "text-muted-foreground tabular-nums select-none", "{w_idx + 1}." }
                                                                    span { class: "text-foreground select-all", "{word}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex justify-end pt-1",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                legacy_auto_hide_guard.bump();
                                                legacy_keys_revealed.set(false);
                                                if let Ok(mut g) = legacy_keys_list.try_write() {
                                                    for s in g.iter_mut() {
                                                        s.zeroize();
                                                    }
                                                    g.clear();
                                                }
                                            },
                                            EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Hide"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ModalFooter {
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                        onclick: move |_| {
                            legacy_auto_hide_guard.bump();
                            legacy_keys_modal_open.set(false);
                            legacy_keys_revealed.set(false);
                            if let Ok(mut g) = legacy_keys_list.try_write() {
                                for s in g.iter_mut() {
                                    s.zeroize();
                                }
                                g.clear();
                            }
                        },
                        "Close"
                    }
                }
            }
        }
    }
}
