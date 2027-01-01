//! Embeddable CLINK Debits (`ndebit1…`) & Offers (`noffer1…`) workspace inside
//! `/wallet?asset=btc&wallet=clink`.

use dioxus::prelude::*;
use nostrblue_protocol::clink::ClinkPointerParser;
use nostrblue_protocol::nip99_commerce::format_sats_exact;

use super::{AddClinkDebitModal, ClinkBudgetModal, ClinkOfferPaySheet};
use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, CheckCircleIcon, PlusIcon, SendIcon, ShieldIcon, TrashIcon,
};
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, is_lnurl_or_lightning_address, resolve_lnurl_or_lud16_invoice,
    truncate_middle, AmountAsset, PreSendReviewDetails, PreSendReviewModal, WalletAmountInput,
};
use nostrblue_ui::use_stale_guard;
use crate::components::{ConfirmModal, CopyButton};
use crate::stores::clink_store::{
    self, ClinkDebitEntry, ClinkDebitPayOutcome, ClinkDebitsStoreStoreExt, CLINK_DEBITS,
};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};

fn validate_manual_bolt11_invoice(raw: &str) -> Result<(String, u64), String> {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw)
        .trim()
        .to_string();
    let parsed = validate_invoice(&cleaned, InvoiceExpectation::default())?;
    let Some(msats) = parsed.amount_milli_satoshis() else {
        return Err("Amountless invoices are not supported for safety.".to_string());
    };
    if msats == 0 || !msats.is_multiple_of(1000) {
        return Err(
            "Invoice must specify a positive whole-satoshi amount (0-msat and sub-satoshi invoices are not supported here)."
                .to_string(),
        );
    }
    Ok((cleaned, msats / 1000))
}

/// Cross-hub prefill intent routed into [`ClinkDebitWorkspace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClinkPrefillAction {
    ConnectDebit(String),
    PayOffer {
        offer_bech32: String,
        recipient_pubkey: Option<String>,
    },
    PayInvoice(String),
}

