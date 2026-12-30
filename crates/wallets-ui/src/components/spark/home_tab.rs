//! Home Tab for `/sparkwallet`: Hosted Lightning Address Claim & Nostr Profile Sync,
//! Zero-Fee Spark Address, and Recent Activity Preview.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::validate_lightning_address_username;
use nostrblue_spark::{SparkPaymentDirection, SparkPaymentStatus};

use super::{format_relative_ts, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{BoltIcon, CheckCircleIcon, QrCodeIcon};
use crate::components::qr_code::QrCodeSvg;
use crate::hooks::use_stale_guard;
use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};

#[derive(Clone, Debug, PartialEq, Eq)]
enum UsernameCheckState {
    Idle,
    Checking,
    Available(String),
    Taken(String),
    Invalid(String),
}

#[component]
pub fn SparkHomeTab(
    on_open_activity: EventHandler<()>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let store = SPARK_WALLET.resolve();
    let ln_addr = store.lightning_address().read().clone();
    let spark_addr = store.spark_address().read().clone();
    let prefs = store.prefs().read().clone();
    let payments = store.payments().read().clone();
    let payments_has_more = *store.payments_has_more().read();

    let mut username_input = use_signal(String::new);
    let mut check_state = use_signal(|| UsernameCheckState::Idle);
    let mut claiming = use_signal(|| false);
    let mut publishing = use_signal(|| false);
    let mut show_ln_qr = use_signal(|| false);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);

    let check_guard = use_stale_guard();

    let domain_hint = prefs
        .custom_lnurl_domain
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("breez.tips")
        .to_string();

    let is_synced_to_nostr = ln_addr.as_ref().is_some_and(|a| {
        prefs.last_published_lud16.as_deref() == Some(a.lightning_address.as_str())
    });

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

            // ── 1. Hosted Lightning Address Card ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3.5",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        BoltIcon { class: "w-4 h-4 text-orange-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Hosted Lightning Address"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-orange-600 dark:text-orange-400 hover:underline cursor-pointer",
                        onclick: move |_| on_open_settings.call(()),
                        "Manage in Settings"
                    }
                }

                if let Some(ref addr) = ln_addr {
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Anyone on Lightning or Nostr can zap and pay you instantly at this reusable address."
                    }

                    div { class: "flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/80 bg-muted/25 px-3 py-2.5",
                        span { class: "text-sm font-mono font-semibold text-foreground break-all",
                            "{addr.lightning_address}"
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            CopyButton {
                                value: addr.lightning_address.clone(),
                                label: Some("Copy".to_string()),
                                icon: true,
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_ln_qr.peek();
                                    show_ln_qr.set(next);
                                },
                                QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                if *show_ln_qr.read() { "Hide QR" } else { "QR" }
                            }
                        }
                    }

                    if *show_ln_qr.read() {
                        div { class: "flex justify-center pt-1",
                            div { class: "p-3 bg-white rounded-2xl border border-border shadow-xs",
                                QrCodeSvg {
                                    value: addr.lightning_address.clone(),
                                    label: Some(format!("Lightning Address QR for {}", addr.lightning_address)),
                                    class: Some("w-44 h-44".to_string()),
                                }
                            }
                        }
                    }

                    div { class: "flex flex-wrap items-center gap-2 pt-1",
                        if is_synced_to_nostr {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-[11px] font-medium",
                                CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                "Published to Nostr Profile (kind:0 lud16 + NIP-A3)"
                            }
                        }
                        {
                            let target_addr = addr.lightning_address.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    disabled: *publishing.read(),
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let a = target_addr.clone();
                                        publishing.set(true);
                                        feedback.set(None);
                                        spawn(async move {
                                            match spark::publish_lightning_address_to_nostr(&a).await {
                                                Ok(published) => feedback.set(Some(Ok(format!(
                                                    "Published {published} to Nostr profile (kind:0 lud16 + NIP-A3)."
                                                )))),
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                            publishing.set(false);
                                        });
                                    },
                                    if *publishing.read() {
                                        "Publishing…"
                                    } else if is_synced_to_nostr {
                                        "Re-Sync Nostr Profile"
                                    } else {
                                        "Publish to Nostr Profile"
                                    }
                                }
                            }
                        }
                    }
                } else {
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Claim a free self-custodial Lightning Address so people can zap you on Nostr and send sats without requesting an invoice each time."
                    }

                    div { class: "flex flex-col sm:flex-row gap-2",
                        div { class: "flex-1 flex items-center rounded-xl border border-border bg-background overflow-hidden focus-within:ring-2 focus-within:ring-orange-500/40",
                            input {
                                r#type: "text",
                                class: "flex-1 min-w-0 px-3 py-2 bg-transparent text-sm font-mono text-foreground focus:outline-hidden",
                                placeholder: "yourname",
                                value: "{username_input.read()}",
                                oninput: move |evt| {
                                    let val = evt.value();
                                    username_input.set(val.clone());
                                    feedback.set(None);
                                    let stamp = check_guard.bump();
                                    let trimmed = val.trim().to_string();
                                    if trimmed.is_empty() {
                                        check_state.set(UsernameCheckState::Idle);
                                        return;
                                    }
                                    match validate_lightning_address_username(&trimmed) {
                                        Err(reason) => {
                                            check_state.set(UsernameCheckState::Invalid(reason));
                                        }
                                        Ok(clean) => {
                                            check_state.set(UsernameCheckState::Checking);
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(350).await;
                                                if check_guard.is_stale(stamp) {
                                                    return;
                                                }
                                                match spark::check_lightning_address_available(&clean).await {
                                                    Ok(true) => {
                                                        if !check_guard.is_stale(stamp) {
                                                            check_state.set(UsernameCheckState::Available(clean));
                                                        }
                                                    }
                                                    Ok(false) => {
                                                        if !check_guard.is_stale(stamp) {
                                                            check_state.set(UsernameCheckState::Taken(clean));
                                                        }
                                                    }
                                                    Err(e) => {
                                                        if !check_guard.is_stale(stamp) {
                                                            check_state.set(UsernameCheckState::Invalid(e));
                                                        }
                                                    }
                                                }
                                            });
                                        }
                                    }
                                },
                            }
                            span { class: "px-3 py-2 bg-muted/50 border-l border-border text-xs font-mono text-muted-foreground shrink-0",
                                "@{domain_hint}"
                            }
                        }

                        {
                            let can_claim = matches!(&*check_state.read(), UsernameCheckState::Available(_))
                                && !*claiming.read();
                            rsx! {
                                button {
                                    r#type: "button",
                                    disabled: !can_claim,
                                    class: "px-4 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                                    onclick: move |_| {
                                        let UsernameCheckState::Available(clean) = check_state.peek().clone() else {
                                            return;
                                        };
                                        claiming.set(true);
                                        feedback.set(None);
                                        spawn(async move {
                                            match spark::register_lightning_address(&clean, None).await {
                                                Ok(info) => {
                                                    username_input.set(String::new());
                                                    check_state.set(UsernameCheckState::Idle);
                                                    feedback.set(Some(Ok(format!(
                                                        "Claimed {}! Click \"Publish to Nostr Profile\" to receive zaps.",
                                                        info.lightning_address
                                                    ))));
                                                }
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                            claiming.set(false);
                                        });
                                    },
                                    if *claiming.read() { "Claiming…" } else { "Claim Address" }
                                }
                            }
                        }
                    }

                    match &*check_state.read() {
                        UsernameCheckState::Idle => rsx! {},
                        UsernameCheckState::Checking => rsx! {
                            p { class: "text-[11px] text-muted-foreground", "Checking availability…" }
                        },
                        UsernameCheckState::Available(u) => rsx! {
                            p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-medium",
                                "{u}@{domain_hint} is available"
                            }
                        },
                        UsernameCheckState::Taken(u) => rsx! {
                            p { class: "text-[11px] text-destructive",
                                "{u}@{domain_hint} is already taken"
                            }
                        },
                        UsernameCheckState::Invalid(msg) => rsx! {
                            p { class: "text-[11px] text-destructive", "{msg}" }
                        },
                    }
                }
            }

            // ── 2. Static Zero-Fee Spark Address Card ──
            if let Some(ref addr) = spark_addr {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-2.5",
                    div { class: "flex items-center justify-between gap-2",
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Zero-Fee Spark Address"
                        }
                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                            "0 sat fee"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Share this Spark address to receive instant, zero-fee Bitcoin transfers from any Spark wallet."
                    }
                    div { class: "flex items-center justify-between gap-2 rounded-xl border border-border/80 bg-muted/25 px-3 py-2",
                        span { class: "text-xs font-mono text-foreground truncate",
                            "{addr}"
                        }
                        CopyButton {
                            value: addr.clone(),
                            label: Some("Copy".to_string()),
                            icon: true,
                        }
                    }
                }
            }

            // ── 3. Recent Activity Preview ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Recent Activity"
                    }
                    if !payments.is_empty() {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-orange-600 dark:text-orange-400 hover:underline cursor-pointer",
                            onclick: move |_| on_open_activity.call(()),
                            if payments_has_more {
                                "View All ({payments.len()}+) →"
                            } else {
                                "View All ({payments.len()}) →"
                            }
                        }
                    }
                }

                if payments.is_empty() {
                    p { class: "text-xs text-muted-foreground py-6 text-center",
                        "No Spark payments yet. Receive sats via your Lightning Address, a BOLT11 invoice, or Bitcoin L1 deposit."
                    }
                } else {
                    div { class: "divide-y divide-border/70",
                        for row in payments.iter().take(5) {
                            {
                                let is_in = row.direction == SparkPaymentDirection::Receive;
                                let sign = if is_in { "+" } else { "-" };
                                let amt_text = if let Some(ref tok_amt) = row.token_display_amount {
                                    let ticker = row.token_ticker.as_deref().unwrap_or("TOKEN");
                                    format!("{sign}{tok_amt} {ticker}")
                                } else {
                                    format!("{sign}{}", format_sats_exact(row.amount_sats.unwrap_or(0)))
                                };
                                let (status_cls, status_lbl) = match row.status {
                                    SparkPaymentStatus::Completed => (
                                        "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                        "Completed",
                                    ),
                                    SparkPaymentStatus::Pending => (
                                        "bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                        "Pending",
                                    ),
                                    SparkPaymentStatus::Failed => (
                                        "bg-destructive/12 text-destructive",
                                        "Failed",
                                    ),
                                };
                                let title = row
                                    .description
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .map(ToString::to_string)
                                    .or_else(|| row.lightning_address.clone())
                                    .or_else(|| row.destination_address.as_deref().map(|a| truncate_mid(a, 10, 8)))
                                    .unwrap_or_else(|| {
                                        if is_in { "Received".to_string() } else { "Sent".to_string() }
                                    });
                                rsx! {
                                    div {
                                        key: "{row.id}",
                                        class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-2",
                                                span { class: "font-medium text-foreground truncate", "{title}" }
                                                span { class: "px-1.5 py-0.5 rounded text-[10px] font-medium shrink-0 {status_cls}",
                                                    "{status_lbl}"
                                                }
                                            }
                                            span { class: "text-[11px] text-muted-foreground",
                                                "{format_relative_ts(row.timestamp)}"
                                            }
                                        }
                                        span {
                                            class: if row.status == SparkPaymentStatus::Failed {
                                                "font-mono font-semibold tabular-nums text-muted-foreground line-through shrink-0"
                                            } else if is_in {
                                                "font-mono font-semibold tabular-nums text-emerald-600 dark:text-emerald-400 shrink-0"
                                            } else {
                                                "font-mono font-semibold tabular-nums text-foreground shrink-0"
                                            },
                                            "{amt_text}"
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
