//! Settings Tab for `/bchwallet`: Nostr Tips & Legacy Interop, Fulcrum WSS Network,
//! Backup/Rescan/`xpub`, and Opt-In Legacy Nostr Tip Wallet Recovery.

use dioxus::prelude::*;
use nostrblue_protocol::bch_types::CURATED_FULCRUM_MAINNET_SERVERS;

use super::{format_bch_unit, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{BchIcon, KeyIcon, RefreshIcon, ShieldIcon};
use crate::stores::bch::{self, BchWalletStoreStoreExt, BCH_WALLET};
use crate::stores::onboarding;

#[component]
pub fn BchSettingsTab() -> Element {
    let store = BCH_WALLET.resolve();
    let prefs = store.prefs().read().clone();
    let active_server = store.active_server().read().clone();
    let header_sync_height = *store.header_sync_height().read();
    let header_sync_target = *store.header_sync_target().read();
    let header_sync_verified = *store.header_sync_verified().read();
    let published_tip_addr = store.published_tip_address().read().clone();
    let xpub = store.xpub().read().clone();
    let unit = prefs.display_unit;

    let mut custom_server_input = use_signal(|| prefs.custom_server_url.clone().unwrap_or_default());
    let mut busy = use_signal(|| Option::<&'static str>::None);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut show_xpub = use_signal(|| false);
    let mut tombstone_on_sweep = use_signal(|| false);

    rsx! {
        div { class: "space-y-4",
            if let Some(ref fb) = *feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                            "{ok}"
                        }
                    },
                    Err(err) => rsx! {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive break-words",
                            "{err}"
                        }
                    },
                }
            }

            // ── 1. Nostr Tips & Ecosystem Interop ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                div { class: "flex items-center gap-2",
                    BchIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Nostr Tips & Ecosystem Interop"
                    }
                }

                if let Some(ref addr) = prefs.last_published_address.as_ref().or(published_tip_addr.as_ref()) {
                    div { class: "space-y-1",
                        span { class: "text-[11px] font-medium text-muted-foreground",
                            "Published Tip Receiving Address"
                        }
                        div { class: "flex items-center justify-between gap-2 rounded-xl border border-border bg-muted/25 px-3 py-2",
                            span { class: "text-xs font-mono text-foreground truncate", "{addr}" }
                            CopyButton {
                                value: (*addr).clone(),
                                label: Some("Copy".to_string()),
                                icon: true,
                            }
                        }
                    }
                }

                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("rotate"));
                            feedback.set(None);
                            spawn(async move {
                                match bch::rotate_and_publish_tip_address().await {
                                    Ok(addr) => feedback.set(Some(Ok(format!(
                                        "Rotated and published new tip address: {}",
                                        truncate_mid(&addr, 20, 10)
                                    )))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        if *busy.read() == Some("rotate") { "Publishing…" } else { "Rotate & Publish Fresh Tip Address" }
                    }
                }

                // Toggles
                div { class: "divide-y divide-border/70 border-t border-border/70 pt-2",
                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Legacy BCH Nostr Interop Writes"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Also publish kind:30078 address, kind:0 bch_address, and best-effort kind:9735 #bch-tip receipts alongside canonical NIP-A3 & NBIP-05 events so external BCH Nostr clients recognize your profile and tips."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            checked: prefs.legacy_interop_writes,
                            onchange: move |evt| {
                                let v = evt.checked();
                                bch::update_bch_prefs(move |p| p.legacy_interop_writes = v);
                            },
                            class: "mt-0.5 rounded border-border text-emerald-600 focus:ring-emerald-500",
                        }
                    }

                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "OP_RETURN Tip Context Binding (NBT1)"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Attach a compact 24-byte BLAKE3 commitment (NBT1) in outgoing BCH tips binding the transaction to the target Nostr event (prevents cross-post txid replay; adds ~34 sats byte-cost at 1 sat/B)."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            checked: prefs.include_op_return_binding,
                            onchange: move |evt| {
                                let v = evt.checked();
                                bch::update_bch_prefs(move |p| p.include_op_return_binding = v);
                            },
                            class: "mt-0.5 rounded border-border text-emerald-600 focus:ring-emerald-500",
                        }
                    }

                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Auto-Load BCH Wallet on Login"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Keep your BCH wallet synced in the background when signed in so tipping and marketplace checkout are instant."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            checked: prefs.auto_load,
                            onchange: move |evt| {
                                let v = evt.checked();
                                bch::update_bch_prefs(move |p| p.auto_load = v);
                            },
                            class: "mt-0.5 rounded border-border text-emerald-600 focus:ring-emerald-500",
                        }
                    }

                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Use 65-byte BCH Schnorr signatures (2019-05-15)"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Opt-in: sign outgoing P2PKH transactions using deterministic 65-byte Bitcoin Cash Schnorr signatures (RFC 6979 Schnorr+SHA256) with mandatory post-sign self-verification instead of ECDSA."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            checked: prefs.use_schnorr_signatures,
                            onchange: move |evt| {
                                let v = evt.checked();
                                bch::update_bch_prefs(move |p| p.use_schnorr_signatures = v);
                            },
                            class: "mt-0.5 rounded border-border text-emerald-600 focus:ring-emerald-500",
                        }
                    }
                }
            }

            // ── 2. Fulcrum Electrum Cash Server ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                h2 { class: "text-sm font-semibold text-foreground",
                    "Fulcrum Electrum Cash Network"
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Every Fulcrum server is verified against the Bitcoin Cash mainnet block 792,772 checkpoint before syncing. Custom wss:// and Tor .onion servers are strictly pinned (no silent fallback to public servers); leave blank to use automatic failover across the curated pool."
                }
                div { class: "text-xs font-mono text-muted-foreground bg-muted/25 border border-border/80 rounded-xl px-3 py-2 truncate",
                    "Active server: {active_server}"
                }

                div { class: "flex flex-wrap gap-1.5",
                    for srv in CURATED_FULCRUM_MAINNET_SERVERS.iter() {
                        {
                            let s = (*srv).to_string();
                            let s_click = s.clone();
                            let active = active_server == s;
                            let host = s.strip_prefix("wss://").unwrap_or(&s).to_string();
                            rsx! {
                                button {
                                    key: "srv-{host}",
                                    r#type: "button",
                                    class: if active {
                                        "px-2.5 py-1 rounded-lg bg-emerald-600 text-white text-[11px] font-mono font-semibold cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-mono text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        custom_server_input.set(s_click.clone());
                                        let url = s_click.clone();
                                        busy.set(Some("server"));
                                        feedback.set(None);
                                        spawn(async move {
                                            match bch::set_custom_server_url(Some(url)).await {
                                                Ok(()) => feedback.set(Some(Ok("Switched Fulcrum server and synced!".to_string()))),
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                            busy.set(None);
                                        });
                                    },
                                    "{host}"
                                }
                            }
                        }
                    }
                }

                div { class: "flex flex-wrap items-center gap-2 pt-1",
                    input {
                        r#type: "text",
                        class: "flex-1 min-w-[200px] px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                        placeholder: "wss://your-fulcrum-node.example:50004",
                        value: "{custom_server_input.read()}",
                        oninput: move |evt| custom_server_input.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let raw = custom_server_input.peek().trim().to_string();
                            let opt = (!raw.is_empty()).then_some(raw);
                            busy.set(Some("server"));
                            feedback.set(None);
                            spawn(async move {
                                match bch::set_custom_server_url(opt).await {
                                    Ok(()) => feedback.set(Some(Ok("Fulcrum server updated & synced!".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        if *busy.read() == Some("server") { "Connecting…" } else { "Save & Connect" }
                    }
                }
                {
                    let raw_srv = custom_server_input.read().trim().to_ascii_lowercase();
                    let is_cleartext_remote = raw_srv.starts_with("ws://")
                        && !raw_srv.starts_with("ws://localhost")
                        && !raw_srv.starts_with("ws://127.0.0.1")
                        && !raw_srv.contains(".onion");
                    rsx! {
                        if is_cleartext_remote {
                            p { class: "text-[11px] text-amber-700 dark:text-amber-300",
                                "Warning: unencrypted ws:// on a public host exposes your addresses and txids to network observers. Prefer wss:// (or ws:// only over Tor .onion / localhost)."
                            }
                        }
                    }
                }

                // ASERT SPV Header Chain verification status & controls
                div { class: "pt-3 border-t border-border/70 space-y-2.5",
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "ASERT SPV Header Chain"
                            }
                            p { class: "text-[11px] text-muted-foreground",
                                if header_sync_verified && header_sync_height > 0 {
                                    "Verified locally through block #{header_sync_height} (exact aserti3-2d PoW & MTP-11)"
                                } else if header_sync_target > 0 && header_sync_height < header_sync_target {
                                    "Syncing headers: #{header_sync_height} / #{header_sync_target}"
                                } else {
                                    "Local header chain not synced yet (dual-server SPV fallback active)"
                                }
                            }
                        }
                        span {
                            class: if header_sync_verified && header_sync_height > 0 {
                                "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                            } else if header_sync_target > header_sync_height {
                                "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300"
                            } else {
                                "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground"
                            },
                            if header_sync_verified && header_sync_height > 0 {
                                "SPV Verified"
                            } else if header_sync_target > header_sync_height {
                                "Syncing…"
                            } else {
                                "Pending"
                            }
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2",
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                busy.set(Some("headers_sync"));
                                feedback.set(None);
                                spawn(async move {
                                    match bch::sync_headers_now().await {
                                        Ok(st) => {
                                            let msg = if st.synced {
                                                format!(
                                                    "SPV headers verified through block #{}.",
                                                    st.verified_height
                                                )
                                            } else {
                                                format!(
                                                    "Verified through block #{} / #{} — continuing background catch-up…",
                                                    st.verified_height, st.target_height
                                                )
                                            };
                                            feedback.set(Some(Ok(msg)));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            if *busy.read() == Some("headers_sync") { "Syncing Headers…" } else { "Sync SPV Headers" }
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                busy.set(Some("headers_reset"));
                                feedback.set(None);
                                spawn(async move {
                                    match bch::reset_header_cache().await {
                                        Ok(()) => feedback.set(Some(Ok(
                                            "Cleared local SPV header cache; re-syncing from anchor.".to_string()
                                        ))),
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("headers_reset") { "Resetting…" } else { "Reset SPV Header Cache" }
                        }
                    }
                }
            }

            // ── 3. Backup, Recovery & Watch-Only xpub ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                div { class: "flex items-center gap-2",
                    ShieldIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Backup, Rescan & Watch-Only Export"
                    }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Standard BIP-44 derivation (m/44'/145'/0'/{{0|1}}/{{index}}) — interoperable with standard BIP-39 / BIP-44 coin-type 145 Bitcoin Cash wallets using your unified Funding Recovery Phrase."
                }

                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                        onclick: move |_| {
                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                        },
                        KeyIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                        "View / Manage Funding Key"
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("rescan"));
                            feedback.set(None);
                            spawn(async move {
                                match bch::full_rescan_wallet().await {
                                    Ok(()) => feedback.set(Some(Ok("Completed full BIP-44 gap-limit rescan!".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        if *busy.read() == Some("rescan") { "Rescanning…" } else { "Full BIP-44 Rescan (Gap Limit 20)" }
                    }
                }

                if let Some(ref xpub_str) = xpub {
                    div { class: "space-y-2 pt-2 border-t border-border/70",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-medium text-foreground",
                                "Watch-Only Account Extended Public Key (xpub)"
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_xpub.peek();
                                    show_xpub.set(next);
                                },
                                if *show_xpub.read() { "Hide" } else { "Reveal xpub" }
                            }
                        }
                        if *show_xpub.read() {
                            div { class: "rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                                p { class: "text-[11px] font-mono text-foreground break-all",
                                    "{xpub_str}"
                                }
                                CopyButton {
                                    value: xpub_str.clone(),
                                    label: Some("Copy xpub".to_string()),
                                    icon: true,
                                }
                            }
                        }
                    }
                }

                // Manual legacy encrypted tip-wallet check & sweep
                div { class: "space-y-2 pt-3 border-t border-border/70",
                    p { class: "text-xs font-medium text-foreground",
                        "Legacy Encrypted Nostr Tip Wallet Recovery"
                    }
                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                        "If you previously used an encrypted NIP-44 kind:30078 tip-wallet backup on Nostr, decrypt it on demand and sweep its balance into this HD wallet."
                    }
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        label { class: "inline-flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                            input {
                                r#type: "checkbox",
                                checked: *tombstone_on_sweep.read(),
                                onchange: move |evt| tombstone_on_sweep.set(evt.checked()),
                                class: "rounded border-border text-emerald-600 focus:ring-emerald-500",
                            }
                            "Tombstone old relay backup after sweep"
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let tomb = *tombstone_on_sweep.peek();
                                busy.set(Some("legacy"));
                                feedback.set(None);
                                spawn(async move {
                                    match bch::sweep_legacy_nostr_tip_wallet(tomb).await {
                                        Ok(res) => feedback.set(Some(Ok(format!(
                                            "Swept {} from legacy tip wallet (tx {})!",
                                            format_bch_unit(res.amount_sats, unit),
                                            truncate_mid(&res.txid, 10, 8)
                                        )))),
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("legacy") { "Checking & Sweeping…" } else { "Check & Sweep Legacy Tip Wallet" }
                        }
                    }
                }
            }
        }
    }
}
