//! Calm Home Tab for `/scruplewallet`:
//! - Active In-Flight Operations Strip (`ScrupleInFlightStrip`)
//! - Compact 3-State Nostr Tips Status Card (with 1-click Scan / Setup)
//! - Recent Activity Preview (top 5 rows -> "View all Activity →")

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::{EcashTxKind, FederationStatus};

use super::{format_scruple_unit, truncate_mid, ScrupleInFlightStrip};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, ArrowRightLineIcon, CheckCircleIcon, QrCodeIcon, RefreshIcon, SparklesIcon,
};
use crate::components::qr_code::QrCodeSvg;
use crate::stores::auth_store;
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::utils::format::format_relative_time_or;

#[component]
pub fn ScrupleHomeTab(
    #[props(default)]
    just_activated: bool,
    on_open_activity: EventHandler<()>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let my_cfg = store.my_tip_config().read().clone();
    let prefs = store.prefs().read().clone();
    let local_l1_addr = store.current_l1_address().read().clone();
    let pending_tips = store.pending_tips().read().clone();
    let feds = store.federations().read().clone();
    let ecash_history = store.ecash_history().read().clone();
    let l1_history = store.l1_history().read().clone();
    let attention_feds: Vec<_> = feds
        .iter()
        .filter(|f| {
            f.status == FederationStatus::Migrating || f.retired_tree_note_count > 0
        })
        .cloned()
        .collect();

    // Auto-probe own NIP-A3 `kind:10133` targets on mount so status pills populate live.
    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    {
        let pk_for_probe = my_pk.clone();
        use_effect(use_reactive!(|pk_for_probe| {
            if !pk_for_probe.is_empty()
                && crate::stores::payto_targets_cache::peek_targets(&pk_for_probe).is_none()
            {
                let pk = pk_for_probe.clone();
                spawn(async move {
                    crate::stores::payto_targets_cache::fetch_targets(pk).await;
                });
            }
        }));
    }

    let published_nipa3_l1 = scruple::get_own_nipa3_scruple_address_tracked()
        .or_else(|| prefs.last_published_l1_payto_address.clone());
    let has_10133 = published_nipa3_l1.is_some();
    let has_10022 = my_cfg.is_some();
    let display_l1_addr = published_nipa3_l1.clone().or_else(|| local_l1_addr.clone());
    let remote_l1_conflict = published_nipa3_l1
        .as_ref()
        .zip(local_l1_addr.as_ref())
        .is_some_and(|(remote, local)| !remote.eq_ignore_ascii_case(local));

    let mut want_nipa3_l1 = use_signal(|| true);
    let mut want_ecash_10022 = use_signal(|| true);
    let mut publishing = use_signal(|| false);
    let mut checking_relays = use_signal(|| false);
    let mut show_qr = use_signal(|| false);
    let mut scanning_tips = use_signal(|| false);
    let mut publish_feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut scan_notice = use_signal(|| Option::<String>::None);

    let all_ready = has_10133 && !remote_l1_conflict && (has_10022 || feds.is_empty());
    let show_fresh_banner = just_activated && !all_ready && publish_feedback.read().is_none();

    // Build top 5 recent items across eCash + L1 for instant Home glanceability.
    #[derive(Clone)]
    struct RecentRow {
        key: String,
        title: String,
        subtitle: String,
        amount_grains: u64,
        incoming: bool,
        timestamp: u64,
    }
    let mut recent: Vec<RecentRow> = Vec::new();
    for tx in ecash_history.iter().take(8) {
        let (title, incoming) = match tx.kind {
            EcashTxKind::MintDeposit => ("Deposited to Spending", true),
            EcashTxKind::Receive => ("Received eCash", true),
            EcashTxKind::SendBearer => ("Sent Bearer eCash", false),
            EcashTxKind::SendTip => ("Sent Nostr Tip", false),
            EcashTxKind::MeltWithdraw => ("Withdrew to Saving", false),
            EcashTxKind::TreeMigration => ("Upgraded Mint Tree", false),
            EcashTxKind::Consolidation => ("Consolidated Notes", false),
            EcashTxKind::Reclaim => ("Reclaimed eCash", true),
            EcashTxKind::Restored => ("Restored from Key", true),
        };
        recent.push(RecentRow {
            key: format!("ec-{}", tx.id),
            title: title.to_string(),
            subtitle: if tx.memo.trim().is_empty() {
                "Spending".to_string()
            } else {
                tx.memo.clone()
            },
            amount_grains: tx.amount_grains,
            incoming,
            timestamp: tx.timestamp,
        });
    }
    for tx in l1_history.iter().take(6) {
        let incoming = tx.net_delta_grains >= 0;
        let abs_grains = tx.net_delta_grains.unsigned_abs();
        recent.push(RecentRow {
            key: format!("l1-{}", tx.txid),
            title: if incoming {
                "Received on Saving (L1)".to_string()
            } else {
                "Sent from Saving (L1)".to_string()
            },
            subtitle: if tx.confirmed {
                format!("Block #{}", tx.height.unwrap_or(0))
            } else {
                "Confirming in mempool".to_string()
            },
            amount_grains: abs_grains,
            incoming,
            timestamp: tx.timestamp.unwrap_or(0),
        });
    }
    recent.sort_compact_by_key(|a| std::cmp::Reverse(a.timestamp));
    recent.truncate(5);

    rsx! {
        div { class: "space-y-4",
            ScrupleInFlightStrip {}

            if !attention_feds.is_empty() {
                section { class: "rounded-2xl border border-amber-500/40 bg-amber-500/[0.06] p-4 flex flex-wrap items-center justify-between gap-3 text-xs",
                    div { class: "space-y-0.5 min-w-0",
                        p { class: "font-semibold text-amber-800 dark:text-amber-200",
                            "Mint Attention Needed ({attention_feds.len()})"
                        }
                        p { class: "text-muted-foreground",
                            "One or more joined federations are migrating or have retired commitment tree notes that should be upgraded or withdrawn."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-xl bg-amber-600 hover:bg-amber-700 text-white font-semibold cursor-pointer shrink-0",
                        onclick: move |_| on_open_settings.call(()),
                        "Review Mints"
                    }
                }
            }

            if show_fresh_banner {
                div { class: "rounded-xl border border-teal-500/30 bg-teal-500/10 px-3.5 py-2.5 text-xs text-teal-800 dark:text-teal-200",
                    "Scruple wallet ready! Click \"Publish to Nostr Profile\" below so others can tip and pay you in XSL."
                }
            }

            if let Some(ref fb) = *publish_feedback.read() {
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

            // ── Receive Scruple Tips on Nostr (Spark-parity inline card) ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3.5",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        SparklesIcon { class: "w-4 h-4 text-teal-500 shrink-0".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Receive Scruple Tips on Nostr"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline cursor-pointer",
                        onclick: move |_| on_open_settings.call(()),
                        "Manage in Settings"
                    }
                }

                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Publish your Scruple L1 address via NIP-A3 (kind:10133) and instant private eCash tip config (kind:10022) so others can tip your notes and pay you on Nostr."
                }

                if let Some(ref addr) = display_l1_addr {
                    div { class: "flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/80 bg-muted/25 px-3 py-2.5",
                        span { class: "text-xs sm:text-sm font-mono font-semibold text-foreground break-all",
                            "{addr}"
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            CopyButton {
                                value: addr.clone(),
                                label: Some("Copy".to_string()),
                                icon: true,
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_qr.peek();
                                    show_qr.set(next);
                                },
                                QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                if *show_qr.read() { "Hide QR" } else { "QR" }
                            }
                        }
                    }

                    if *show_qr.read() {
                        div { class: "flex justify-center pt-1",
                            div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                QrCodeSvg {
                                    value: format!("scruple:{addr}"),
                                    label: Some(format!("Scruple L1 address QR for {addr}")),
                                    class: Some("w-44 h-44".to_string()),
                                }
                            }
                        }
                    }
                }

                if remote_l1_conflict
                    && let (Some(ref remote), Some(ref local)) = (published_nipa3_l1.as_ref(), local_l1_addr.as_ref())
                {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 space-y-1 text-xs",
                        div { class: "flex items-center gap-1.5 font-semibold text-amber-800 dark:text-amber-200",
                            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { "A different Scruple L1 address is currently published in NIP-A3" }
                        }
                        p { class: "text-[11px] font-mono text-muted-foreground break-all",
                            "Published: {remote}"
                        }
                        p { class: "text-[11px] font-mono text-foreground break-all",
                            "This wallet: {local}"
                        }
                    }
                }

                // Live status pills (strictly NIP-A3 kind:10133 + Scruple Tips kind:10022; never kind:0)
                div { class: "flex flex-wrap items-center gap-2 text-[11px]",
                    span {
                        class: if has_10133 {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 font-medium"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium"
                        },
                        if has_10133 {
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                        }
                        "NIP-A3 L1 (kind:10133)"
                    }
                    span {
                        class: if has_10022 {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 font-medium"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium"
                        },
                        if has_10022 {
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                        }
                        "Scruple eCash Tips (kind:10022)"
                    }
                    if has_10022 {
                        span { class: "text-muted-foreground",
                            if prefs.tips_auto_claim {
                                "· Auto-claiming · {pending_tips.len()} tracked"
                            } else {
                                "· Manual claim · {pending_tips.len()} tracked"
                            }
                        }
                    }
                }

                // Transparent inline layer checkboxes
                div { class: "flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-muted-foreground",
                    label { class: "inline-flex items-center gap-1.5 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border text-teal-600 focus:ring-teal-500",
                            checked: *want_nipa3_l1.read() && local_l1_addr.is_some(),
                            disabled: local_l1_addr.is_none(),
                            onchange: move |evt| want_nipa3_l1.set(evt.checked()),
                        }
                        span { "NIP-A3 L1 Address (kind:10133)" }
                    }
                    label {
                        class: if feds.is_empty() {
                            "inline-flex items-center gap-1.5 opacity-60"
                        } else {
                            "inline-flex items-center gap-1.5 cursor-pointer"
                        },
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border text-teal-600 focus:ring-teal-500",
                            checked: *want_ecash_10022.read() && !feds.is_empty(),
                            disabled: feds.is_empty(),
                            onchange: move |evt| want_ecash_10022.set(evt.checked()),
                        }
                        if feds.is_empty() {
                            span { "Instant eCash Tips (kind:10022 — join a mint in Settings first)" }
                        } else {
                            span { "Instant eCash Tips (kind:10022 · {feds.len()} mint(s))" }
                        }
                    }
                }

                if let Some(ref msg) = *scan_notice.read() {
                    p { class: "text-[11px] text-teal-600 dark:text-teal-400", "{msg}" }
                }

                div { class: "flex flex-wrap items-center gap-2 pt-0.5",
                    {
                        let pub_l1 = *want_nipa3_l1.read() && local_l1_addr.is_some();
                        let pub_ecash = *want_ecash_10022.read() && !feds.is_empty();
                        let can_publish = (pub_l1 || pub_ecash) && !*publishing.read();
                        rsx! {
                            button {
                                r#type: "button",
                                disabled: !can_publish,
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    publishing.set(true);
                                    publish_feedback.set(None);
                                    spawn(async move {
                                        match scruple::publish_my_scruple_profile(pub_l1, pub_ecash, None).await {
                                            Ok(res) => {
                                                let mut parts = Vec::new();
                                                if let Some(ref addr) = res.l1_nipa3_address {
                                                    parts.push(format!(
                                                        "NIP-A3 L1 ({})",
                                                        truncate_mid(addr, 14, 8)
                                                    ));
                                                }
                                                if let Some(mints) = res.ecash_10022_mints {
                                                    parts.push(format!(
                                                        "kind:10022 eCash ({mints} mint(s))"
                                                    ));
                                                }
                                                let mut msg = format!(
                                                    "Published {} to Nostr profile.",
                                                    parts.join(" + ")
                                                );
                                                if !res.warnings.is_empty() {
                                                    msg.push_str(&format!(" ({})", res.warnings.join("; ")));
                                                }
                                                publish_feedback.set(Some(Ok(msg)));
                                            }
                                            Err(e) => publish_feedback.set(Some(Err(e))),
                                        }
                                        publishing.set(false);
                                    });
                                },
                                if *publishing.read() {
                                    "Publishing…"
                                } else if remote_l1_conflict && pub_l1 {
                                    "Replace Published XSL Address"
                                } else if all_ready {
                                    "Re-Sync Nostr Profile"
                                } else {
                                    "Publish to Nostr Profile"
                                }
                            }
                        }
                    }

                    if has_10022 {
                        button {
                            r#type: "button",
                            disabled: *scanning_tips.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                scanning_tips.set(true);
                                scan_notice.set(None);
                                spawn(async move {
                                    match scruple::fetch_and_claim_incoming_tips().await {
                                        Ok(n) => scan_notice.set(Some(format!(
                                            "Checked relays ({n} newly claimed)."
                                        ))),
                                        Err(e) => scan_notice.set(Some(e)),
                                    }
                                    scanning_tips.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *scanning_tips.read() {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            "Scan Tips"
                        }
                    }

                    button {
                        r#type: "button",
                        disabled: *checking_relays.read(),
                        class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            checking_relays.set(true);
                            spawn(async move {
                                scruple::refresh_own_scruple_profile_status().await;
                                checking_relays.set(false);
                            });
                        },
                        RefreshIcon {
                            class: if *checking_relays.read() {
                                "w-3.5 h-3.5 animate-spin".to_string()
                            } else {
                                "w-3.5 h-3.5".to_string()
                            },
                        }
                        "Check Relay Status"
                    }
                }
            }

            // ── Recent Activity Preview ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground", "Recent Activity" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline cursor-pointer",
                        onclick: move |_| on_open_activity.call(()),
                        span { "View all" }
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }

                if recent.is_empty() {
                    div { class: "py-6 text-center space-y-1",
                        p { class: "text-sm font-medium text-foreground", "No transactions yet" }
                        p { class: "text-xs text-muted-foreground",
                            "Receive Scruple on Saving (L1) or claim an eCash token on Spending to get started."
                        }
                    }
                } else {
                    div { class: "divide-y divide-border/60",
                        for row in recent {
                            div {
                                key: "{row.key}",
                                class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                div { class: "min-w-0",
                                    p { class: "font-medium text-foreground truncate", "{row.title}" }
                                    p { class: "text-[11px] text-muted-foreground truncate",
                                        "{row.subtitle}"
                                    }
                                }
                                div { class: "text-right shrink-0",
                                    p {
                                        class: if row.incoming {
                                            "font-mono font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums"
                                        } else {
                                            "font-mono font-semibold text-foreground tabular-nums"
                                        },
                                        if row.incoming { "+" } else { "-" }
                                        "{format_scruple_unit(row.amount_grains, unit)}"
                                    }
                                    if row.timestamp > 0 {
                                        p { class: "text-[10px] text-muted-foreground tabular-nums",
                                            "{format_relative_time_or(row.timestamp, \"just now\")}"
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
