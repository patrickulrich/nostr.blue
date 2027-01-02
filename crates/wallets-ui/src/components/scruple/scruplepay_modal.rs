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
use std::time::Duration;

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_scruple_auto};
use nostrblue_protocol::scruple_uri::{parse_scruple_input, ParsedScrupleInput};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use super::{federation_display_name, format_address_grouped, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, ShieldIcon,
};
use crate::components::QrCodeSvg;
use crate::stores::auth_store;
use crate::stores::scruple::scruplepay::{
    self, ScruplePayCheckoutSnapshot, ScruplePayEcashOutcome, ScruplePaySseHandle,
};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

/// Immutable invoice binding captured on initial checkout snapshot load (`P0-20`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct CheckoutBaseline {
    amount_grains: u64,
    payment_address: Option<String>,
}

fn normalize_optional_address(addr: Option<&str>) -> Option<String> {
    addr.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Fail-closed validation of a ScruplePay checkout snapshot against an optional caller-bound
/// `expected_grains` order total and an optional initial [`CheckoutBaseline`] (`P0-20`):
/// - Rejects zero `amount_grains` or zero `expected_grains`.
/// - Enforces exact `expected_grains` match across `snap.amount_grains`, `snap.ecash.amount_grains`,
///   `snap.effective_remaining_grains()`, and `snap.payment_uri` / `ecash.payment_request_uri` `amount=`.
/// - Rejects any post-load SSE mutation of `amount_grains` or `payment_address`.
fn validate_checkout_snapshot_binding(
    snap: &ScruplePayCheckoutSnapshot,
    expected_grains: Option<u64>,
    baseline: Option<&CheckoutBaseline>,
) -> Result<CheckoutBaseline, String> {
    if snap.amount_grains == 0 {
        return Err("Checkout invoice reported a zero amount; refusing to proceed.".to_string());
    }
    let norm_addr = normalize_optional_address(snap.payment_address.as_deref());

    if let Some(base) = baseline {
        if snap.amount_grains != base.amount_grains {
            return Err(format!(
                "Checkout server mutated invoice amount mid-session ({} -> {} grains); payment blocked.",
                base.amount_grains, snap.amount_grains
            ));
        }
        if norm_addr != base.payment_address {
            return Err(
                "Checkout server mutated payment_address mid-session; payment blocked.".to_string(),
            );
        }
    }

    if let Some(exp) = expected_grains {
        if exp == 0 {
            return Err("Expected checkout amount must be greater than zero.".to_string());
        }
        if snap.amount_grains != exp {
            return Err(format!(
                "Checkout invoice amount ({} grains) does not match expected order amount ({exp} grains).",
                snap.amount_grains
            ));
        }
    }

    let required_grains = expected_grains.unwrap_or(snap.amount_grains);

    if let Some(ref ecash) = snap.ecash {
        if ecash.amount_grains > 0 && ecash.amount_grains != required_grains {
            return Err(format!(
                "Checkout eCash amount ({} grains) does not match expected amount ({required_grains} grains).",
                ecash.amount_grains
            ));
        }
        if expected_grains.is_some()
            && snap.ecash_enabled
            && !ecash.accepted_mints.is_empty()
            && ecash.amount_grains != required_grains
        {
            return Err(format!(
                "Checkout eCash section amount ({} grains) does not match expected order amount ({required_grains} grains).",
                ecash.amount_grains
            ));
        }
        if let Some(ecash_uri) = ecash
            .payment_request_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match parse_scruple_input(ecash_uri) {
                Ok(ParsedScrupleInput::EcashPaymentRequest { amount_grains, .. }) => {
                    if let Some(uri_amt) = amount_grains
                        && uri_amt != required_grains
                    {
                        return Err(format!(
                            "Checkout eCash payment_request_uri amount ({uri_amt} grains) does not match expected amount ({required_grains} grains)."
                        ));
                    }
                    if expected_grains.is_some() && amount_grains != Some(required_grains) {
                        return Err(
                            "Checkout eCash payment_request_uri is missing an exact matching amount parameter."
                                .to_string(),
                        );
                    }
                }
                _ => {
                    return Err(
                        "Checkout eCash payment_request_uri is invalid or unsupported.".to_string(),
                    );
                }
            }
        }
    }

    let remaining = snap.effective_remaining_grains();
    if remaining > required_grains {
        return Err(format!(
            "Checkout remaining balance ({remaining} grains) exceeds expected amount ({required_grains} grains)."
        ));
    }
    if let Some(exp) = expected_grains {
        let unpaid =
            !snap.is_settled() && !snap.is_processing() && snap.effective_paid_grains() == 0;
        if unpaid && remaining != exp {
            return Err(format!(
                "Checkout remaining balance ({remaining} grains) does not match expected order amount ({exp} grains)."
            ));
        }
    }

    if let Some(raw_uri) = snap
        .payment_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match parse_scruple_input(raw_uri) {
            Ok(ParsedScrupleInput::L1PaymentRequest {
                address,
                amount_grains,
                ..
            }) => {
                if let Some(uri_amt) = amount_grains
                    && uri_amt != required_grains
                {
                    return Err(format!(
                        "Checkout payment_uri amount ({uri_amt} grains) does not match expected amount ({required_grains} grains)."
                    ));
                }
                if expected_grains.is_some() && amount_grains != Some(required_grains) {
                    return Err(
                        "Checkout payment_uri is missing an exact matching amount= parameter."
                            .to_string(),
                    );
                }
                if let Some(ref expected_addr) = norm_addr
                    && !address.trim().eq_ignore_ascii_case(expected_addr)
                {
                    return Err(
                        "Checkout payment_uri destination address does not match invoice payment_address."
                            .to_string(),
                    );
                }
            }
            Ok(ParsedScrupleInput::EcashPaymentRequest { amount_grains, .. }) => {
                if let Some(uri_amt) = amount_grains
                    && uri_amt != required_grains
                {
                    return Err(format!(
                        "Checkout payment_uri amount ({uri_amt} grains) does not match expected amount ({required_grains} grains)."
                    ));
                }
                if expected_grains.is_some() && amount_grains != Some(required_grains) {
                    return Err(
                        "Checkout payment_uri is missing an exact matching amount= parameter."
                            .to_string(),
                    );
                }
            }
            _ => {
                return Err(
                    "Checkout payment_uri is invalid or uses an unsupported scheme.".to_string(),
                );
            }
        }
    }

    Ok(CheckoutBaseline {
        amount_grains: snap.amount_grains,
        payment_address: norm_addr,
    })
}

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
    /// Optional expected order amount in grains (`1 XSL = 100,000,000 grains`); when present,
    /// the checkout modal fails closed if the server invoice, eCash block, remaining balance,
    /// or `payment_uri` `amount=` does not match exactly (`P0-20`).
    #[props(default)]
    expected_grains: Option<u64>,
    /// Optional callback `(proof_medium, proof)` invoked when payment settles (used by Marketplace orders).
    #[props(default)]
    on_settled: Option<EventHandler<(String, String)>>,
) -> Element {
    let mut snapshot = use_signal(|| Option::<ScruplePayCheckoutSnapshot>::None);
    let mut initial_baseline = use_signal(|| Option::<CheckoutBaseline>::None);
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
    let countdown_guard = crate::hooks::use_stale_guard();
    let toast = consume_toast();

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

    // Fetch snapshot whenever `(open, origin, invoice_id, expected_grains)` changes; tear down SSE on close.
    {
        let orig = origin.clone();
        let inv = invoice_id.clone();
        let exp_grains = expected_grains;
        use_effect(use_reactive!(|(orig, inv, exp_grains)| {
            let _ = exp_grains;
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
            initial_baseline.set(None);
            load_error.set(None);
            confirm_step.set(false);
            pay_result.set(None);
            recorded_l1_txid.set(None);
            settled_emitted.set(false);
            fetch_action.call((orig, inv));
        }));
    }

    // Apply `fetch_action` results with fail-closed amount/address binding and attach live SSE stream.
    {
        let orig = origin.clone();
        let inv = invoice_id.clone();
        let exp_grains = expected_grains;
        use_effect(use_reactive!(|(orig, inv, exp_grains)| {
            let Some(val) = fetch_action.value() else {
                return;
            };
            match val {
                Ok(snap_sig) => {
                    let snap = snap_sig.read().clone();
                    let baseline = match validate_checkout_snapshot_binding(&snap, exp_grains, None) {
                        Ok(base) => base,
                        Err(reason) => {
                            if let Some(prev) = sse_handle.write().take() {
                                prev.stop();
                            }
                            snapshot.set(None);
                            initial_baseline.set(None);
                            confirm_step.set(false);
                            load_error.set(Some(reason));
                            return;
                        }
                    };
                    load_error.set(None);
                    initial_baseline.set(Some(baseline.clone()));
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
                        let open_sig = open;
                        let mut snap_sig = snapshot;
                        let mut recorded_l1_txid_sig = recorded_l1_txid;
                        let mut settled_emitted_sig = settled_emitted;
                        let mut load_error_sig = load_error;
                        let mut confirm_step_sig = confirm_step;
                        let mut sse_handle_sig = sse_handle;
                        let on_settled_cb = on_settled;
                        let pinned_baseline = baseline;
                        let handle = scruplepay::start_checkout_sse_stream(
                            orig.clone(),
                            inv.clone(),
                            exp,
                            move |mut updated| {
                                if !open_sig.try_peek().map(|v| *v).unwrap_or(false) {
                                    if let Ok(mut slot) = sse_handle_sig.try_write()
                                        && let Some(h) = slot.take()
                                    {
                                        h.stop();
                                    }
                                    return;
                                }
                                if let Err(reason) = validate_checkout_snapshot_binding(
                                    &updated,
                                    exp_grains,
                                    Some(&pinned_baseline),
                                ) {
                                    if let Ok(mut slot) = sse_handle_sig.try_write()
                                        && let Some(h) = slot.take()
                                    {
                                        h.stop();
                                    }
                                    if let Ok(mut s) = snap_sig.try_write() {
                                        *s = None;
                                    }
                                    if let Ok(mut c) = confirm_step_sig.try_write() {
                                        *c = false;
                                    }
                                    if let Ok(mut err) = load_error_sig.try_write() {
                                        *err = Some(reason);
                                    }
                                    return;
                                }

                                // Preserve any already-recorded L1 txid so SSE frames without
                                // `txid` never clobber a previously captured L1 transaction hash.
                                let prev_txid = recorded_l1_txid_sig
                                    .try_peek()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .or_else(|| {
                                        snap_sig.try_peek().ok().and_then(|g| {
                                            g.as_ref().and_then(|prev| {
                                                prev.detected_l1_txid().map(str::to_string)
                                            })
                                        })
                                    });
                                if let Some(new_txid) = updated.detected_l1_txid() {
                                    if let Ok(mut slot) = recorded_l1_txid_sig.try_write() {
                                        *slot = Some(new_txid.to_string());
                                    }
                                } else if let Some(keep_txid) = prev_txid {
                                    updated.txid = Some(keep_txid);
                                }

                                let settled_now =
                                    updated.is_settled() && !updated.has_remaining_balance();
                                let callback_payload = if settled_now
                                    && open_sig.try_peek().map(|v| *v).unwrap_or(false)
                                {
                                    let should_emit = if let Ok(mut emitted) =
                                        settled_emitted_sig.try_write()
                                    {
                                        if !*emitted {
                                            *emitted = true;
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    };
                                    should_emit.then(|| {
                                        scruplepay::checkout_settlement_callback_payload(&updated)
                                    })
                                } else {
                                    None
                                };
                                if let Ok(mut s) = snap_sig.try_write() {
                                    *s = Some(updated);
                                }
                                if let Some((medium, proof)) = callback_payload
                                    && open_sig.try_peek().map(|v| *v).unwrap_or(false)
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
        }));
    }

    // Countdown tick while modal is open.
    // Bump the stale guard on every `open` transition (including close) so rapid
    // open -> close -> open toggles within 1s retire the prior loop instead of
    // stacking duplicate countdown timers.
    use_effect(move || {
        let is_open = *open.read();
        let stamp = countdown_guard.bump();
        if !is_open {
            return;
        }
        now_secs.set(crate::platform::timestamp::now_secs());
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                if countdown_guard.is_stale(stamp) || !*open.peek() {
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
                                                                            if expected_grains.is_some_and(|exp| exp != amt_pay) {
                                                                                pay_result.set(Some(CheckoutPayResult::Error(
                                                                                    "Checkout invoice amount no longer matches expected order amount.".to_string(),
                                                                                )));
                                                                                confirm_step.set(false);
                                                                                return;
                                                                            }
                                                                            let o = orig_pay.clone();
                                                                            let i = inv_pay.clone();
                                                                            let f = fed_id.clone();
                                                                            let m = memo_pay.clone();
                                                                            let session_gen = auth_store::session_generation();
                                                                            let toast_api = toast;
                                                                            let pinned_base = initial_baseline.peek().clone();
                                                                            let exp_grains = expected_grains;
                                                                            busy.set(true);
                                                                            pay_result.set(None);
                                                                            // P0-20: Run detached so closing/unmounting the modal mid-flight
                                                                            // never cancels HTTP reconciliation or bearer-token auto-reclaim.
                                                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                                                "scruplepay_checkout_ecash",
                                                                                async move {
                                                                                    let outcome = scruplepay::submit_checkout_ecash_payment(
                                                                                        o,
                                                                                        i.clone(),
                                                                                        f,
                                                                                        amt_pay,
                                                                                        m,
                                                                                    )
                                                                                    .await;
                                                                                    if !auth_store::session_current(session_gen) {
                                                                                        return;
                                                                                    }
                                                                                    let modal_visible = open
                                                                                        .try_peek()
                                                                                        .map(|v| *v)
                                                                                        .unwrap_or(false);
                                                                                    let same_invoice = snapshot
                                                                                        .try_peek()
                                                                                        .ok()
                                                                                        .and_then(|s| s.as_ref().map(|x| x.id == i))
                                                                                        .unwrap_or(false);
                                                                                    match outcome {
                                                                                        Ok(ScruplePayEcashOutcome::Settled {
                                                                                            snapshot: s_opt,
                                                                                            receipt,
                                                                                            reconciled_after_timeout,
                                                                                        }) => {
                                                                                            if same_invoice
                                                                                                && let Some(s) = s_opt
                                                                                                && validate_checkout_snapshot_binding(
                                                                                                    &s,
                                                                                                    exp_grains,
                                                                                                    pinned_base.as_ref(),
                                                                                                )
                                                                                                .is_ok()
                                                                                                && let Ok(mut slot) = snapshot.try_write()
                                                                                            {
                                                                                                *slot = Some(*s);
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
                                                                                            if same_invoice {
                                                                                                if let Ok(mut res_slot) = pay_result.try_write() {
                                                                                                    *res_slot = Some(CheckoutPayResult::Settled {
                                                                                                        method: "ecash".to_string(),
                                                                                                        receipt_ref: r_ref.clone(),
                                                                                                        note: note.clone(),
                                                                                                    });
                                                                                                }
                                                                                                let should_emit = if let Ok(mut emitted) =
                                                                                                    settled_emitted.try_write()
                                                                                                {
                                                                                                    if !*emitted {
                                                                                                        *emitted = true;
                                                                                                        true
                                                                                                    } else {
                                                                                                        false
                                                                                                    }
                                                                                                } else {
                                                                                                    false
                                                                                                };
                                                                                                if should_emit && let Some(cb) = on_settled {
                                                                                                    cb.call(("scruple_ecash".to_string(), proof));
                                                                                                }
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.success(
                                                                                                    format!("{note} (ref: {r_ref})"),
                                                                                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                        Ok(ScruplePayEcashOutcome::PendingOrPartial {
                                                                                            status: inv_status,
                                                                                            snapshot: s_opt,
                                                                                            receipt,
                                                                                            paid_grains,
                                                                                            remaining_grains,
                                                                                        }) => {
                                                                                            if same_invoice {
                                                                                                if let Some(s) = s_opt
                                                                                                    && validate_checkout_snapshot_binding(
                                                                                                        &s,
                                                                                                        exp_grains,
                                                                                                        pinned_base.as_ref(),
                                                                                                    )
                                                                                                    .is_ok()
                                                                                                    && let Ok(mut slot) = snapshot.try_write()
                                                                                                {
                                                                                                    *slot = Some(*s);
                                                                                                }
                                                                                                if let Ok(mut res_slot) = pay_result.try_write() {
                                                                                                    *res_slot = Some(CheckoutPayResult::PendingOrPartial {
                                                                                                        status: inv_status.clone(),
                                                                                                        paid_grains,
                                                                                                        remaining_grains,
                                                                                                        receipt_ref: receipt
                                                                                                            .map(|r| r.request_id)
                                                                                                            .filter(|r| !r.is_empty()),
                                                                                                    });
                                                                                                }
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.warning(
                                                                                                    format!("ScruplePay checkout pending ({inv_status})"),
                                                                                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                        Ok(ScruplePayEcashOutcome::ConflictAfterSwap {
                                                                                            request_id,
                                                                                            detail,
                                                                                        }) => {
                                                                                            if same_invoice
                                                                                                && let Ok(mut res_slot) = pay_result.try_write()
                                                                                            {
                                                                                                *res_slot = Some(CheckoutPayResult::ConflictAfterSwap {
                                                                                                    request_id: request_id.clone(),
                                                                                                    detail: detail.clone(),
                                                                                                });
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.warning(
                                                                                                    format!("ScruplePay 409 conflict — save refund receipt ID: {request_id}"),
                                                                                                    ToastOptions::new().duration(Duration::from_secs(8)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                        Ok(ScruplePayEcashOutcome::RejectedAndReclaimed {
                                                                                            code,
                                                                                            detail,
                                                                                            reclaimed_grains,
                                                                                        }) => {
                                                                                            if same_invoice
                                                                                                && let Ok(mut res_slot) = pay_result.try_write()
                                                                                            {
                                                                                                *res_slot = Some(CheckoutPayResult::Reclaimed {
                                                                                                    code: code.clone(),
                                                                                                    detail,
                                                                                                    reclaimed_grains,
                                                                                                });
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.warning(
                                                                                                    format!(
                                                                                                        "ScruplePay rejected ({code}) — reclaimed {} to Spending balance",
                                                                                                        format_scruple_auto(reclaimed_grains)
                                                                                                    ),
                                                                                                    ToastOptions::new().duration(Duration::from_secs(6)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                        Ok(ScruplePayEcashOutcome::RejectedReclaimPending {
                                                                                            code,
                                                                                            detail,
                                                                                            reclaim_error,
                                                                                        }) => {
                                                                                            let msg = format!(
                                                                                                "Checkout rejected ({code}: {detail}), automatic reclaim pending: {reclaim_error}"
                                                                                            );
                                                                                            if same_invoice
                                                                                                && let Ok(mut res_slot) = pay_result.try_write()
                                                                                            {
                                                                                                *res_slot = Some(CheckoutPayResult::Error(msg.clone()));
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.error(
                                                                                                    msg,
                                                                                                    ToastOptions::new().duration(Duration::from_secs(8)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                        Err(e) => {
                                                                                            if same_invoice
                                                                                                && let Ok(mut res_slot) = pay_result.try_write()
                                                                                            {
                                                                                                *res_slot = Some(CheckoutPayResult::Error(e.clone()));
                                                                                            }
                                                                                            if !modal_visible {
                                                                                                toast_api.error(
                                                                                                    format!("ScruplePay eCash checkout failed: {e}"),
                                                                                                    ToastOptions::new().duration(Duration::from_secs(6)),
                                                                                                );
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    if same_invoice {
                                                                                        if let Ok(mut c) = confirm_step.try_write() {
                                                                                            *c = false;
                                                                                        }
                                                                                        if let Ok(mut b) = busy.try_write() {
                                                                                            *b = false;
                                                                                        }
                                                                                    }
                                                                                },
                                                                            );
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
                                                    let all_urls_for_join = unjoined.urls.clone();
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
                                                            if !all_urls_for_join.is_empty() {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *joining_fed.read() || !wallet_ready,
                                                                    class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let urls = all_urls_for_join.clone();
                                                                        let exp = expected_fid.clone();
                                                                        joining_fed.set(true);
                                                                        pay_result.set(None);
                                                                        spawn(async move {
                                                                            if let Err(e) = scruple::join_federation_pinned(&urls, None, Some(&exp)).await {
                                                                                pay_result.set(Some(CheckoutPayResult::Error(e)));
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
                                            let inv_l1 = snap.id.clone();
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
                                                                        if expected_grains.is_some_and(|exp| exp != amt_pay) {
                                                                            pay_result.set(Some(CheckoutPayResult::Error(
                                                                                "Checkout invoice amount no longer matches expected order amount.".to_string(),
                                                                            )));
                                                                            confirm_step.set(false);
                                                                            return;
                                                                        }
                                                                        let a = addr_pay.clone();
                                                                        let inv_id_l1 = inv_l1.clone();
                                                                        let session_gen = auth_store::session_generation();
                                                                        let toast_api = toast;
                                                                        busy.set(true);
                                                                        pay_result.set(None);
                                                                        // P0-20: Run detached so closing/unmounting the modal mid-flight
                                                                        // never aborts L1 broadcast / state persistence.
                                                                        crate::platform::spawn::spawn_forever_catch_unwind(
                                                                            "scruplepay_checkout_l1",
                                                                            async move {
                                                                                let outcome = scruplepay::pay_checkout_l1(&a, amt_pay).await;
                                                                                if !auth_store::session_current(session_gen) {
                                                                                    return;
                                                                                }
                                                                                let modal_visible = open
                                                                                    .try_peek()
                                                                                    .map(|v| *v)
                                                                                    .unwrap_or(false);
                                                                                let same_invoice = snapshot
                                                                                    .try_peek()
                                                                                    .ok()
                                                                                    .and_then(|s| s.as_ref().map(|x| x.id == inv_id_l1))
                                                                                    .unwrap_or(false);
                                                                                match outcome {
                                                                                    Ok(res) => {
                                                                                        if same_invoice {
                                                                                            if let Ok(mut tx_slot) = recorded_l1_txid.try_write() {
                                                                                                *tx_slot = Some(res.txid.clone());
                                                                                            }
                                                                                            let patched = snapshot
                                                                                                .try_peek()
                                                                                                .ok()
                                                                                                .and_then(|g| g.clone())
                                                                                                .map(|mut cur| {
                                                                                                    cur.txid = Some(res.txid.clone());
                                                                                                    if cur.status.trim().eq_ignore_ascii_case("new")
                                                                                                        || cur.status.trim().is_empty()
                                                                                                    {
                                                                                                        cur.status = "processing".to_string();
                                                                                                    }
                                                                                                    cur
                                                                                                });
                                                                                            if let Some(cur) = patched
                                                                                                && let Ok(mut snap_slot) = snapshot.try_write()
                                                                                            {
                                                                                                *snap_slot = Some(cur);
                                                                                            }
                                                                                            if let Ok(mut res_slot) = pay_result.try_write() {
                                                                                                *res_slot = Some(CheckoutPayResult::Settled {
                                                                                                    method: "onchain".to_string(),
                                                                                                    receipt_ref: res.txid.clone(),
                                                                                                    note: "L1 payment broadcast with Fast Fluff — watching live checkout SSE…".to_string(),
                                                                                                });
                                                                                            }
                                                                                            let should_emit = if let Ok(mut emitted) =
                                                                                                settled_emitted.try_write()
                                                                                            {
                                                                                                if !*emitted {
                                                                                                    *emitted = true;
                                                                                                    true
                                                                                                } else {
                                                                                                    false
                                                                                                }
                                                                                            } else {
                                                                                                false
                                                                                            };
                                                                                            if should_emit && let Some(cb) = on_settled {
                                                                                                cb.call(("scruple_onchain".to_string(), res.txid.clone()));
                                                                                            }
                                                                                        }
                                                                                        if !modal_visible {
                                                                                            toast_api.success(
                                                                                                format!(
                                                                                                    "ScruplePay L1 payment broadcast ({})",
                                                                                                    truncate_mid(&res.txid, 10, 6)
                                                                                                ),
                                                                                                ToastOptions::new().duration(Duration::from_secs(5)),
                                                                                            );
                                                                                        }
                                                                                    }
                                                                                    Err(e) => {
                                                                                        if same_invoice
                                                                                            && let Ok(mut res_slot) = pay_result.try_write()
                                                                                        {
                                                                                            *res_slot = Some(CheckoutPayResult::Error(e.clone()));
                                                                                        }
                                                                                        if !modal_visible {
                                                                                            toast_api.error(
                                                                                                format!("ScruplePay L1 payment failed: {e}"),
                                                                                                ToastOptions::new().duration(Duration::from_secs(6)),
                                                                                            );
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if same_invoice {
                                                                                    if let Ok(mut c) = confirm_step.try_write() {
                                                                                        *c = false;
                                                                                    }
                                                                                    if let Ok(mut b) = busy.try_write() {
                                                                                        *b = false;
                                                                                    }
                                                                                }
                                                                            },
                                                                        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::scruple::scruplepay::{ScruplePayAcceptedMint, ScruplePayEcashDetails};

    fn sample_l1_address(byte: u8) -> String {
        bech32::segwit::encode(
            bech32::Hrp::parse("xsl").expect("valid xsl hrp"),
            bech32::Fe32::P,
            &[byte; 32],
        )
        .expect("valid mainnet xsl1p address")
    }

    fn base_snapshot(addr: &str, amount_grains: u64) -> ScruplePayCheckoutSnapshot {
        ScruplePayCheckoutSnapshot {
            id: "inv_test_1".to_string(),
            store_name: "Demo Shop".to_string(),
            order_id: Some("ord_1".to_string()),
            amount_grains,
            amount_xsl: Some("0.1".to_string()),
            received_grains: 0,
            paid_grains: None,
            remaining_grains: Some(amount_grains),
            default_payment_method: Some("ecash".to_string()),
            ecash_enabled: true,
            onchain_enabled: true,
            paid_method: None,
            ecash: Some(ScruplePayEcashDetails {
                enabled: true,
                accepted_mints: vec![ScruplePayAcceptedMint {
                    federation_id: "aa".repeat(32),
                    name: Some("Test Mint".to_string()),
                    urls: vec!["https://mint.example.com".to_string()],
                    swap_fee_grains: 0,
                }],
                amount_grains,
                memo: Some("Order 1".to_string()),
                payment_request_uri: Some(format!(
                    "scruple-ecash:{}?amount={amount_grains}&mint=https%3A%2F%2Fmint.example.com",
                    "aa".repeat(32)
                )),
            }),
            payment_address: Some(addr.to_string()),
            payment_uri: Some(format!("scruple:{addr}?amount=0.1")),
            network: Some("mainnet".to_string()),
            status: "new".to_string(),
            status_reason: None,
            txid: None,
            payments: Vec::new(),
            confirmations: 0,
            required_confirmations: 1,
            double_spend_detected: false,
            expires_at: None,
            expires_at_unix: Some(2_000_000_000),
        }
    }

    /// `P0-20`: fail-closed binding checks reject any mismatch in `amount_grains`,
    /// `ecash.amount_grains`, `effective_remaining_grains()`, or `payment_uri` `amount=`,
    /// and block any post-load SSE mutation of `amount_grains` or `payment_address`.
    #[test]
    fn checkout_snapshot_binding_enforces_expected_grains_and_rejects_sse_mutations() {
        let addr1 = sample_l1_address(0x11);
        let addr2 = sample_l1_address(0x22);
        let expected: u64 = 10_000_000; // 0.1 XSL

        let snap = base_snapshot(&addr1, expected);
        let baseline = validate_checkout_snapshot_binding(&snap, Some(expected), None)
            .expect("exact matching snapshot must pass");
        assert_eq!(baseline.amount_grains, expected);
        assert_eq!(baseline.payment_address.as_deref(), Some(addr1.as_str()));

        // 1. Mismatched `amount_grains` fails closed.
        let mut bad_amt = snap.clone();
        bad_amt.amount_grains = expected + 1;
        assert!(validate_checkout_snapshot_binding(&bad_amt, Some(expected), None).is_err());

        // 2. Mismatched `ecash.amount_grains` fails closed.
        let mut bad_ecash_amt = snap.clone();
        bad_ecash_amt.ecash.as_mut().unwrap().amount_grains = expected + 500;
        assert!(validate_checkout_snapshot_binding(&bad_ecash_amt, Some(expected), None).is_err());

        // 3. Mismatched `effective_remaining_grains()` on unpaid invoice fails closed.
        let mut bad_rem = snap.clone();
        bad_rem.remaining_grains = Some(expected + 100);
        assert!(validate_checkout_snapshot_binding(&bad_rem, Some(expected), None).is_err());

        let mut short_unpaid_rem = snap.clone();
        short_unpaid_rem.remaining_grains = Some(expected - 100);
        assert!(
            validate_checkout_snapshot_binding(&short_unpaid_rem, Some(expected), None).is_err()
        );

        // 4. Mismatched or missing `payment_uri` `amount=` fails closed.
        let mut bad_uri_amt = snap.clone();
        bad_uri_amt.payment_uri = Some(format!("scruple:{addr1}?amount=0.2"));
        assert!(validate_checkout_snapshot_binding(&bad_uri_amt, Some(expected), None).is_err());

        let mut missing_uri_amt = snap.clone();
        missing_uri_amt.payment_uri = Some(format!("scruple:{addr1}"));
        assert!(validate_checkout_snapshot_binding(&missing_uri_amt, Some(expected), None).is_err());

        // 5. `payment_uri` pointing to a different L1 address than `payment_address` fails closed.
        let mut spoofed_uri_addr = snap.clone();
        spoofed_uri_addr.payment_uri = Some(format!("scruple:{addr2}?amount=0.1"));
        assert!(
            validate_checkout_snapshot_binding(&spoofed_uri_addr, Some(expected), None).is_err()
        );

        // 6. SSE mutation of `amount_grains` rejected even when `expected_grains` is `None`.
        let mut sse_mut_amt = snap.clone();
        sse_mut_amt.amount_grains = expected + 10;
        sse_mut_amt.remaining_grains = Some(expected + 10);
        sse_mut_amt.ecash.as_mut().unwrap().amount_grains = expected + 10;
        sse_mut_amt.ecash.as_mut().unwrap().payment_request_uri = None;
        sse_mut_amt.payment_uri = None;
        assert!(validate_checkout_snapshot_binding(&sse_mut_amt, None, Some(&baseline)).is_err());

        // 7. SSE mutation of `payment_address` rejected even when `expected_grains` is `None`.
        let mut sse_mut_addr = snap.clone();
        sse_mut_addr.payment_address = Some(addr2.clone());
        sse_mut_addr.payment_uri = Some(format!("scruple:{addr2}?amount=0.1"));
        assert!(validate_checkout_snapshot_binding(&sse_mut_addr, None, Some(&baseline)).is_err());

        // 8. Valid SSE settlement transition (`status = settled`, `remaining_grains = Some(0)`) passes!
        let mut sse_settled = snap;
        sse_settled.status = "settled".to_string();
        sse_settled.paid_method = Some("ecash".to_string());
        sse_settled.paid_grains = Some(expected);
        sse_settled.remaining_grains = Some(0);
        assert!(
            validate_checkout_snapshot_binding(&sse_settled, Some(expected), Some(&baseline))
                .is_ok()
        );
    }
}
