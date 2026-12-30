//! Nutzap Settings Modal Component
//!
//! UI for configuring nutzap receiving (NIP-61).
//! Allows users to:
//! - Toggle nutzap receiving on/off
//! - Select which mints to accept
//! - Configure delivery relays
//! - Toggle auto-redemption
//! - Publish/update kind:10019 event
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::utils::format::safe_slice;
use crate::utils::shorten_url;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_unit_label, is_auth_unit, normalize_cashu_unit,
};
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
use crate::components::icons::{CheckIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
#[component]
pub fn NutzapSettingsModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let my_info = cashu::MY_NUTZAP_INFO.read().clone();
    let nutzap_enabled = *cashu::NUTZAP_ENABLED.read();
    let auto_redeem = *cashu::NUTZAP_AUTO_REDEEM.read();
    let mut selected_mints = use_signal(|| {
        my_info
            .as_ref()
            .map(|info| {
                info.mints
                    .iter()
                    .map(|m| cashu::NutzapMint {
                        url: cashu::normalize_mint_url(&m.url),
                        unit: normalize_cashu_unit(&m.unit),
                    })
                    .filter(|m| !is_auth_unit(&m.unit))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                cashu::get_mints()
                    .into_iter()
                    .map(|url| cashu::NutzapMint {
                        url: cashu::normalize_mint_url(&url),
                        unit: "sat".to_string(),
                    })
                    .collect()
            })
    });
    let mut relay_input = use_signal(|| {
        my_info
            .as_ref()
            .map(|info| info.relays.join("\n"))
            .unwrap_or_else(|| "wss://relay.damus.io\nwss://nos.lol".to_string())
    });
    let mut auto_redeem_enabled = use_signal(|| auto_redeem);
    let mut dirty = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut success_message = use_signal(|| Option::<String>::None);
    let toast = consume_toast();
    // Reactively sync form fields when MY_NUTZAP_INFO or NUTZAP_AUTO_REDEEM
    // finishes hydrating from relays, unless the user already started editing.
    use_effect(move || {
        let latest_info = cashu::MY_NUTZAP_INFO.read().clone();
        let latest_auto = *cashu::NUTZAP_AUTO_REDEEM.read();
        if *dirty.peek() {
            return;
        }
        if let Some(info) = latest_info {
            selected_mints.set(
                info.mints
                    .iter()
                    .map(|m| cashu::NutzapMint {
                        url: cashu::normalize_mint_url(&m.url),
                        unit: normalize_cashu_unit(&m.unit),
                    })
                    .filter(|m| !is_auth_unit(&m.unit))
                    .collect(),
            );
            relay_input.set(info.relays.join("\n"));
        }
        auto_redeem_enabled.set(latest_auto);
    });
    // Warm capabilities for configured wallet mints so multi-unit toggles appear.
    use_hook(|| {
        for mint in cashu::get_mints() {
            if cashu::peek_mint_capabilities(&mint).is_none() {
                spawn(async move {
                    let _ = cashu::get_mint_info(&mint).await;
                });
            }
        }
    });
    let all_mints = cashu::get_mints();
    let p2pk_pubkey = cashu::get_nutzap_p2pk_pubkey().ok();
    let mut toggle_mint = move |mint_url: String| {
        dirty.set(true);
        let normalized = cashu::normalize_mint_url(&mint_url);
        let mut mints = selected_mints.write();
        if mints.iter().any(|m| cashu::mint_matches(&m.url, &normalized)) {
            mints.retain(|m| !cashu::mint_matches(&m.url, &normalized));
        } else {
            let default_unit = cashu::get_mint_available_units(&normalized)
                .into_iter()
                .find(|u| u == "sat")
                .or_else(|| {
                    cashu::get_mint_available_units(&normalized)
                        .into_iter()
                        .next()
                })
                .unwrap_or_else(|| "sat".to_string());
            mints.push(cashu::NutzapMint {
                url: normalized,
                unit: default_unit,
            });
        }
    };
    let mut toggle_mint_unit = move |mint_url: String, unit: String| {
        dirty.set(true);
        let normalized = cashu::normalize_mint_url(&mint_url);
        let norm_unit = normalize_cashu_unit(&unit);
        if is_auth_unit(&norm_unit) {
            return;
        }
        let mut mints = selected_mints.write();
        let has_entry = mints.iter().any(|m| {
            cashu::mint_matches(&m.url, &normalized) && normalize_cashu_unit(&m.unit) == norm_unit
        });
        if has_entry {
            mints.retain(|m| {
                !(cashu::mint_matches(&m.url, &normalized)
                    && normalize_cashu_unit(&m.unit) == norm_unit)
            });
        } else {
            mints.push(cashu::NutzapMint {
                url: normalized,
                unit: norm_unit,
            });
        }
    };
    let on_publish = move |_| {
        if *is_publishing.read() {
            return;
        }
        let current_wallet_mints = cashu::get_mints();
        let mut seen_pairs = std::collections::HashSet::new();
        let mints: Vec<cashu::NutzapMint> = selected_mints
            .read()
            .iter()
            .map(|entry| cashu::NutzapMint {
                url: cashu::normalize_mint_url(&entry.url),
                unit: normalize_cashu_unit(&entry.unit),
            })
            .filter(|entry| !is_auth_unit(&entry.unit))
            .filter(|entry| seen_pairs.insert((entry.url.clone(), entry.unit.clone())))
            .filter(|entry| {
                current_wallet_mints
                    .iter()
                    .any(|m| cashu::mint_matches(m, &entry.url))
            })
            .collect();
        if mints.is_empty() {
            error_message.set(Some("Please select at least one mint".to_string()));
            return;
        }
        let (relays, rejected): (Vec<String>, Vec<String>) = relay_input
            .read()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .partition(|l| nostr::types::url::RelayUrl::parse(l).is_ok());
        if !rejected.is_empty() {
            log::warn!("Rejected relay URLs (invalid scheme): {:?}", rejected);
        }
        let mut seen_relays = std::collections::HashSet::new();
        let relays: Vec<String> = relays
            .into_iter()
            .filter(|r| seen_relays.insert(r.clone()))
            .collect();
        if relays.is_empty() {
            error_message.set(Some(
                "Please enter at least one valid relay URL (wss:// or ws://)".to_string(),
            ));
            return;
        }
        let auto_redeem_setting = *auto_redeem_enabled.read();
        is_publishing.set(true);
        error_message.set(None);
        success_message.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_publish_nutzap_settings", async move {
            let outcome = cashu::publish_nutzap_info(mints, relays).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(event_id) => {
                    let msg = format!(
                        "Nutzap info published! Event: {}...",
                        safe_slice(&event_id, 12),
                    );
                    let mounted = success_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    if let Err(e) = cashu::set_nutzap_auto_redeem(auto_redeem_setting) {
                        let err_msg = format!(
                            "Auto-redeem was updated for this session, but could not be saved for restart: {}",
                            e
                        );
                        log::error!("{err_msg}");
                        if let Ok(mut w) = error_message.try_write() {
                            *w = Some(err_msg);
                        }
                    }
                    if let Err(e) = cashu::start_nutzap_subscription().await {
                        log::warn!("Failed to start nutzap subscription: {}", e);
                    }
                    if !mounted {
                        toast_api.success(msg, ToastOptions::new().duration(Duration::from_secs(4)));
                    }
                }
                Err(e) => {
                    let msg = format!("Failed to publish: {}", e);
                    let mounted = error_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    if !mounted {
                        toast_api.error(msg, ToastOptions::new().duration(Duration::from_secs(5)));
                    }
                }
            }
            if let Ok(mut w) = is_publishing.try_write() {
                *w = false;
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between sticky top-0 bg-card z-10",
                DialogTitle { class: "text-lg font-bold", "Nutzap Settings" }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-6",
                div { class: "flex items-center justify-between p-4 bg-accent/50 rounded-xl",
                    div {
                        h4 { class: "font-semibold", "Nutzap Receiving" }
                        p { class: "text-sm text-muted-foreground",
                            "Allow others to send you ecash tips via Nostr"
                        }
                    }
                    div { class: if nutzap_enabled { "px-3 py-1 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 rounded-full text-xs font-semibold" } else { "px-3 py-1 bg-muted text-muted-foreground border border-border rounded-full text-xs font-semibold" },
                        if nutzap_enabled {
                            "Enabled"
                        } else {
                            "Disabled"
                        }
                    }
                }
                if let Some(pubkey) = &p2pk_pubkey {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Your P2PK Pubkey" }
                        div { class: "px-4 py-2 bg-background border border-border rounded-lg font-mono text-xs break-all",
                            "{pubkey}"
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Others will use this pubkey to lock tokens to you"
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-semibold mb-2", "Accepted Mints" }
                    p { class: "text-xs text-muted-foreground mb-3",
                        "Select mints you want to accept nutzaps from. Senders must have tokens at one of these mints."
                    }
                    div { class: "space-y-2",
                        if all_mints.is_empty() {
                            p { class: "text-sm text-amber-600 dark:text-amber-400",
                                "No mints configured. Add a mint to your wallet first."
                            }
                        } else {
                            for mint_url in all_mints.iter() {
                                {
                                    let normalized = cashu::normalize_mint_url(mint_url);
                                    let selected_units_for_mint: Vec<String> = selected_mints
                                        .read()
                                        .iter()
                                        .filter(|m| cashu::mint_matches(&m.url, &normalized))
                                        .map(|m| normalize_cashu_unit(&m.unit))
                                        .collect();
                                    let is_selected = !selected_units_for_mint.is_empty();
                                    let mut candidate_units =
                                        cashu::get_mint_available_units(&normalized);
                                    for su in &selected_units_for_mint {
                                        if !candidate_units.contains(su) && !is_auth_unit(su) {
                                            candidate_units.push(su.clone());
                                        }
                                    }
                                    candidate_units.sort_compact_by(|a, b| {
                                        cashu_unit_sort_key(a)
                                            .cmp(&cashu_unit_sort_key(b))
                                            .then_with(|| a.cmp(b))
                                    });
                                    candidate_units.dedup();
                                    let show_unit_chips =
                                        is_selected && candidate_units.len() >= 2;
                                    let mint_url_clone = mint_url.clone();
                                    rsx! {
                                        div {
                                            key: "mint-{mint_url}",
                                            class: if is_selected { "rounded-xl border-2 border-blue-500 bg-blue-500/10 transition" } else { "rounded-xl border border-border hover:border-blue-400/60 bg-background transition" },
                                            button {
                                                r#type: "button",
                                                class: "w-full px-4 py-3 text-left cursor-pointer",
                                                onclick: move |_| toggle_mint(mint_url_clone.clone()),
                                                div { class: "flex items-center gap-3",
                                                    div { class: if is_selected { "w-5 h-5 rounded border-2 border-blue-500 bg-blue-500 flex items-center justify-center text-white shrink-0" } else { "w-5 h-5 rounded border-2 border-border shrink-0" },
                                                        if is_selected {
                                                            CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                        }
                                                    }
                                                    span { class: "font-mono text-sm truncate", {shorten_url(mint_url, 40)} }
                                                }
                                            }
                                            if show_unit_chips {
                                                div { class: "px-4 pb-3 pt-0.5 flex flex-wrap items-center gap-1.5",
                                                    span { class: "text-[11px] text-muted-foreground mr-1", "Units:" }
                                                    for unit in candidate_units.iter() {
                                                        {
                                                            let unit_active = selected_units_for_mint.iter().any(|u| u == unit);
                                                            let m_for_unit = mint_url.clone();
                                                            let u_click = unit.clone();
                                                            let lbl = format_cashu_unit_label(unit);
                                                            rsx! {
                                                                button {
                                                                    key: "unit-{mint_url}-{unit}",
                                                                    r#type: "button",
                                                                    class: if unit_active {
                                                                        "px-2 py-0.5 rounded-md border border-primary bg-primary text-primary-foreground text-[11px] font-semibold transition cursor-pointer"
                                                                    } else {
                                                                        "px-2 py-0.5 rounded-md border border-border bg-card text-muted-foreground hover:text-foreground hover:bg-accent text-[11px] font-medium transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_mint_unit(m_for_unit.clone(), u_click.clone()),
                                                                    "{lbl}"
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
                div {
                    label { class: "block text-sm font-semibold mb-2", "Delivery Relays" }
                    p { class: "text-xs text-muted-foreground mb-3",
                        "Relays where senders should publish nutzaps (one per line)"
                    }
                    textarea {
                        class: "w-full px-4 py-3 bg-background border border-border rounded-lg font-mono text-sm min-h-[100px]",
                        placeholder: "wss://relay.damus.io\nwss://nos.lol",
                        value: relay_input.read().clone(),
                        oninput: move |evt| {
                            dirty.set(true);
                            relay_input.set(evt.value());
                        },
                    }
                }
                div { class: "flex items-center justify-between py-3",
                    div {
                        label { class: "text-sm font-semibold", "Auto-redeem nutzaps" }
                        p { class: "text-xs text-muted-foreground",
                            "Automatically redeem incoming nutzaps to your wallet"
                        }
                    }
                    button {
                        role: "switch",
                        aria_checked: if *auto_redeem_enabled.read() { "true" } else { "false" },
                        aria_label: "Toggle automatic nutzap redemption",
                        class: if *auto_redeem_enabled.read() { "w-12 h-6 rounded-full bg-blue-500 relative transition-colors cursor-pointer" } else { "w-12 h-6 rounded-full bg-muted border border-border relative transition-colors cursor-pointer" },
                        onclick: move |_| {
                            dirty.set(true);
                            let current = *auto_redeem_enabled.read();
                            auto_redeem_enabled.set(!current);
                        },
                        div { class: if *auto_redeem_enabled.read() { "w-5 h-5 rounded-full bg-white absolute top-0.5 right-0.5 transition-all" } else { "w-5 h-5 rounded-full bg-white absolute top-0.5 left-0.5 transition-all" } }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        p { class: "text-sm text-destructive", "{msg}" }
                    }
                }
                if let Some(msg) = success_message.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        p { class: "text-sm text-emerald-700 dark:text-emerald-300",
                            "{msg}"
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3 sticky bottom-0 bg-card",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
                {
                    let is_disabled = *is_publishing.read() || all_mints.is_empty();
                    rsx! {
                        button {
                            class: if is_disabled { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                            disabled: is_disabled,
                            onclick: on_publish,
                            if *is_publishing.read() {
                                "Publishing..."
                            } else if nutzap_enabled {
                                "Update Settings"
                            } else {
                                "Enable Nutzaps"
                            }
                        }
                    }
                }
            }
        }
    }
}
