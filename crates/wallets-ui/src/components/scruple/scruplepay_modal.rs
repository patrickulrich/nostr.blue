//! One-Tap Hosted ScruplePay Checkout Modal (`https://<host>/i/<invoice_id>`, `P2-1`).
//!
//! Clean-room implementation using `crates/ui::Modal`:
//! - Displays the verified **origin domain** prominently ABOVE `store_name` (anti-spoofing)
//! - Explicit 2-step confirmation before moving funds
//! - Dual-rail tab switcher: **Instant Digital Cash (Default)** vs **Direct L1 Transfer**
//! - Matches accepted mints strictly by `federation_id` (explicit Verify & Join CTA if unjoined)
//! - Auto-reclaims bearer token on definite pre-swap rejection, reconciles timeouts, and surfaces
//!   `409 ECASH_CONFLICT_AFTER_SWAP` receipt IDs for merchant refund support
//! - Live SSE status streaming (`new -> processing -> settled` / `double_spend_detected`) aborted on close.

use std::rc::Rc;

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_scruple_auto};
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use super::{federation_display_name, format_address_grouped, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, ShieldIcon,
};
use crate::components::QrCodeSvg;
use crate::stores::scruple::scruplepay::{
    self, ScruplePayCheckoutSnapshot, ScruplePayEcashOutcome, ScruplePaySseHandle,
};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckoutRail {
    Ecash,
    OnChain,
}

#[derive(Clone, Debug)]
enum CheckoutPayResult {
    Settled {
        method: String,
        receipt_ref: String,
        note: String,
    },
    PendingOrPartial {
        status: String,
        paid_grains: u64,
        remaining_grains: u64,
        receipt_ref: Option<String>,
    },
    ConflictAfterSwap {
        request_id: String,
        detail: String,
    },
    Reclaimed {
        code: String,
        detail: String,
        reclaimed_grains: u64,
    },
    Error(String),
}

