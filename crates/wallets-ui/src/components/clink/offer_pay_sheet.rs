//! CLINK Offer (`noffer1…`) payment drawer (`Sheet` from `crates/ui`).
//!
//! Handles Fixed, Variable, and Spontaneous offers (`kind:21001`), follows
//! `code: 3` moved-offer redirects once, displays `code: 5` min/max range
//! errors, enforces [`OfferInvoiceCheck`], routes settlement across configured
//! Bitcoin Lightning rails (`Spark`, `Cashu → LN`, `NWC`, `CLINK Debit`, `WebLN`),
//! and always provides a zero-wallet BOLT11 QR/Copy fallback (`LightningInvoicePanel`).

use dioxus::prelude::*;
use nostrblue_core::services::payments::asset::PaymentAsset;
use nostrblue_core::services::payments::coordinator::{
    self, AvailableRailOption, CoordinatorPayOutcome, PaymentTarget,
};
use nostrblue_protocol::clink::{
    ClinkPointerParser, NOffer, OfferPriceType, SatRange, CLINK_OFFER_MAX_DESCRIPTION_CHARS,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::wallet_keys::rail_ids;

use crate::components::icons::{AlertTriangleIcon, BoltIcon, CheckCircleIcon, QrCodeIcon, XIcon};
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, truncate_middle, AmountAsset, WalletAmountInput,
};
use crate::components::{
    LightningInvoicePanel, Sheet, SheetContent, SheetDescription, SheetHeader, SheetSide,
    SheetTitle, UserAvatar, WotAuthorCue,
};
use crate::stores::clink_store::{
    self, OfferInvoiceCheck, OfferRedirectChanges, OfferRequestOutcome,
};
use crate::stores::profiles;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedOfferInvoice {
    bolt11: String,
    sats: u64,
    needs_approval: bool,
    payment_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingOfferRedirect {
    original_offer: NOffer,
    redirected_offer: NOffer,
    redirected_bech32: String,
    changes: OfferRedirectChanges,
    message: Option<String>,
    requested_amount_sats: Option<u64>,
    requested_description: Option<String>,
}

fn format_offer_price_label(offer: &NOffer) -> String {
    let base = match (offer.price_type, offer.price_sats) {
        (OfferPriceType::Fixed, Some(s)) => format!("Fixed · {}", format_sats_exact(s)),
        (OfferPriceType::Fixed, None) => "Fixed Price".to_string(),
        (OfferPriceType::Variable, Some(s)) => format!("Variable · {}", format_sats_exact(s)),
        (OfferPriceType::Variable, None) => "Variable Amount".to_string(),
        (OfferPriceType::Spontaneous, _) => "Tip / Spontaneous".to_string(),
    };
    match offer
        .currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(cur) => format!("{base} ({})", cur.to_ascii_uppercase()),
        None => base,
    }
}