#[component]
pub fn ClinkDebitWorkspace(
    #[props(default)]
    external_prefill: Option<Signal<Option<ClinkPrefillAction>>>,
) -> Element {
    let mut add_modal_open = use_signal(|| false);
    let mut add_initial_pointer = use_signal(|| Option::<String>::None);
    let mut budget_modal_open = use_signal(|| false);
    let mut budget_entry = use_signal(|| Option::<ClinkDebitEntry>::None);
    let mut offer_sheet_open = use_signal(|| false);
    let mut offer_sheet_bech32 = use_signal(String::new);
    let mut offer_sheet_recipient = use_signal(|| Option::<String>::None);
    let mut remove_target_id = use_signal(|| Option::<String>::None);

    // Quick pay form (accepts BOLT11 invoice, `noffer1…`, Lightning Address, or LNURL)
    let mut pay_input = use_signal(String::new);
    let lnurl_amount_sats = use_signal(|| Option::<u64>::None);
    let mut resolving_lnurl = use_signal(|| false);
    let lnurl_resolve_guard = use_stale_guard();
    let mut pay_error = use_signal(|| Option::<String>::None);
    let mut pay_success = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);
    let mut review_open = use_signal(|| false);
    let mut review_details = use_signal(|| Option::<PreSendReviewDetails>::None);
    let mut pending_bolt11 = use_signal(|| Option::<(String, u64)>::None);
    let mut paying = use_signal(|| false);

    // Hydrate saved connections for the active account.
    use_effect(move || {
        let _ = auth_store::AUTH_STATE.read().is_authenticated;
        clink_store::load_for_current_account();
    });

    // Consume external prefill intents from `/wallet` Universal QR / deep links.
    use_effect(move || {
        let Some(mut ext) = external_prefill else {
            return;
        };
        if ext.read().is_none() {
            return;
        }
        if let Some(action) = ext.take() {
            match action {
                ClinkPrefillAction::ConnectDebit(ptr) => {
                    add_initial_pointer.set(Some(ptr));
                    add_modal_open.set(true);
                }
                ClinkPrefillAction::PayOffer {
                    offer_bech32,
                    recipient_pubkey,
                } => {
                    offer_sheet_bech32.set(offer_bech32);
                    offer_sheet_recipient.set(recipient_pubkey);
                    offer_sheet_open.set(true);
                }
                ClinkPrefillAction::PayInvoice(inv) => {
                    pay_input.set(inv);
                }
            }
        }
    });

    let store = CLINK_DEBITS.resolve();
    let entries = store.entries().read().clone();
    let active_entry = clink_store::active_debit_entry_tracked();
    let my_clink_offer = auth_store::get_pubkey()
        .and_then(|pk| profiles::get_cached_profile(&pk))
        .and_then(|p| p.clink_offer);

    rsx! {
        div { class: "space-y-5",
            // ── Spend-Only CLINK Debits Hero ──
            section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-4 shadow-xs",
                div { class: "flex flex-wrap items-start justify-between gap-3",
                    div { class: "space-y-1 min-w-0",
                        div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground",
                            BoltIcon { class: "w-3.5 h-3.5 text-orange-500".to_string() }
                            span { "CLINK Debits (ndebit1…)" }
                        }
                        div { class: "text-xl sm:text-2xl font-bold tracking-tight text-foreground",
                            "Spend-only · Remote balance"
                        }
                        p { class: "text-xs text-muted-foreground max-w-xl leading-relaxed",
                            "CLINK Debits let your Nostr signer authorize instant Lightning payments and recurring spending budgets on an external wallet without exposing balances or admin keys."
                        }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer shrink-0",
                        onclick: move |_| {
                            add_initial_pointer.set(None);
                            add_modal_open.set(true);
                        },
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "Connect ndebit1…"
                    }
                }

                if let Some(ref own_offer) = my_clink_offer {
                    div { class: "rounded-xl border border-orange-500/25 bg-orange-500/[0.06] px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                        div { class: "min-w-0",
                            span { class: "font-semibold text-foreground", "Your Profile CLINK Offer: " }
                            span { class: "font-mono text-muted-foreground", "{truncate_middle(own_offer, 14, 8)}" }
                        }
                        CopyButton {
                            value: own_offer.clone(),
                            label: Some("Copy Offer".to_string()),
                        }
                    }
                }
            }

            // ── Connected CLINK Debit Accounts ──
            section { class: "space-y-2.5",
                h3 { class: "text-sm font-bold text-foreground", "Connected Debit Wallets ({entries.len()})" }
                if entries.is_empty() {
                    div { class: "rounded-2xl border border-dashed border-border bg-card/60 p-6 text-center space-y-3",
                        p { class: "text-sm font-medium text-foreground", "No CLINK Debit wallets connected yet" }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Paste an ndebit1… pointer to enable 1-click CLINK payments across zaps, Marketplace checkout, and /wallet."
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                            onclick: move |_| {
                                add_initial_pointer.set(None);
                                add_modal_open.set(true);
                            },
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            "Connect CLINK Debit"
                        }
                    }
                } else {
                    div { class: "space-y-2.5",
                        for entry in entries {
                            {
                                let is_active = active_entry.as_ref().is_some_and(|a| a.id == entry.id);
                                let is_session = entry.parse_pointer().is_ok_and(|d| d.is_session());
                                let id_for_select = entry.id.clone();
                                let id_for_remove = entry.id.clone();
                                let entry_for_budget = entry.clone();
                                rsx! {
                                    div {
                                        key: "{entry.id}",
                                        class: if is_active {
                                            "rounded-2xl border-2 border-orange-500/60 bg-card p-4 flex flex-wrap items-center justify-between gap-3"
                                        } else {
                                            "rounded-2xl border border-border bg-card p-4 flex flex-wrap items-center justify-between gap-3"
                                        },
                                        div { class: "min-w-0 space-y-1",
                                            div { class: "flex items-center gap-2",
                                                span { class: "text-sm font-semibold text-foreground truncate", "{entry.alias}" }
                                                if is_active {
                                                    span { class: "px-2 py-0.5 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 text-[10px] font-semibold",
                                                        "Active"
                                                    }
                                                }
                                                if is_session {
                                                    span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-semibold",
                                                        "Single-use"
                                                    }
                                                }
                                            }
                                            div { class: "text-xs font-mono text-muted-foreground",
                                                "Service: {truncate_middle(&entry.service_pubkey, 10, 8)} · {entry.relays.len()} relay(s)"
                                            }
                                        }
                                        div { class: "flex flex-wrap items-center gap-1.5",
                                            if !is_active {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                                    onclick: move |_| clink_store::set_active_debit_id(&id_for_select),
                                                    "Set Active"
                                                }
                                            }
                                            if !is_session {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                                    onclick: move |_| {
                                                        budget_entry.set(Some(entry_for_budget.clone()));
                                                        budget_modal_open.set(true);
                                                    },
                                                    ShieldIcon { class: "w-3.5 h-3.5 text-orange-500".to_string() }
                                                    "Request Budget"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Remove CLINK debit",
                                                class: "p-1.5 rounded-lg border border-border hover:bg-destructive/10 text-muted-foreground hover:text-destructive cursor-pointer",
                                                onclick: move |_| remove_target_id.set(Some(id_for_remove.clone())),
                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Quick Pay (CLINK Offer or BOLT11 Invoice) ──
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "space-y-1",
                    h3 { class: "text-sm font-bold text-foreground", "Pay CLINK Offer or Lightning Invoice" }
                    p { class: "text-xs text-muted-foreground",
                        "Paste any noffer1… offer (payable from any configured BTC wallet or QR) or a BOLT11 invoice to pay via your active CLINK Debit."
                    }
                }

                textarea {
                    rows: "3",
                    aria_label: "CLINK offer, BOLT11 invoice, Lightning Address, or LNURL",
                    placeholder: "noffer1…, lnbc1…, user@domain, or lnurl1…",
                    value: "{pay_input}",
                    class: "w-full rounded-xl border border-border bg-background p-3 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                    oninput: move |evt| {
                        pay_input.set(evt.value());
                        pay_error.set(None);
                        pay_success.set(None);
                    },
                }

                if is_lnurl_or_lightning_address(&pay_input.read()) {
                    WalletAmountInput {
                        asset: AmountAsset::BtcSats,
                        amount_native: lnurl_amount_sats,
                        label: "Amount to Send (Lightning Address / LNURL)".to_string(),
                    }
                }

                if let Some(ref warn) = *ambiguous_warning.read() {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-700 dark:text-amber-300 space-y-2",
                        div { class: "flex items-center gap-1.5 font-semibold",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Payment Status Unconfirmed — Retry Locked"
                        }
                        p { "{warn}" }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-medium cursor-pointer",
                            onclick: move |_| ambiguous_warning.set(None),
                            "I Checked My Wallet — Unlock"
                        }
                    }
                }

                if let Some(ref err) = *pay_error.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }
                if let Some(ref ok) = *pay_success.read() {
                    div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "{ok}"
                    }
                }

                button {
                    r#type: "button",
                    disabled: pay_input.read().trim().is_empty()
                        || *paying.read()
                        || *resolving_lnurl.read()
                        || ambiguous_warning.read().is_some(),
                    class: "inline-flex items-center gap-1.5 px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        if *resolving_lnurl.peek() || *paying.peek() {
                            return;
                        }
                        let raw = pay_input.peek().trim().to_string();
                        pay_error.set(None);
                        pay_success.set(None);
                        if ClinkPointerParser::parse_offer(&raw).is_some() {
                            offer_sheet_bech32.set(raw);
                            offer_sheet_recipient.set(None);
                            offer_sheet_open.set(true);
                            return;
                        }
                        if ClinkPointerParser::parse_debit(&raw).is_some() {
                            add_initial_pointer.set(Some(raw));
                            add_modal_open.set(true);
                            return;
                        }
                        if !*nostr_client::HAS_SIGNER.peek() {
                            pay_error.set(Some("Sign in with a Nostr signer to pay Lightning invoices via CLINK Debit.".to_string()));
                            return;
                        }
                        let Some(active) = clink_store::active_debit_entry() else {
                            pay_error.set(Some("Connect a CLINK Debit wallet first to pay Lightning invoices directly.".to_string()));
                            return;
                        };
                        if is_lnurl_or_lightning_address(&raw) {
                            let Some(sats) = (*lnurl_amount_sats.peek()).filter(|&s| s > 0) else {
                                pay_error.set(Some(
                                    "Enter a positive satoshi amount for this Lightning Address or LNURL.".to_string(),
                                ));
                                return;
                            };
                            resolving_lnurl.set(true);
                            let stamp = lnurl_resolve_guard.bump();
                            let active_alias = active.alias.clone();
                            spawn(async move {
                                match resolve_lnurl_or_lud16_invoice(&raw, sats).await {
                                    Ok(bolt11) => {
                                        if lnurl_resolve_guard.is_stale(stamp) {
                                            return;
                                        }
                                        match validate_manual_bolt11_invoice(&bolt11) {
                                            Ok((cleaned, inv_sats)) if inv_sats == sats => {
                                                pending_bolt11.set(Some((cleaned, inv_sats)));
                                                review_details.set(Some(PreSendReviewDetails {
                                                    title: "Confirm CLINK Debit Payment".to_string(),
                                                    recipient_label: raw,
                                                    recipient_pubkey: None,
                                                    rail_label: format!("CLINK Debit · {}", active_alias),
                                                    amount_display: format_sats_exact(inv_sats),
                                                    fiat_display: format_btc_fiat_reactive(inv_sats),
                                                    fee_display: Some("Routed by CLINK wallet".to_string()),
                                                    total_display: format_sats_exact(inv_sats),
                                                    memo: None,
                                                    warnings: vec![],
                                                    confirm_label: format!("Pay {}", format_sats_exact(inv_sats)),
                                                }));
                                                review_open.set(true);
                                            }
                                            Ok(_) => {
                                                pay_error.set(Some(
                                                    "LNURL endpoint returned an invoice whose amount does not match your requested satoshis.".to_string(),
                                                ));
                                            }
                                            Err(e) => pay_error.set(Some(e)),
                                        }
                                    }
                                    Err(e) => {
                                        if !lnurl_resolve_guard.is_stale(stamp) {
                                            pay_error.set(Some(e));
                                        }
                                    }
                                }
                                if !lnurl_resolve_guard.is_stale(stamp) {
                                    resolving_lnurl.set(false);
                                }
                            });
                            return;
                        }
                        match validate_manual_bolt11_invoice(&raw) {
                            Ok((cleaned, sats)) => {
                                pending_bolt11.set(Some((cleaned.clone(), sats)));
                                review_details.set(Some(PreSendReviewDetails {
                                    title: "Confirm CLINK Debit Payment".to_string(),
                                    recipient_label: truncate_middle(&cleaned, 18, 12),
                                    recipient_pubkey: None,
                                    rail_label: format!("CLINK Debit · {}", active.alias),
                                    amount_display: format_sats_exact(sats),
                                    fiat_display: format_btc_fiat_reactive(sats),
                                    fee_display: Some("Routed by CLINK wallet".to_string()),
                                    total_display: format_sats_exact(sats),
                                    memo: None,
                                    warnings: vec![],
                                    confirm_label: format!("Pay {}", format_sats_exact(sats)),
                                }));
                                review_open.set(true);
                            }
                            Err(e) => pay_error.set(Some(e)),
                        }
                    },
                    SendIcon { class: "w-3.5 h-3.5".to_string() }
                    if *resolving_lnurl.read() {
                        "Resolving LNURL…"
                    } else {
                        "Continue"
                    }
                }
            }

            AddClinkDebitModal {
                open: add_modal_open,
                initial_pointer: add_initial_pointer.read().clone(),
                on_close: move |_| add_modal_open.set(false),
            }

            ClinkBudgetModal {
                open: budget_modal_open,
                entry: budget_entry.read().clone(),
                on_close: move |_| budget_modal_open.set(false),
            }

            if *offer_sheet_open.read() {
                ClinkOfferPaySheet {
                    open: offer_sheet_open,
                    offer_bech32: offer_sheet_bech32.read().clone(),
                    recipient_pubkey: offer_sheet_recipient.read().clone(),
                    on_close: move |_| offer_sheet_open.set(false),
                }
            }

            PreSendReviewModal {
                open: review_open,
                details: review_details.read().clone(),
                submitting: *paying.read(),
                on_close: move |_| {
                    if !*paying.peek() {
                        review_open.set(false);
                    }
                },
                on_confirm: move |_| {
                    if *paying.peek() || ambiguous_warning.peek().is_some() {
                        return;
                    }
                    let Some((bolt11, sats)) = pending_bolt11.peek().clone() else {
                        return;
                    };
                    if !*nostr_client::HAS_SIGNER.peek() {
                        pay_error.set(Some("Sign in with a Nostr signer to use CLINK Debits.".to_string()));
                        review_open.set(false);
                        return;
                    }
                    if let Err(e) = validate_manual_bolt11_invoice(&bolt11) {
                        pay_error.set(Some(e));
                        review_open.set(false);
                        return;
                    }
                    let Some(active) = clink_store::active_debit_entry() else {
                        pay_error.set(Some("No active CLINK Debit wallet.".to_string()));
                        review_open.set(false);
                        return;
                    };
                    let debit = match active.parse_pointer() {
                        Ok(d) => d,
                        Err(e) => {
                            pay_error.set(Some(e));
                            review_open.set(false);
                            return;
                        }
                    };
                    paying.set(true);
                    pay_error.set(None);
                    spawn(async move {
                        match clink_store::pay_invoice_via_clink_debit(&debit, &bolt11, Some(sats), None).await {
                            ClinkDebitPayOutcome::Paid { .. } => {
                                pay_success.set(Some("Invoice paid via CLINK Debit!".to_string()));
                                pay_input.set(String::new());
                                pending_bolt11.set(None);
                                review_open.set(false);
                            }
                            ClinkDebitPayOutcome::Ambiguous(reason) => {
                                ambiguous_warning.set(Some(reason));
                                review_open.set(false);
                            }
                            ClinkDebitPayOutcome::Failed { reason, .. } => {
                                pay_error.set(Some(reason));
                                review_open.set(false);
                            }
                        }
                        paying.set(false);
                    });
                },
            }

            if let Some(ref target_id) = *remove_target_id.read() {
                {
                    let tid = target_id.clone();
                    rsx! {
                        ConfirmModal {
                            title: "Remove CLINK Debit connection?".to_string(),
                            message: "This removes the ndebit1… pointer from nostr.blue. You can reconnect it anytime.".to_string(),
                            confirm_text: Some("Remove".to_string()),
                            on_confirm: move |_| {
                                clink_store::remove_debit_connection(&tid);
                                remove_target_id.set(None);
                            },
                            on_cancel: move |_| remove_target_id.set(None),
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
    use bitcoin::hashes::{sha256, Hash};
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder};

    fn signed_invoice(msats: Option<u64>, created_offset_secs: i64, expiry_secs: u64) -> String {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x55; 32]).unwrap();
        let hash = sha256::Hash::hash(b"clink-workspace-test-invoice");
        let now = crate::platform::timestamp::now_secs() as i64;
        let ts = (now + created_offset_secs).max(1) as u64;
        let mut builder = InvoiceBuilder::new(Currency::Bitcoin)
            .description("CLINK workspace test".to_string())
            .payment_hash(hash)
            .payment_secret(lightning_invoice::PaymentSecret([0x66; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(ts))
            .expiry_time(std::time::Duration::from_secs(expiry_secs));
        if let Some(m) = msats {
            builder = builder.amount_milli_satoshis(m);
        }
        builder
            .min_final_cltv_expiry_delta(40)
            .build_signed(|msg_hash| secp.sign_ecdsa_recoverable(msg_hash, &sk))
            .unwrap()
            .to_string()
    }

    #[test]
    fn clink_manual_bolt11_validator_rejects_subsat_zero_and_expired() {
        let ok_inv = signed_invoice(Some(100_000), 0, 3600);
        let (cleaned, sats) =
            validate_manual_bolt11_invoice(&format!("Lightning:{ok_inv}")).expect("valid");
        assert_eq!(cleaned, ok_inv);
        assert_eq!(sats, 100);

        assert!(validate_manual_bolt11_invoice(&signed_invoice(Some(0), 0, 3600)).is_err());
        assert!(validate_manual_bolt11_invoice(&signed_invoice(Some(500), 0, 3600)).is_err());
        assert!(validate_manual_bolt11_invoice(&signed_invoice(Some(1_999), 0, 3600)).is_err());
        assert!(validate_manual_bolt11_invoice(&signed_invoice(None, 0, 3600)).is_err());
        assert!(validate_manual_bolt11_invoice(&signed_invoice(Some(5_000), -7200, 60)).is_err());
    }
}