#[component]
pub fn ScruplePayCheckoutModal(
    open: Signal<bool>,
    origin: String,
    invoice_id: String,
    on_close: EventHandler<()>,
    /// Optional callback `(proof_medium, proof)` invoked when payment settles (used by Marketplace orders).
    #[props(default)]
    on_settled: Option<EventHandler<(String, String)>>,
) -> Element {
    let mut snapshot = use_signal(|| Option::<ScruplePayCheckoutSnapshot>::None);
    let mut load_error = use_signal(|| Option::<String>::None);
    let mut selected_rail = use_signal(|| CheckoutRail::Ecash);
    let mut confirm_step = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut joining_fed = use_signal(|| false);
    let mut pay_result = use_signal(|| Option::<CheckoutPayResult>::None);
    let mut now_secs = use_signal(crate::platform::timestamp::now_secs);
    let mut sse_handle = use_signal(|| Option::<Rc<ScruplePaySseHandle>>::None);
    let mut recorded_l1_txid = use_signal(|| Option::<String>::None);
    let mut settled_emitted = use_signal(|| false);

    let store = SCRUPLE_WALLET.resolve();
    let feds = store.federations().read().clone();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let wallet_ready = scruple::is_wallet_ready();

    // Read-only cancellable checkout snapshot fetch via Dioxus 0.7 `use_action` (`P3-2`).
    let mut fetch_action = use_action(move |(orig, inv): (String, String)| async move {
        scruplepay::fetch_checkout_snapshot(&orig, &inv)
            .await
            .map_err(dioxus::CapturedError::from_display)
    });

    // Fetch snapshot whenever `(open, origin, invoice_id)` changes; tear down SSE on close.
    {
        let orig = origin.clone();
        let inv = invoice_id.clone();
        use_effect(use_reactive!(|(orig, inv)| {
            let is_open = *open.read();
            if !is_open {
                if let Some(h) = sse_handle.write().take() {
                    h.stop();
                }
                confirm_step.set(false);
                pay_result.set(None);
                recorded_l1_txid.set(None);
                settled_emitted.set(false);
                return;
            }
            if orig.trim().is_empty() || inv.trim().is_empty() {
                return;
            }
            snapshot.set(None);
            load_error.set(None);
            confirm_step.set(false);
            pay_result.set(None);
            recorded_l1_txid.set(None);
            settled_emitted.set(false);
            fetch_action.call((orig, inv));
        }));
    }

    // Apply `fetch_action` results and attach live SSE stream once snapshot loads.
    {
        let orig = origin.clone();
        let inv = invoice_id.clone();
        use_effect(move || {
            let Some(val) = fetch_action.value() else {
                return;
            };
            match val {
                Ok(snap_sig) => {
                    let snap = snap_sig.read().clone();
                    load_error.set(None);
                    let default_l1 = !snap.ecash_enabled && snap.onchain_enabled
                        || snap
                            .default_payment_method
                            .as_deref()
                            .is_some_and(|m| m.eq_ignore_ascii_case("onchain"));
                    selected_rail.set(if default_l1 {
                        CheckoutRail::OnChain
                    } else {
                        CheckoutRail::Ecash
                    });
                    let exp = snap.effective_expiry_unix();
                    if let Some(txid) = snap.detected_l1_txid() {
                        recorded_l1_txid.set(Some(txid.to_string()));
                    }
                    snapshot.set(Some(snap.clone()));

                    if *open.peek() && !snap.is_settled() && !snap.is_expired_or_invalid() {
                        if let Some(prev) = sse_handle.write().take() {
                            prev.stop();
                        }
                        let mut snap_sig = snapshot;
                        let mut recorded_l1_txid_sig = recorded_l1_txid;
                        let mut settled_emitted_sig = settled_emitted;
                        let on_settled_cb = on_settled;
                        let handle = scruplepay::start_checkout_sse_stream(
                            orig.clone(),
                            inv.clone(),
                            exp,
                            move |mut updated| {
                                // Preserve any already-recorded L1 txid so SSE frames without
                                // `txid` never clobber a previously captured L1 transaction hash.
                                let prev_txid =
                                    recorded_l1_txid_sig.peek().clone().or_else(|| {
                                        snap_sig.peek().as_ref().and_then(|prev| {
                                            prev.detected_l1_txid().map(str::to_string)
                                        })
                                    });
                                if let Some(new_txid) = updated.detected_l1_txid() {
                                    recorded_l1_txid_sig.set(Some(new_txid.to_string()));
                                } else if let Some(keep_txid) = prev_txid {
                                    updated.txid = Some(keep_txid);
                                }

                                let settled_now =
                                    updated.is_settled() && !updated.has_remaining_balance();
                                let already_emitted = *settled_emitted_sig.peek();
                                let callback_payload = if settled_now && !already_emitted {
                                    settled_emitted_sig.set(true);
                                    Some(scruplepay::checkout_settlement_callback_payload(&updated))
                                } else {
                                    None
                                };
                                snap_sig.set(Some(updated));
                                if let Some((medium, proof)) = callback_payload
                                    && let Some(cb) = on_settled_cb
                                {
                                    cb.call((medium, proof));
                                }
                            },
                        );
                        sse_handle.set(Some(Rc::new(handle)));
                    }
                }
                Err(err) => {
                    load_error.set(Some(err.to_string()));
                }
            }
        });
    }

    // Countdown tick while modal is open.
    use_effect(move || {
        if !*open.read() {
            return;
        }
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                if !*open.peek() {
                    break;
                }
                now_secs.set(crate::platform::timestamp::now_secs());
            }
        });
    });

    // Abort SSE connection immediately if modal unmounts (`P2-1`).
    use_drop(move || {
        if let Ok(mut slot) = sse_handle.try_write()
            && let Some(h) = slot.take()
        {
            h.stop();
        }
    });

    let close_modal = move |_| {
        if let Some(h) = sse_handle.write().take() {
            h.stop();
        }
        confirm_step.set(false);
        on_close.call(());
    };

    let snap_opt = snapshot.read().clone();
    let loading = fetch_action.pending();
    let cur_now = *now_secs.read();

    rsx! {
        Modal {
            open,
            title: Some("ScruplePay Checkout".to_string()),
            size: ModalSize::Md,
            on_close: close_modal,
            ModalBody {
                div { class: "space-y-4 text-xs",
                    // ── Anti-Spoofing Verified Origin Header (ALWAYS prominent above store_name) ──
                    div { class: "rounded-xl border border-teal-500/35 bg-teal-500/10 px-3.5 py-2.5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0",
                            ShieldIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400 shrink-0".to_string() }
                            div { class: "min-w-0",
                                p { class: "text-[10px] font-semibold uppercase tracking-wider text-teal-700 dark:text-teal-300",
                                    "Verified Checkout Origin"
                                }
                                p { class: "font-mono text-xs font-bold text-foreground truncate",
                                    "{origin}"
                                }
                            }
                        }
                        span { class: "px-2 py-0.5 rounded-full bg-background/80 border border-border text-[10px] font-medium text-muted-foreground shrink-0",
                            "0% processing fee"
                        }
                    }

                    if loading && snap_opt.is_none() {
                        div { class: "py-8 text-center space-y-2 text-muted-foreground",
                            div { class: "w-5 h-5 mx-auto rounded-full border-2 border-teal-500 border-t-transparent animate-spin" }
                            p { "Loading invoice {truncate_mid(&invoice_id, 10, 6)}…" }
                        }
                    } else if let Some(ref err) = *load_error.read() {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 space-y-2 text-destructive",
                            p { class: "font-semibold", "Could not load ScruplePay checkout" }
                            p { class: "break-words", "{err}" }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                                onclick: {
                                    let o = origin.clone();
                                    let i = invoice_id.clone();
                                    move |_| fetch_action.call((o.clone(), i.clone()))
                                },
                                "Retry"
                            }
                        }
                    } else if let Some(ref snap) = snap_opt {
                        {
                            let remaining_secs = snap.effective_expiry_unix().saturating_sub(cur_now);
                            let mins = remaining_secs / 60;
                            let secs = remaining_secs % 60;
                            let accepted_mints = snap.ecash_mints().to_vec();
                            let matched_fed = accepted_mints.iter().find_map(|am| {
                                feds.iter()
                                    .find(|f| f.federation_id.eq_ignore_ascii_case(&am.federation_id))
                                    .cloned()
                            });
                            let first_unjoined_mint = accepted_mints.first().cloned();
                            let has_ecash = snap.ecash_enabled && !accepted_mints.is_empty();
                            let has_l1 = snap.onchain_enabled
                                && snap
                                    .payment_address
                                    .as_deref()
                                    .is_some_and(|a| !a.trim().is_empty());
                            let active_rail = if *selected_rail.read() == CheckoutRail::Ecash && has_ecash {
                                CheckoutRail::Ecash
                            } else if has_l1 {
                                CheckoutRail::OnChain
                            } else {
                                CheckoutRail::Ecash
                            };

                            rsx! {
                                // ── Merchant & Invoice Summary ──
                                div { class: "rounded-xl border border-border bg-muted/25 p-3.5 space-y-2",
                                    div { class: "flex items-start justify-between gap-2",
                                        div { class: "min-w-0",
                                            if !snap.store_name.trim().is_empty() {
                                                p { class: "text-sm font-bold text-foreground truncate", "{snap.store_name}" }
                                            }
                                            p { class: "font-mono text-[11px] text-muted-foreground",
                                                "Invoice: {snap.id}"
                                                if let Some(ref oid) = snap.order_id {
                                                    " · Order {oid}"
                                                }
                                            }
                                        }
                                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-foreground font-mono text-[11px] tabular-nums shrink-0",
                                            ClockIcon { class: "w-3 h-3 text-teal-500".to_string() }
                                            if snap.is_settled() && !snap.has_remaining_balance() {
                                                "Settled"
                                            } else if snap.is_processing() {
                                                "Processing"
                                            } else if snap.is_invalid() {
                                                "Invalid"
                                            } else if snap.is_expired() || remaining_secs == 0 {
                                                "Expired"
                                            } else {
                                                "{mins}:{secs:02}"
                                            }
                                        }
                                    }
                                    div { class: "pt-1 border-t border-border/60 flex items-baseline justify-between gap-2",
                                        span { class: "text-xl font-bold font-mono text-foreground tabular-nums",
                                            "{format_scruple_auto(snap.amount_grains)}"
                                        }
                                        span { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                            "{format_grains_exact(snap.amount_grains)}"
                                        }
                                    }
                                }

                                // ── Double-Spend Fraud Alert ──
                                if snap.double_spend_detected {
                                    div { class: "rounded-xl border border-destructive/50 bg-destructive/10 p-3 flex items-start gap-2 text-destructive",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        span { class: "font-semibold",
                                            "Double-spend proof detected on this checkout invoice!"
                                        }
                                    }
                                }

                                // ── Settled / Processing / Invalid / Expired Banners ──
                                if snap.is_settled() && !snap.has_remaining_balance() {
                                    div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-3.5 flex items-start gap-2.5",
                                        CheckCircleIcon { class: "w-5 h-5 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-1 min-w-0",
                                            p { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                                "Payment Settled!"
                                            }
                                            p { class: "text-muted-foreground",
                                                "Method: {snap.paid_method.as_deref().unwrap_or(\"scruple\")} · Status: {snap.status}"
                                            }
                                            if let Some(txid) = snap.detected_l1_txid() {
                                                p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                                    "L1 Tx: {truncate_mid(txid, 12, 8)}"
                                                }
                                            }
                                        }
                                    }
                                } else if snap.is_processing() {
                                    div { class: "rounded-xl border border-teal-500/40 bg-teal-500/10 p-3.5 flex items-start gap-2.5",
                                        ClockIcon { class: "w-5 h-5 text-teal-600 dark:text-teal-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-1 min-w-0",
                                            p { class: "font-semibold text-teal-800 dark:text-teal-200",
                                                "Payment detected — awaiting confirmations"
                                            }
                                            if snap.required_confirmations > 0 {
                                                p { class: "text-muted-foreground tabular-nums",
                                                    "Confirmations: {snap.confirmations} / {snap.required_confirmations}. Do not send a second payment."
                                                }
                                            } else {
                                                p { class: "text-muted-foreground",
                                                    "Payment is processing on the server. Do not send a second payment."
                                                }
                                            }
                                            if let Some(txid) = snap.detected_l1_txid() {
                                                p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                                    "L1 Tx: {truncate_mid(txid, 12, 8)}"
                                                }
                                            }
                                        }
                                    }
                                } else if snap.is_invalid() {
                                    div { class: "rounded-xl border border-destructive/45 bg-destructive/10 p-3.5 flex items-start gap-2.5 text-destructive",
                                        AlertTriangleIcon { class: "w-5 h-5 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-1 min-w-0",
                                            p { class: "font-semibold", "Invoice Invalid" }
                                            p { class: "break-words",
                                                "{snap.status_reason.as_deref().unwrap_or(\"This checkout invoice was marked invalid and cannot be paid.\")}"
                                            }
                                        }
                                    }
                                } else if snap.is_expired() || remaining_secs == 0 {
                                    div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3.5 flex items-start gap-2.5",
                                        ClockIcon { class: "w-5 h-5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-1",
                                            p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                                "Invoice Expired"
                                            }
                                            p { class: "text-muted-foreground",
                                                "This checkout invoice has expired. Request a new invoice from the merchant before paying."
                                            }
                                        }
                                    }
                                }

                                if let Some(ref res) = *pay_result.read() {
                                    match res {
                                        CheckoutPayResult::Settled { method, receipt_ref, note } => rsx! {
                                            div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-3 space-y-1.5",
                                                p { class: "font-semibold text-emerald-700 dark:text-emerald-300", "{note}" }
                                                p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                                    "{method} ref: {receipt_ref}"
                                                }
                                            }
                                        },
                                        CheckoutPayResult::PendingOrPartial { status, paid_grains, remaining_grains, receipt_ref } => rsx! {
                                            div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-1.5",
                                                p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                                    if *remaining_grains > 0 {
                                                        "Partial payment recorded (status: {status})"
                                                    } else {
                                                        "Payment accepted — awaiting settlement (status: {status})"
                                                    }
                                                }
                                                p { class: "text-muted-foreground tabular-nums",
                                                    "Paid: {format_scruple_auto(*paid_grains)}"
                                                    if *remaining_grains > 0 {
                                                        " · Remaining: {format_scruple_auto(*remaining_grains)}"
                                                    }
                                                }
                                                if let Some(r_ref) = receipt_ref {
                                                    p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                                        "Receipt ref: {r_ref}"
                                                    }
                                                }
                                            }
                                        },
                                        CheckoutPayResult::ConflictAfterSwap { request_id, detail } => rsx! {
                                            div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2",
                                                p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                                    "409 Conflict After Swap — Save Refund Receipt ID"
                                                }
                                                p { class: "text-muted-foreground break-words", "{detail}" }
                                                div { class: "flex items-center gap-2",
                                                    code { class: "flex-1 px-2 py-1 rounded bg-background border border-border font-mono text-[11px] break-all",
                                                        "{request_id}"
                                                    }
                                                    CopyButton {
                                                        value: request_id.clone(),
                                                        label: Some("Copy Receipt ID".to_string()),
                                                        icon: true,
                                                    }
                                                }
                                            }
                                        },
                                        CheckoutPayResult::Reclaimed { code, detail, reclaimed_grains } => rsx! {
                                            div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 space-y-1",
                                                p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                                    "Checkout rejected ({code}) — funds automatically reclaimed!"
                                                }
                                                p { class: "text-muted-foreground break-words",
                                                    "Returned {format_scruple_auto(*reclaimed_grains)} to your Spending balance. ({detail})"
                                                }
                                            }
                                        },
                                        CheckoutPayResult::Error(err) => rsx! {
                                            div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-destructive break-words",
                                                "{err}"
                                            }
                                        },
                                    }
                                }

                                // ── Interactive Payment Controls (strictly disabled when settled, processing, invalid, expired, or L1 broadcast) ──
                                if !snap.is_settled()
                                    && !snap.is_processing()
                                    && !snap.is_expired_or_invalid()
                                    && remaining_secs > 0
                                    && recorded_l1_txid.read().is_none()
                                {
                                    // Dual-rail tab switcher
                                    if has_ecash && has_l1 {
                                        div { class: "grid grid-cols-2 gap-1.5 p-1 rounded-xl bg-muted border border-border",
                                            button {
                                                r#type: "button",
                                                class: if active_rail == CheckoutRail::Ecash {
                                                    "py-1.5 px-2.5 rounded-lg bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                } else {
                                                    "py-1.5 px-2.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    selected_rail.set(CheckoutRail::Ecash);
                                                    confirm_step.set(false);
                                                },
                                                "Instant Digital Cash"
                                            }
                                            button {
                                                r#type: "button",
                                                class: if active_rail == CheckoutRail::OnChain {
                                                    "py-1.5 px-2.5 rounded-lg bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                } else {
                                                    "py-1.5 px-2.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    selected_rail.set(CheckoutRail::OnChain);
                                                    confirm_step.set(false);
                                                },
                                                "Direct L1 Transfer"
                                            }
                                        }
                                    }

                                    if active_rail == CheckoutRail::Ecash && has_ecash {
                                        div { class: "space-y-3",
                                            if let Some(ref fed) = matched_fed {
                                                {
                                                    let fed_id = fed.federation_id.clone();
                                                    let total_needed = snap.amount_grains.saturating_add(fed.swap_fee_grains);
                                                    let enough_bal = fed.unspent_grains >= total_needed;
                                                    let orig_pay = origin.clone();
                                                    let inv_pay = snap.id.clone();
                                                    let amt_pay = snap.amount_grains;
                                                    let memo_pay = snap
                                                        .ecash
                                                        .as_ref()
                                                        .and_then(|e| e.memo.clone())
                                                        .unwrap_or_else(|| snap.id.clone());
                                                    rsx! {
                                                        div { class: "rounded-xl border border-border bg-background p-3 space-y-1",
                                                            div { class: "flex items-center justify-between gap-2",
                                                                span { class: "font-semibold text-foreground",
                                                                    "Matched Mint: {federation_display_name(fed)}"
                                                                }
                                                                span { class: "font-mono tabular-nums text-muted-foreground",
                                                                    "Bal: {format_scruple_auto(fed.unspent_grains)}"
                                                                }
                                                            }
                                                            p { class: "text-[11px] font-mono text-muted-foreground",
                                                                "Federation {truncate_mid(&fed.federation_id, 10, 6)} · Merchant absorbs receiver swap fee"
                                                            }
                                                        }

                                                        if !enough_bal {
                                                            p { class: "text-amber-700 dark:text-amber-300",
                                                                "Insufficient Spending balance on this mint (need {format_scruple_auto(total_needed)} incl. {format_grains_exact(fed.swap_fee_grains)} send swap fee)."
                                                            }
                                                        } else if !*confirm_step.read() {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *busy.read() || !wallet_ready,
                                                                class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                onclick: move |_| confirm_step.set(true),
                                                                "Review Instant eCash Payment →"
                                                            }
                                                        } else {
                                                            div { class: "rounded-xl border border-teal-500/40 bg-teal-500/10 p-3 space-y-2.5",
                                                                p { class: "font-semibold text-foreground",
                                                                    "Confirm sending {format_scruple_auto(amt_pay)} ({format_grains_exact(amt_pay)}) to {origin}?"
                                                                }
                                                                p { class: "text-[11px] text-muted-foreground",
                                                                    "Sends an exact-amount unlocked bearer token directly to this verified checkout origin (zero redirects; auto-reclaims if rejected pre-swap)."
                                                                }
                                                                div { class: "flex gap-2",
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *busy.read(),
                                                                        class: "flex-1 py-2 rounded-xl border border-border bg-background hover:bg-accent font-medium cursor-pointer",
                                                                        onclick: move |_| confirm_step.set(false),
                                                                        "Back"
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *busy.read(),
                                                                        class: "flex-1 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                        onclick: move |_| {
                                                                            let o = orig_pay.clone();
                                                                            let i = inv_pay.clone();
                                                                            let f = fed_id.clone();
                                                                            let m = memo_pay.clone();
                                                                            busy.set(true);
                                                                            pay_result.set(None);
                                                                            spawn(async move {
                                                                                match scruplepay::submit_checkout_ecash_payment(o, i.clone(), f, amt_pay, m).await {
                                                                                    Ok(ScruplePayEcashOutcome::Settled { snapshot: s_opt, receipt, reconciled_after_timeout }) => {
                                                                                        if let Some(s) = s_opt {
                                                                                            snapshot.set(Some(*s));
                                                                                        }
                                                                                        let proof = scruplepay::format_scruplepay_settled_proof(
                                                                                            &i,
                                                                                            receipt.as_ref().map(|r| r.request_id.as_str()),
                                                                                        );
                                                                                        let r_ref = receipt
                                                                                            .as_ref()
                                                                                            .map(|r| r.request_id.clone())
                                                                                            .filter(|r| !r.is_empty())
                                                                                            .unwrap_or_else(|| i.clone());
                                                                                        let note = if reconciled_after_timeout {
                                                                                            "Payment settled (verified after network timeout)!".to_string()
                                                                                        } else {
                                                                                            "Instant eCash payment settled!".to_string()
                                                                                        };
                                                                                        pay_result.set(Some(CheckoutPayResult::Settled {
                                                                                            method: "ecash".to_string(),
                                                                                            receipt_ref: r_ref,
                                                                                            note,
                                                                                        }));
                                                                                        let already_emitted = *settled_emitted.peek();
                                                                                        if !already_emitted {
                                                                                            settled_emitted.set(true);
                                                                                            if let Some(cb) = on_settled {
                                                                                                cb.call(("scruple_ecash".to_string(), proof));
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    Ok(ScruplePayEcashOutcome::PendingOrPartial { status: inv_status, snapshot: s_opt, receipt, paid_grains, remaining_grains }) => {
                                                                                        if let Some(s) = s_opt {
                                                                                            snapshot.set(Some(*s));
                                                                                        }
                                                                                        pay_result.set(Some(CheckoutPayResult::PendingOrPartial {
                                                                                            status: inv_status,
                                                                                            paid_grains,
                                                                                            remaining_grains,
                                                                                            receipt_ref: receipt
                                                                                                .map(|r| r.request_id)
                                                                                                .filter(|r| !r.is_empty()),
                                                                                        }));
                                                                                    }
                                                                                    Ok(ScruplePayEcashOutcome::ConflictAfterSwap { request_id, detail }) => {
                                                                                        pay_result.set(Some(CheckoutPayResult::ConflictAfterSwap { request_id, detail }));
                                                                                    }
                                                                                    Ok(ScruplePayEcashOutcome::RejectedAndReclaimed { code, detail, reclaimed_grains }) => {
                                                                                        pay_result.set(Some(CheckoutPayResult::Reclaimed { code, detail, reclaimed_grains }));
                                                                                    }
                                                                                    Ok(ScruplePayEcashOutcome::RejectedReclaimPending { code, detail, reclaim_error }) => {
                                                                                        pay_result.set(Some(CheckoutPayResult::Error(format!(
                                                                                            "Checkout rejected ({code}: {detail}), automatic reclaim pending: {reclaim_error}"
                                                                                        ))));
                                                                                    }
                                                                                    Err(e) => pay_result.set(Some(CheckoutPayResult::Error(e))),
                                                                                }
                                                                                confirm_step.set(false);
                                                                                busy.set(false);
                                                                            });
                                                                        },
                                                                        if *busy.read() { "Proving & Settling…" } else { "Confirm & Pay Instant" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            } else if let Some(ref unjoined) = first_unjoined_mint {
                                                {
                                                    let first_url = unjoined.urls.first().cloned().unwrap_or_default();
                                                    let url_for_join = first_url.clone();
                                                    let expected_fid = unjoined.federation_id.clone();
                                                    rsx! {
                                                        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 space-y-2",
                                                            p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                                                "Merchant accepts a Scruple mint you haven't joined yet"
                                                            }
                                                            p { class: "font-mono text-[11px] text-muted-foreground break-all",
                                                                "{unjoined.name.as_deref().unwrap_or(\"Federation\")} · {truncate_mid(&unjoined.federation_id, 10, 6)}"
                                                                if !first_url.is_empty() {
                                                                    " · {first_url}"
                                                                }
                                                            }
                                                            if !first_url.is_empty() {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *joining_fed.read() || !wallet_ready,
                                                                    class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let u = url_for_join.clone();
                                                                        let exp = expected_fid.clone();
                                                                        joining_fed.set(true);
                                                                        pay_result.set(None);
                                                                        spawn(async move {
                                                                            match scruple::join_federation(&u, None).await {
                                                                                Ok(joined) => {
                                                                                    if !joined.eq_ignore_ascii_case(&exp) {
                                                                                        pay_result.set(Some(CheckoutPayResult::Error(format!(
                                                                                            "Joined mint federation_id ({}) did not match checkout's declared federation_id ({})",
                                                                                            truncate_mid(&joined, 10, 6),
                                                                                            truncate_mid(&exp, 10, 6)
                                                                                        ))));
                                                                                    }
                                                                                }
                                                                                Err(e) => pay_result.set(Some(CheckoutPayResult::Error(e))),
                                                                            }
                                                                            joining_fed.set(false);
                                                                        });
                                                                    },
                                                                    if *joining_fed.read() { "Verifying & Joining…" } else { "Verify & Join Federation" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else if let Some(ref pay_addr) = snap.payment_address {
                                        {
                                            let addr_pay = pay_addr.clone();
                                            let grouped_addr = format_address_grouped(pay_addr);
                                            let amt_pay = snap.amount_grains;
                                            let qr_val = snap
                                                .payment_uri
                                                .clone()
                                                .unwrap_or_else(|| pay_addr.clone());
                                            let enough_l1 = l1_spendable >= amt_pay;
                                            rsx! {
                                                div { class: "space-y-3",
                                                    div { class: "flex justify-center",
                                                        div { class: "p-2.5 rounded-xl bg-white border border-border",
                                                            QrCodeSvg {
                                                                value: qr_val,
                                                                label: Some("ScruplePay L1 Checkout QR".to_string()),
                                                                class: Some("w-36 h-36".to_string()),
                                                            }
                                                        }
                                                    }
                                                    div { class: "rounded-xl border border-border bg-background p-3 space-y-1.5",
                                                        p { class: "text-[11px] text-muted-foreground", "Bech32m L1 Destination (4-char groups)" }
                                                        p { class: "font-mono text-[11px] break-all select-all text-foreground", "{grouped_addr}" }
                                                        div { class: "flex items-center justify-between pt-1",
                                                            span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                                "Saving Balance: {format_scruple_auto(l1_spendable)}"
                                                            }
                                                            CopyButton {
                                                                value: pay_addr.clone(),
                                                                label: Some("Copy Address".to_string()),
                                                                icon: true,
                                                            }
                                                        }
                                                    }

                                                    if !enough_l1 {
                                                        p { class: "text-amber-700 dark:text-amber-300",
                                                            "Insufficient self-custodial L1 Saving balance (have {format_scruple_auto(l1_spendable)})."
                                                        }
                                                    } else if !*confirm_step.read() {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read() || !wallet_ready,
                                                            class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| confirm_step.set(true),
                                                            "Review Fast-Fluff L1 Payment →"
                                                        }
                                                    } else {
                                                        div { class: "rounded-xl border border-teal-500/40 bg-teal-500/10 p-3 space-y-2.5",
                                                            p { class: "font-semibold text-foreground",
                                                                "Broadcast {format_scruple_auto(amt_pay)} on-chain (0-conf Fast Fluff) to {origin}?"
                                                            }
                                                            div { class: "flex gap-2",
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *busy.read(),
                                                                    class: "flex-1 py-2 rounded-xl border border-border bg-background hover:bg-accent font-medium cursor-pointer",
                                                                    onclick: move |_| confirm_step.set(false),
                                                                    "Back"
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *busy.read(),
                                                                    class: "flex-1 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let a = addr_pay.clone();
                                                                        busy.set(true);
                                                                        pay_result.set(None);
                                                                        spawn(async move {
                                                                            match scruplepay::pay_checkout_l1(&a, amt_pay).await {
                                                                                Ok(res) => {
                                                                                    recorded_l1_txid.set(Some(res.txid.clone()));
                                                                                    let patched = snapshot.peek().clone().map(|mut cur| {
                                                                                        cur.txid = Some(res.txid.clone());
                                                                                        if cur.status.trim().eq_ignore_ascii_case("new")
                                                                                            || cur.status.trim().is_empty()
                                                                                        {
                                                                                            cur.status = "processing".to_string();
                                                                                        }
                                                                                        cur
                                                                                    });
                                                                                    if let Some(cur) = patched {
                                                                                        snapshot.set(Some(cur));
                                                                                    }
                                                                                    pay_result.set(Some(CheckoutPayResult::Settled {
                                                                                        method: "onchain".to_string(),
                                                                                        receipt_ref: res.txid.clone(),
                                                                                        note: "L1 payment broadcast with Fast Fluff — watching live checkout SSE…".to_string(),
                                                                                    }));
                                                                                    let already_emitted = *settled_emitted.peek();
                                                                                    if !already_emitted {
                                                                                        settled_emitted.set(true);
                                                                                        if let Some(cb) = on_settled {
                                                                                            cb.call(("scruple_onchain".to_string(), res.txid));
                                                                                        }
                                                                                    }
                                                                                }
                                                                                Err(e) => pay_result.set(Some(CheckoutPayResult::Error(e))),
                                                                            }
                                                                            confirm_step.set(false);
                                                                            busy.set(false);
                                                                        });
                                                                    },
                                                                    if *busy.read() { "Signing & Broadcasting L1…" } else { "Confirm & Broadcast L1" }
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
            }
        }
    }
}