#[component]
pub fn ClinkOfferPaySheet(
    mut open: Signal<bool>,
    offer_bech32: String,
    #[props(default)]
    recipient_pubkey: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let parsed_offer = ClinkPointerParser::parse_offer(offer_bech32.trim());
    let initial_price = parsed_offer.as_ref().and_then(|o| o.price_sats);

    let mut amount_sats = use_signal(|| initial_price);
    let mut description = use_signal(String::new);
    let mut requesting = use_signal(|| false);
    let mut range_hint = use_signal(|| Option::<SatRange>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut pending_redirect = use_signal(|| Option::<PendingOfferRedirect>::None);
    let mut active_offer_bech32 = use_signal(|| offer_bech32.clone());
    let mut redirect_pubkey_changed = use_signal(|| false);
    let mut resolved = use_signal(|| Option::<ResolvedOfferInvoice>::None);
    let mut selected_rail = use_signal(|| Option::<String>::None);
    let mut show_qr_fallback = use_signal(|| false);
    let mut paying = use_signal(|| false);
    let mut paid_rail = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);
    let offer_rpc_guard = crate::hooks::use_stale_guard();

    // Reset state and invalidate any in-flight offer RPC when switching offers.
    let mut last_offer = use_signal(|| offer_bech32.clone());
    if *last_offer.peek() != offer_bech32 {
        offer_rpc_guard.bump();
        last_offer.set(offer_bech32.clone());
        active_offer_bech32.set(offer_bech32.clone());
        redirect_pubkey_changed.set(false);
        requesting.set(false);
        amount_sats.set(initial_price);
        description.set(String::new());
        range_hint.set(None);
        error_msg.set(None);
        pending_redirect.set(None);
        resolved.set(None);
        selected_rail.set(None);
        show_qr_fallback.set(false);
        paid_rail.set(None);
        ambiguous_warning.set(None);
    }

    let is_open = *open.read();
    let effective_recipient_pubkey = if *redirect_pubkey_changed.read() {
        None
    } else {
        recipient_pubkey.clone()
    };
    let recipient_profile = effective_recipient_pubkey
        .as_deref()
        .and_then(profiles::get_cached_profile);

    let desc_chars = description.read().chars().count();

    // Evaluate instant BTC rails once an invoice is resolved.
    let current_redirect = pending_redirect.read().clone();
    let current_resolved = resolved.read().clone();
    let current_offer_bech32 = active_offer_bech32.read().clone();
    let active_parsed_offer = ClinkPointerParser::parse_offer(current_offer_bech32.trim());
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let instant_rails: Vec<AvailableRailOption> = if let Some(ref inv) = current_resolved {
        let eval_target = PaymentTarget {
            asset: PaymentAsset::BtcSats,
            amount_sats: inv.sats,
            bolt11: Some(inv.bolt11.clone()),
            recipient_pubkey: effective_recipient_pubkey.clone(),
            ..Default::default()
        };
        coordinator::evaluate_available_rails(&eval_target)
            .into_iter()
            .filter(|opt| {
                opt.readiness.is_ready()
                    && (opt.rail_id != rail_ids::CLINK_DEBIT || has_signer)
                    && matches!(
                        opt.rail_id.as_str(),
                        rail_ids::SPARK
                            | rail_ids::NWC
                            | rail_ids::CLINK_DEBIT
                            | rail_ids::CASHU_LIGHTNING
                            | rail_ids::WEBLN
                    )
            })
            .collect()
    } else {
        Vec::new()
    };

    let active_rail = selected_rail
        .read()
        .as_ref()
        .and_then(|sel| instant_rails.iter().find(|r| &r.rail_id == sel).cloned())
        .or_else(|| instant_rails.first().cloned());

    rsx! {
        Sheet {
            open: Some(is_open),
            on_open_change: move |next: bool| {
                if !next && *paying.peek() {
                    return;
                }
                open.set(next);
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: Some("w-full sm:max-w-md bg-background border-s border-border flex flex-col max-h-screen overflow-y-auto scrollbar-styled".to_string()),
                SheetHeader {
                    div { class: "flex items-center justify-between gap-2 p-4 border-b border-border",
                        div { class: "flex items-center gap-2 min-w-0",
                            div { class: "w-8 h-8 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                BoltIcon { class: "w-4 h-4".to_string() }
                            }
                            div { class: "min-w-0",
                                SheetTitle { class: "text-base font-bold text-foreground",
                                    "Pay CLINK Offer"
                                }
                                SheetDescription { class: "text-xs text-muted-foreground truncate font-mono",
                                    "{truncate_middle(&current_offer_bech32, 12, 8)}"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Close CLINK Offer sheet",
                            disabled: *paying.read(),
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-40 cursor-pointer",
                            onclick: move |_| {
                                if *paying.peek() {
                                    return;
                                }
                                open.set(false);
                                on_close.call(());
                            },
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                div { class: "p-4 sm:p-5 space-y-4 flex-1",
                    // Recipient profile card if known and not invalidated by a pubkey-changing redirect
                    if let Some(ref pk) = effective_recipient_pubkey {
                        div { class: "rounded-xl border border-border bg-card p-3 flex items-center gap-2.5",
                            UserAvatar {
                                picture: recipient_profile.as_ref().and_then(|p| p.picture.clone()),
                                name: recipient_profile
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| truncate_middle(pk, 8, 6)),
                                class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(pk.clone()),
                            }
                            div { class: "min-w-0",
                                div { class: "flex items-center gap-1.5",
                                    span { class: "text-sm font-semibold text-foreground truncate",
                                        {
                                            recipient_profile
                                                .as_ref()
                                                .map(|p| p.get_display_name())
                                                .unwrap_or_else(|| truncate_middle(pk, 8, 6))
                                        }
                                    }
                                    WotAuthorCue { author_pubkey: pk.clone() }
                                }
                                div { class: "text-[11px] text-muted-foreground", "CLINK Offer Recipient" }
                            }
                        }
                    }

                    if let Some(ref offer) = active_parsed_offer {
                        // Offer metadata badge strip
                        div { class: "flex flex-wrap items-center gap-2 text-xs",
                            span { class: "px-2.5 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300 font-semibold",
                                match (offer.price_type, offer.price_sats) {
                                    (OfferPriceType::Fixed, Some(s)) => format!("Fixed · {}", format_sats_exact(s)),
                                    (OfferPriceType::Fixed, None) => "Fixed Price".to_string(),
                                    (OfferPriceType::Variable, _) => "Variable Amount".to_string(),
                                    (OfferPriceType::Spontaneous, _) => "Tip / Spontaneous".to_string(),
                                }
                            }
                            if let Some(ref ptr) = offer.pointer {
                                span { class: "px-2 py-0.5 rounded-full border border-border bg-muted/40 font-mono text-muted-foreground",
                                    "#{truncate_middle(ptr, 12, 6)}"
                                }
                            }
                            span { class: "text-muted-foreground", "{offer.relays.len()} relay(s)" }
                        }

                        if let Some(ref rail_name) = *paid_rail.read() {
                            div { class: "rounded-2xl border border-emerald-500/35 bg-emerald-500/10 p-5 text-center space-y-2",
                                CheckCircleIcon { class: "w-9 h-9 text-emerald-500 mx-auto".to_string() }
                                h4 { class: "text-base font-bold text-foreground", "Offer Paid!" }
                                p { class: "text-xs text-muted-foreground",
                                    "Settled instantaneously via {rail_name}."
                                }
                                button {
                                    r#type: "button",
                                    class: "mt-2 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                    onclick: move |_| {
                                        open.set(false);
                                        on_close.call(());
                                    },
                                    "Done"
                                }
                            }
                        } else if let Some(ref inv) = current_resolved {
                            // ── Step 2: Pay or Scan Resolved BOLT11 ──
                            div { class: "space-y-4",
                                div { class: "rounded-xl border border-border bg-card p-4 space-y-1.5",
                                    div { class: "text-xs text-muted-foreground", "Verified Offer Invoice" }
                                    div { class: "text-2xl font-bold font-mono tabular-nums text-foreground",
                                        "{format_sats_exact(inv.sats)}"
                                    }
                                    if let Some(fiat) = format_btc_fiat_reactive(inv.sats) {
                                        div { class: "text-xs text-muted-foreground tabular-nums", "≈ {fiat}" }
                                    }
                                }

                                if inv.needs_approval {
                                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 flex items-start gap-2 text-xs text-amber-700 dark:text-amber-300",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        span {
                                            "This offer returned a dynamic amount ({format_sats_exact(inv.sats)}). Verify the amount carefully before paying."
                                        }
                                    }
                                }

                                if let Some(ref warn) = *ambiguous_warning.read() {
                                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-700 dark:text-amber-300 space-y-2",
                                        p { class: "font-semibold", "Payment Status Unconfirmed — Retry Locked" }
                                        p { "{warn}" }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-medium cursor-pointer",
                                            onclick: move |_| ambiguous_warning.set(None),
                                            "I Checked My Wallet — Unlock"
                                        }
                                    }
                                }

                                if let Some(ref err) = *error_msg.read() {
                                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                        "{err}"
                                    }
                                }

                                if !instant_rails.is_empty() && !*show_qr_fallback.read() {
                                    div { class: "space-y-2",
                                        label { class: "text-xs font-medium text-muted-foreground", "Pay With" }
                                        div { class: "space-y-1.5",
                                            for rail in instant_rails.iter().cloned() {
                                                {
                                                    let is_sel = active_rail.as_ref().is_some_and(|a| a.rail_id == rail.rail_id);
                                                    let rid = rail.rail_id.clone();
                                                    rsx! {
                                                        button {
                                                            key: "{rail.rail_id}",
                                                            r#type: "button",
                                                            class: if is_sel {
                                                                "w-full px-3.5 py-2.5 rounded-xl border-2 border-primary bg-primary/5 flex items-center justify-between text-start cursor-pointer"
                                                            } else {
                                                                "w-full px-3.5 py-2.5 rounded-xl border border-border bg-card hover:bg-accent/50 flex items-center justify-between text-start cursor-pointer"
                                                            },
                                                            onclick: move |_| selected_rail.set(Some(rid.clone())),
                                                            div { class: "text-xs font-semibold text-foreground", "{rail.label}" }
                                                            if let Some(bal) = match &rail.readiness {
                                                                coordinator::RailReadiness::Ready { balance, .. } => balance.as_ref().map(|b| b.format_exact()),
                                                                _ => None,
                                                            } {
                                                                span { class: "text-[11px] font-mono text-muted-foreground tabular-nums", "{bal}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(rail) = active_rail.clone() {
                                        {
                                            let inv_bolt11 = inv.bolt11.clone();
                                            let inv_sats = inv.sats;
                                            let inv_hash = inv.payment_hash.clone();
                                            let rec_pk = effective_recipient_pubkey.clone();
                                            let offer_str = current_offer_bech32.clone();
                                            let rail_id = rail.rail_id.clone();
                                            let rail_label = rail.label.clone();
                                            let rail_mint = rail.selected_mint.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    disabled: *paying.read() || ambiguous_warning.read().is_some(),
                                                    class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        if *paying.peek() || ambiguous_warning.peek().is_some() {
                                                            return;
                                                        }
                                                        paying.set(true);
                                                        error_msg.set(None);
                                                        let target = PaymentTarget {
                                                            asset: PaymentAsset::BtcSats,
                                                            amount_sats: inv_sats,
                                                            bolt11: Some(inv_bolt11.clone()),
                                                            recipient_pubkey: rec_pk.clone(),
                                                            ..Default::default()
                                                        };
                                                        let rid = rail_id.clone();
                                                        let rlabel = rail_label.clone();
                                                        let rmint = rail_mint.clone();
                                                        let h_opt = inv_hash.clone();
                                                        let pk_opt = rec_pk.clone();
                                                        let off = offer_str.clone();
                                                        spawn(async move {
                                                            match coordinator::pay_via_rail(&rid, &target, rmint.as_deref()).await {
                                                                CoordinatorPayOutcome::Paid { .. } => {
                                                                    if !*redirect_pubkey_changed.peek()
                                                                        && let (Some(h), Some(pk)) = (h_opt, pk_opt)
                                                                    {
                                                                        clink_store::record_clink_offer_payee(&h, &pk, &off);
                                                                    }
                                                                    paid_rail.set(Some(rlabel));
                                                                }
                                                                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                                                    ambiguous_warning.set(Some(reason));
                                                                }
                                                                CoordinatorPayOutcome::Failed { reason, .. } => {
                                                                    error_msg.set(Some(reason));
                                                                }
                                                            }
                                                            paying.set(false);
                                                        });
                                                    },
                                                    if *paying.read() {
                                                        "Paying via {rail_label}…"
                                                    } else {
                                                        "Pay {format_sats_exact(inv_sats)} via {rail_label}"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    button {
                                        r#type: "button",
                                        disabled: *paying.read() || ambiguous_warning.read().is_some(),
                                        class: "w-full inline-flex items-center justify-center gap-1.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            if *paying.peek() || ambiguous_warning.peek().is_some() {
                                                return;
                                            }
                                            show_qr_fallback.set(true);
                                        },
                                        QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Show Invoice QR / Copy Instead"
                                    }
                                } else {
                                    // Zero-wallet / explicit QR fallback
                                    {
                                        let fallback_hash = inv.payment_hash.clone();
                                        let fallback_pk = effective_recipient_pubkey.clone();
                                        let fallback_offer = current_offer_bech32.clone();
                                        let current_lock = ambiguous_warning.read().clone();
                                        rsx! {
                                            LightningInvoicePanel {
                                                invoice: inv.bolt11.clone(),
                                                expected_sats: Some(inv.sats),
                                                locked_reason: current_lock,
                                                on_paying_change: move |busy: bool| {
                                                    paying.set(busy);
                                                },
                                                on_paid: move |_| {
                                                    if !*redirect_pubkey_changed.peek()
                                                        && let (Some(h), Some(pk)) =
                                                            (&fallback_hash, &fallback_pk)
                                                    {
                                                        clink_store::record_clink_offer_payee(
                                                            h,
                                                            pk,
                                                            &fallback_offer,
                                                        );
                                                    }
                                                    paid_rail.set(Some("Lightning".to_string()));
                                                },
                                                on_ambiguous: move |msg: String| {
                                                    ambiguous_warning.set(Some(msg));
                                                    error_msg.set(None);
                                                },
                                                on_failed: move |msg: String| {
                                                    error_msg.set(Some(msg));
                                                },
                                            }
                                        }
                                    }
                                    if !instant_rails.is_empty() {
                                        button {
                                            r#type: "button",
                                            disabled: *paying.read() || ambiguous_warning.read().is_some(),
                                            class: "w-full py-2 rounded-xl border border-border text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                            onclick: move |_| {
                                                if *paying.peek() || ambiguous_warning.peek().is_some() {
                                                    return;
                                                }
                                                show_qr_fallback.set(false);
                                            },
                                            "Back to Instant Wallet Pay"
                                        }
                                    }
                                }
                            }
                        } else if let Some(ref redir) = current_redirect {
                            // ── Step 1b: Explicit Confirmation for Material Offer Redirect ──
                            {
                                let redir_for_confirm = redir.clone();
                                let orig_price_label = format_offer_price_label(&redir.original_offer);
                                let new_price_label = format_offer_price_label(&redir.redirected_offer);
                                rsx! {
                                    div { class: "space-y-4",
                                        div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3.5 space-y-2 text-xs text-amber-800 dark:text-amber-200",
                                            div { class: "flex items-start gap-2 font-semibold",
                                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5 text-amber-600 dark:text-amber-400".to_string() }
                                                span { "Offer Redirect Requires Your Confirmation" }
                                            }
                                            p {
                                                "The offer service redirected this payment request to a different offer with changed payment terms. Verify the updated payee and price carefully before continuing."
                                            }
                                            if let Some(ref msg) = redir.message {
                                                p { class: "text-[11px] opacity-90", "Service note: {msg}" }
                                            }
                                        }

                                        div { class: "rounded-xl border border-border bg-card p-3.5 space-y-3 text-xs",
                                            div { class: "space-y-1",
                                                div { class: "flex items-center justify-between text-muted-foreground",
                                                    span { "Payee Service Pubkey" }
                                                    if redir.changes.pubkey_changed {
                                                        span { class: "px-1.5 py-0.5 rounded bg-destructive/15 text-destructive font-semibold text-[10px]",
                                                            "CHANGED"
                                                        }
                                                    }
                                                }
                                                div { class: "font-mono text-[11px] text-muted-foreground",
                                                    "Original: {truncate_middle(&redir.original_offer.pubkey, 10, 8)}"
                                                }
                                                div {
                                                    class: if redir.changes.pubkey_changed {
                                                        "font-mono text-[11px] font-semibold text-destructive"
                                                    } else {
                                                        "font-mono text-[11px] text-foreground"
                                                    },
                                                    "Redirected: {truncate_middle(&redir.redirected_offer.pubkey, 10, 8)}"
                                                }
                                            }

                                            div { class: "border-t border-border pt-2.5 space-y-1",
                                                div { class: "flex items-center justify-between text-muted-foreground",
                                                    span { "Offer Price & Terms" }
                                                    if redir.changes.price_type_changed || redir.changes.price_sats_changed || redir.changes.currency_changed {
                                                        span { class: "px-1.5 py-0.5 rounded bg-amber-500/20 text-amber-700 dark:text-amber-300 font-semibold text-[10px]",
                                                            "CHANGED"
                                                        }
                                                    }
                                                }
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "Original: {orig_price_label}"
                                                }
                                                div { class: "text-[11px] font-semibold text-foreground",
                                                    "Redirected: {new_price_label}"
                                                }
                                            }

                                            div { class: "border-t border-border pt-2.5 space-y-1",
                                                div { class: "text-muted-foreground", "Redirected Offer Pointer" }
                                                div { class: "font-mono text-[11px] text-foreground break-all",
                                                    "{truncate_middle(&redir.redirected_bech32, 16, 10)}"
                                                }
                                                if let Some(ref ptr) = redir.redirected_offer.pointer {
                                                    div { class: "font-mono text-[11px] text-muted-foreground",
                                                        "Pointer ID: #{truncate_middle(ptr, 12, 6)}"
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(ref err) = *error_msg.read() {
                                            div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                                "{err}"
                                            }
                                        }

                                        div { class: "flex flex-col gap-2",
                                            button {
                                                r#type: "button",
                                                disabled: *requesting.read(),
                                                class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    if *requesting.peek() {
                                                        return;
                                                    }
                                                    let follow_offer = redir_for_confirm.redirected_offer.clone();
                                                    let follow_bech32 = redir_for_confirm.redirected_bech32.clone();
                                                    let pubkey_changed = redir_for_confirm.changes.pubkey_changed;
                                                    let follow_amt = if follow_offer.price_type == OfferPriceType::Fixed
                                                        && follow_offer.price_sats.is_some()
                                                    {
                                                        follow_offer.price_sats
                                                    } else {
                                                        redir_for_confirm.requested_amount_sats
                                                    };
                                                    let follow_desc = redir_for_confirm.requested_description.clone();
                                                    let stamp = offer_rpc_guard.bump();
                                                    requesting.set(true);
                                                    error_msg.set(None);
                                                    spawn(async move {
                                                        // Confirmed redirect is executed with 0 remaining redirect hops.
                                                        let outcome = clink_store::request_offer_invoice_with_max_hops(
                                                            &follow_offer,
                                                            follow_amt,
                                                            follow_desc.as_deref(),
                                                            0,
                                                        )
                                                        .await;
                                                        if offer_rpc_guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        match outcome {
                                                            OfferRequestOutcome::Invoice {
                                                                bolt11,
                                                                amount_check,
                                                                ..
                                                            } => {
                                                                pending_redirect.set(None);
                                                                match amount_check {
                                                                    OfferInvoiceCheck::Matches { sats } => {
                                                                        active_offer_bech32.set(follow_bech32);
                                                                        redirect_pubkey_changed.set(pubkey_changed);
                                                                        let hash = bolt11
                                                                            .parse::<lightning_invoice::Bolt11Invoice>()
                                                                            .ok()
                                                                            .map(|i| i.payment_hash().to_string());
                                                                        resolved.set(Some(ResolvedOfferInvoice {
                                                                            bolt11,
                                                                            sats,
                                                                            needs_approval: true,
                                                                            payment_hash: hash,
                                                                        }));
                                                                    }
                                                                    OfferInvoiceCheck::NeedsApproval { sats } => {
                                                                        active_offer_bech32.set(follow_bech32);
                                                                        redirect_pubkey_changed.set(pubkey_changed);
                                                                        let hash = bolt11
                                                                            .parse::<lightning_invoice::Bolt11Invoice>()
                                                                            .ok()
                                                                            .map(|i| i.payment_hash().to_string());
                                                                        resolved.set(Some(ResolvedOfferInvoice {
                                                                            bolt11,
                                                                            sats,
                                                                            needs_approval: true,
                                                                            payment_hash: hash,
                                                                        }));
                                                                    }
                                                                    OfferInvoiceCheck::Rejected(reason) => {
                                                                        error_msg.set(Some(reason));
                                                                    }
                                                                }
                                                            }
                                                            OfferRequestOutcome::RedirectRequiresConfirmation { .. } => {
                                                                pending_redirect.set(None);
                                                                error_msg.set(Some(
                                                                    "CLINK offer redirect limit exceeded".to_string(),
                                                                ));
                                                            }
                                                            OfferRequestOutcome::InvalidAmount {
                                                                message,
                                                                range,
                                                            } => {
                                                                pending_redirect.set(None);
                                                                range_hint.set(range);
                                                                error_msg.set(Some(message));
                                                            }
                                                            OfferRequestOutcome::Error(err) => {
                                                                pending_redirect.set(None);
                                                                error_msg.set(Some(err));
                                                            }
                                                        }
                                                        requesting.set(false);
                                                    });
                                                },
                                                if *requesting.read() {
                                                    "Requesting From Redirected Offer…"
                                                } else {
                                                    "Accept Redirect & Request Invoice"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: *requesting.read(),
                                                class: "w-full py-2 px-4 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    offer_rpc_guard.bump();
                                                    pending_redirect.set(None);
                                                    error_msg.set(None);
                                                },
                                                "Cancel Redirect"
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            // ── Step 1: Configure & Request Invoice ──
                            {
                                let offer_for_req = offer.clone();
                                let needs_amount = offer.price_type != OfferPriceType::Fixed
                                    || offer.price_sats.is_none();
                                let cur_range = range_hint.read().clone();
                                rsx! {
                                    div { class: "space-y-4",
                                        if needs_amount {
                                            WalletAmountInput {
                                                asset: AmountAsset::BtcSats,
                                                amount_native: amount_sats,
                                                label: "Amount".to_string(),
                                                disabled: *requesting.read(),
                                                min_hint: cur_range.as_ref().and_then(|r| r.min),
                                                max_hint: cur_range.as_ref().and_then(|r| r.max),
                                            }
                                        } else if let Some(fixed) = offer.price_sats {
                                            div { class: "rounded-xl border border-border bg-card p-4 space-y-1",
                                                div { class: "text-xs text-muted-foreground", "Fixed Offer Price" }
                                                div { class: "text-2xl font-bold font-mono tabular-nums text-foreground",
                                                    "{format_sats_exact(fixed)}"
                                                }
                                                if let Some(fiat) = format_btc_fiat_reactive(fixed) {
                                                    div { class: "text-xs text-muted-foreground tabular-nums", "≈ {fiat}" }
                                                }
                                            }
                                        }

                                        div { class: "space-y-1.5",
                                            div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                                label { "Note / Message (optional)" }
                                                span { class: "tabular-nums", "{desc_chars}/{CLINK_OFFER_MAX_DESCRIPTION_CHARS}" }
                                            }
                                            input {
                                                r#type: "text",
                                                aria_label: "CLINK offer note",
                                                placeholder: "Optional note to recipient",
                                                value: "{description}",
                                                disabled: *requesting.read(),
                                                class: "w-full rounded-xl border border-border bg-background px-3.5 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                                                oninput: move |evt| {
                                                    let capped: String = evt
                                                        .value()
                                                        .chars()
                                                        .take(CLINK_OFFER_MAX_DESCRIPTION_CHARS)
                                                        .collect();
                                                    description.set(capped);
                                                },
                                            }
                                        }

                                        if let Some(ref err) = *error_msg.read() {
                                            div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                                "{err}"
                                            }
                                        }

                                        button {
                                            r#type: "button",
                                            disabled: *requesting.read() || (needs_amount && amount_sats.read().is_none()),
                                            class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                if *requesting.peek() {
                                                    return;
                                                }
                                                let amt = if needs_amount {
                                                    *amount_sats.peek()
                                                } else {
                                                    offer_for_req.price_sats
                                                };
                                                let desc = description.peek().trim().to_string();
                                                let desc_opt = (!desc.is_empty()).then_some(desc);
                                                let offer_req = offer_for_req.clone();
                                                let stamp = offer_rpc_guard.bump();
                                                requesting.set(true);
                                                error_msg.set(None);
                                                spawn(async move {
                                                    let outcome = clink_store::request_offer_invoice(
                                                        &offer_req,
                                                        amt,
                                                        desc_opt.as_deref(),
                                                    )
                                                    .await;
                                                    if offer_rpc_guard.is_stale(stamp) {
                                                        return;
                                                    }
                                                    match outcome {
                                                        OfferRequestOutcome::Invoice {
                                                            bolt11,
                                                            amount_check,
                                                            ..
                                                        } => match amount_check {
                                                            OfferInvoiceCheck::Matches { sats } => {
                                                                let hash = bolt11
                                                                    .parse::<lightning_invoice::Bolt11Invoice>()
                                                                    .ok()
                                                                    .map(|i| i.payment_hash().to_string());
                                                                resolved.set(Some(ResolvedOfferInvoice {
                                                                    bolt11,
                                                                    sats,
                                                                    needs_approval: false,
                                                                    payment_hash: hash,
                                                                }));
                                                            }
                                                            OfferInvoiceCheck::NeedsApproval { sats } => {
                                                                let hash = bolt11
                                                                    .parse::<lightning_invoice::Bolt11Invoice>()
                                                                    .ok()
                                                                    .map(|i| i.payment_hash().to_string());
                                                                resolved.set(Some(ResolvedOfferInvoice {
                                                                    bolt11,
                                                                    sats,
                                                                    needs_approval: true,
                                                                    payment_hash: hash,
                                                                }));
                                                            }
                                                            OfferInvoiceCheck::Rejected(reason) => {
                                                                error_msg.set(Some(reason));
                                                            }
                                                        },
                                                        OfferRequestOutcome::RedirectRequiresConfirmation {
                                                            original_offer,
                                                            redirected_offer,
                                                            redirected_bech32,
                                                            changes,
                                                            message,
                                                        } => {
                                                            pending_redirect.set(Some(
                                                                PendingOfferRedirect {
                                                                    original_offer,
                                                                    redirected_offer,
                                                                    redirected_bech32,
                                                                    changes,
                                                                    message,
                                                                    requested_amount_sats: amt,
                                                                    requested_description: desc_opt,
                                                                },
                                                            ));
                                                        }
                                                        OfferRequestOutcome::InvalidAmount {
                                                            message,
                                                            range,
                                                        } => {
                                                            range_hint.set(range);
                                                            error_msg.set(Some(message));
                                                        }
                                                        OfferRequestOutcome::Error(err) => {
                                                            error_msg.set(Some(err));
                                                        }
                                                    }
                                                    requesting.set(false);
                                                });
                                            },
                                            if *requesting.read() { "Requesting Invoice…" } else { "Request Lightning Invoice" }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-4 text-xs text-destructive",
                            "Invalid CLINK Offer pointer (noffer1…)."
                        }
                    }
                }
            }
        }
    }
}
