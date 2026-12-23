//! Nostr Scruple Tips (`kind:10022` Config & `kind:9322` Inbox) Panel for `/scruplewallet`.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_scruple_auto;

use super::truncate_mid;
use crate::components::copy_button::CopyButton;
use crate::components::icons::{CheckCircleIcon, RefreshIcon, SparklesIcon};
use crate::stores::scruple::{
    self, PendingTipStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};

#[component]
pub fn ScrupleTipsPanel() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let tip_pk = store.tip_sqisign_pk().read().clone();
    let my_cfg = store.my_tip_config().read().clone();
    let pending_tips = store.pending_tips().read().clone();
    let prefs = store.prefs().read().clone();
    let fed_count = store.federations().read().len();

    let mut relays_input = use_signal(|| prefs.tip_relays.join(", "));
    let mut publishing = use_signal(|| false);
    let mut scanning = use_signal(|| false);
    let mut feedback = use_signal(|| None::<Result<String, String>>);

    rsx! {
        section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
            div { class: "flex flex-wrap items-start justify-between gap-3",
                div { class: "space-y-1",
                    div { class: "flex items-center gap-2",
                        SparklesIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Nostr Scruple Tips (kind:10022 / kind:9322)"
                        }
                        if my_cfg.is_some() || prefs.tips_enabled {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                                "Receiving Enabled"
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Publish your post-quantum SQIsign tip lock key and joined federations so others can send you Scruple tips on notes and profiles."
                    }
                }
                button {
                    r#type: "button",
                    disabled: *scanning.read(),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        scanning.set(true);
                        feedback.set(None);
                        spawn(async move {
                            match scruple::fetch_and_claim_incoming_tips().await {
                                Ok(n) => feedback.set(Some(Ok(format!(
                                    "Scanned incoming tips ({n} newly claimed)."
                                )))),
                                Err(e) => feedback.set(Some(Err(e))),
                            }
                            scanning.set(false);
                        });
                    },
                    RefreshIcon {
                        class: if *scanning.read() {
                            "w-3.5 h-3.5 animate-spin".to_string()
                        } else {
                            "w-3.5 h-3.5".to_string()
                        },
                    }
                    "Scan Incoming Tips"
                }
            }

            if let Some(ref pk) = tip_pk {
                div { class: "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                    div { class: "min-w-0",
                        span { class: "text-[11px] font-medium text-muted-foreground block",
                            "Your SQIsign Tip Lock Public Key (83 bytes)"
                        }
                        span { class: "font-mono text-foreground break-all",
                            "{truncate_mid(pk, 16, 12)}"
                        }
                    }
                    CopyButton {
                        value: pk.clone(),
                        label: Some("Copy Pubkey".to_string()),
                        icon: true,
                    }
                }
            }

            div { class: "space-y-2.5",
                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-foreground",
                        "Optional Custom Tip Relays (comma-separated; leave empty to use your NIP-65 read relays)"
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                        placeholder: "wss://relay.damus.io, wss://nos.lol",
                        value: "{relays_input.read()}",
                        oninput: move |evt| relays_input.set(evt.value()),
                    }
                }

                div { class: "flex flex-wrap items-center justify-between gap-3",
                    label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border",
                            checked: prefs.tips_auto_claim,
                            onchange: move |evt| {
                                let next = evt.checked();
                                scruple::update_scruple_prefs(move |p| p.tips_auto_claim = next);
                            },
                        }
                        span { "Automatically swap-on-receipt incoming Scruple tips" }
                    }

                    button {
                        r#type: "button",
                        disabled: *publishing.read() || fed_count == 0,
                        class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                        onclick: move |_| {
                            let raw_relays = relays_input.peek().clone();
                            let list: Vec<String> = raw_relays
                                .split([',', '\n'])
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            publishing.set(true);
                            feedback.set(None);
                            spawn(async move {
                                match scruple::publish_my_tip_config(Some(list)).await {
                                    Ok(_) => feedback.set(Some(Ok(
                                        "Published kind:10022 Scruple Tip Configuration!".to_string(),
                                    ))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                publishing.set(false);
                            });
                        },
                        if *publishing.read() {
                            "Publishing…"
                        } else if my_cfg.is_some() {
                            "Update kind:10022 Config"
                        } else {
                            "Publish kind:10022 Config"
                        }
                    }
                }
            }

            if let Some(ref fb) = *feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                    },
                    Err(err) => rsx! {
                        p { class: "text-xs text-destructive", "{err}" }
                    },
                }
            }

            // Incoming Tip Inbox
            if !pending_tips.is_empty() {
                div { class: "pt-3 border-t border-border/60 space-y-2",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Recent Incoming Tips ({pending_tips.len()})"
                    }
                    div { class: "divide-y divide-border/60",
                        for tip in pending_tips.iter().take(20) {
                            {
                                let raw_token = tip.raw_token.clone();
                                let can_claim = matches!(
                                    tip.status,
                                    PendingTipStatus::Pending | PendingTipStatus::Failed(_)
                                );
                                let badge = match &tip.status {
                                    PendingTipStatus::Pending => ("Pending", "bg-amber-500/12 text-amber-700 dark:text-amber-300"),
                                    PendingTipStatus::Claiming => ("Claiming…", "bg-sky-500/12 text-sky-700 dark:text-sky-300"),
                                    PendingTipStatus::Claimed => ("Claimed", "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"),
                                    PendingTipStatus::Failed(_) => ("Retry", "bg-destructive/12 text-destructive"),
                                };
                                rsx! {
                                    div {
                                        key: "{tip.event_id}",
                                        class: "py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                                        div { class: "min-w-0",
                                            div { class: "flex items-center gap-2",
                                                span { class: "font-mono font-semibold text-teal-600 dark:text-teal-400",
                                                    "+{format_scruple_auto(tip.amount_grains)}"
                                                }
                                                span { class: "px-2 py-0.5 rounded-full text-[10px] font-medium {badge.1}",
                                                    "{badge.0}"
                                                }
                                            }
                                            if !tip.comment.is_empty() {
                                                p { class: "text-foreground truncate mt-0.5", "{tip.comment}" }
                                            }
                                        }
                                        if can_claim {
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 transition cursor-pointer",
                                                onclick: move |_| {
                                                    let tok = raw_token.clone();
                                                    spawn(async move {
                                                        match scruple::receive_ecash_token(&tok).await {
                                                            Ok(note) => feedback.set(Some(Ok(format!(
                                                                "Claimed {} tip!",
                                                                format_scruple_auto(note.amount)
                                                            )))),
                                                            Err(e) => feedback.set(Some(Err(e))),
                                                        }
                                                    });
                                                },
                                                "Claim"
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
