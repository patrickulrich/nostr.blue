//! App-shell modal for BUD-07 Blossom payment challenges (402).
//!
//! Routes payments through the unified [`WalletPaymentCoordinator`] and
//! [`WalletRailPicker`] so users can pay any BUD-07 `X-Cashu` or `X-Lightning`
//! challenge with whichever rails they enabled in `/settings/payments` (Cashu
//! Direct, Cashu → Lightning melt, NWC NIP-47, WebLN, or QR / Copy BOLT11)
//! while remaining fully `playstore`-compliant.

use dioxus::prelude::*;
use nostr_blossom::client::BlossomPaymentProof;
use nostrblue_protocol::wallet_keys::rail_ids;

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, CopyIcon, WalletIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, QrCodeSvg, WalletRailPicker};
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{
    self, CoordinatorPayOutcome, PaymentTarget,
};
#[cfg(feature = "cashu")]
use crate::stores::media::blossom_payment;
use crate::stores::media::blossom_payment::{
    dismiss_prompt, parse_lightning_request, submit_proof, LightningDetails, PaymentPrompt,
    BLOSSOM_PAYMENT_PROMPT,
};

#[component]
pub fn BlossomPaymentModal() -> Element {
    let prompt = BLOSSOM_PAYMENT_PROMPT.read().clone();
    match prompt {
        None => rsx! {},
        Some(prompt) => rsx! {
            crate::components::PrivacyLockGate {
                scope: crate::stores::privacy_lock::LockScope::Wallet,
                label: Some("Blossom Payment".to_string()),
                on_cancel: move |_| {
                    dismiss_prompt();
                },
                PaymentModalInner { prompt }
            }
        },
    }
}

#[component]
fn PaymentModalInner(prompt: PaymentPrompt) -> Element {
    let modal_shown = use_signal(|| true);
    let mut status = use_signal(|| None::<String>);
    let mut error = use_signal(|| None::<String>);
    let mut ambiguous_warning = use_signal(|| None::<String>);
    let mut paying = use_signal(|| false);
    let mut manual_preimage = use_signal(String::new);
    let mut preimage_error = use_signal(|| None::<String>);

    let server = prompt.server.clone();
    let sha = prompt.sha256.clone();
    let operation = prompt.operation;
    let cursor = prompt.cursor.clone();
    let op_verb = prompt.operation.verb();

    let lightning: Option<LightningDetails> = prompt.lightning_request().and_then(|r| {
        parse_lightning_request(&r.request)
            .map_err(|e| {
                log::warn!("Unusable lightning challenge: {e}");
                e
            })
            .ok()
    });

    #[cfg(feature = "cashu")]
    let cashu: Option<blossom_payment::CashuDetails> = prompt.cashu_request().and_then(|r| {
        blossom_payment::decode_cashu_request(&r.request)
            .map_err(|e| {
                log::warn!("Unusable cashu challenge: {e}");
                e
            })
            .ok()
    });

    let lightning_amount_sats = lightning.as_ref().map(|l| l.amount_sats);
    #[cfg(feature = "cashu")]
    let cashu_amount_sats = cashu.as_ref().map(|c| c.amount);

    #[cfg(feature = "cashu")]
    let amount_mismatch = lightning_amount_sats
        .zip(cashu_amount_sats)
        .filter(|(ln, c)| ln != c);
    #[cfg(not(feature = "cashu"))]
    let amount_mismatch: Option<(u64, u64)> = None;

    // Evaluate each rail strictly against its own verified challenge amount so
    // an attacker cannot advertise a cheap `X-Lightning` fee while charging a
    // higher `X-Cashu` amount (or vice versa).
    let lightning_target = PaymentTarget {
        amount_sats: lightning_amount_sats.unwrap_or(0),
        bolt11: lightning.as_ref().map(|l| l.invoice.clone()),
        recipient_pubkey: None,
        recipient_lud16: None,
        recipient_cashu_mints: Vec::new(),
        recipient_cashu_p2pk: None,
        recipient_payto: Vec::new(),
        allow_pay_later: false,
        allowed_currencies: None,
        ..Default::default()
    };

    let mut options: Vec<coordinator::AvailableRailOption> = Vec::new();
    #[cfg(feature = "cashu")]
    if let Some(ref c) = cashu {
        let cashu_target = PaymentTarget {
            amount_sats: c.amount,
            bolt11: None,
            recipient_pubkey: None,
            recipient_lud16: None,
            recipient_cashu_mints: c.mints.clone(),
            recipient_cashu_p2pk: None,
            recipient_payto: Vec::new(),
            allow_pay_later: false,
            allowed_currencies: None,
            ..Default::default()
        };
        for opt in coordinator::evaluate_available_rails(&cashu_target) {
            if opt.rail_id == rail_ids::CASHU_DIRECT {
                options.push(opt);
            }
        }
    }
    if lightning.is_some() {
        for opt in coordinator::evaluate_available_rails(&lightning_target) {
            if opt.rail_id != rail_ids::CASHU_DIRECT
                && !options.iter().any(|existing| existing.rail_id == opt.rail_id)
            {
                options.push(opt);
            }
        }
    }
    let default_rail = coordinator::default_selected_rail(&options);
    let default_rail_for_reset = default_rail.clone();
    let mut selected_rail = use_signal(move || default_rail);

    // When the FIFO 402 queue promotes the next prompt directly (`Some(A) -> Some(B)`
    // without passing through `None`), reset per-prompt UI state cleanly.
    let prompt_key = (
        server.clone(),
        sha.clone(),
        operation.verb(),
        cursor.clone(),
    );
    let mut last_prompt_key = use_signal(|| prompt_key.clone());
    use_effect(use_reactive((&prompt_key,), move |(next_key,)| {
        if *last_prompt_key.peek() != next_key {
            last_prompt_key.set(next_key);
            selected_rail.set(default_rail_for_reset.clone());
            status.set(None);
            error.set(None);
            ambiguous_warning.set(None);
            paying.set(false);
            manual_preimage.set(String::new());
            preimage_error.set(None);
        }
    }));

    let active_rail = selected_rail
        .read()
        .clone()
        .or_else(|| options.first().map(|o| o.rail_id.clone()));

    let active_option = options
        .iter()
        .find(|o| Some(o.rail_id.as_str()) == active_rail.as_deref())
        .cloned();

    // Derive the displayed and approved fee exclusively from the active rail's
    // verified challenge.
    #[cfg(feature = "cashu")]
    let active_amount_sats = if active_rail.as_deref() == Some(rail_ids::CASHU_DIRECT) {
        cashu_amount_sats.unwrap_or(0)
    } else {
        lightning_amount_sats.or(cashu_amount_sats).unwrap_or(0)
    };
    #[cfg(not(feature = "cashu"))]
    let active_amount_sats = lightning_amount_sats.unwrap_or(0);

    let mut close = move || {
        dismiss_prompt();
        status.set(None);
        error.set(None);
        ambiguous_warning.set(None);
        manual_preimage.set(String::new());
        preimage_error.set(None);
    };

    let server_for_pay = server.clone();
    let sha_for_pay = sha.clone();
    let cursor_for_pay = cursor.clone();
    let target_for_pay = lightning_target.clone();
    #[cfg(feature = "cashu")]
    let cashu_for_pay = cashu.clone();
    let lightning_for_qr = lightning.clone();
    let server_for_preimage = server.clone();
    let sha_for_preimage = sha.clone();
    let cursor_for_preimage = cursor.clone();

    let handle_execute = {
        let active_rail = active_rail.clone();
        let active_mint = active_option.as_ref().and_then(|o| o.selected_mint.clone());
        move |_| {
            let Some(rail_id) = active_rail.clone() else {
                return;
            };
            if *paying.peek() || ambiguous_warning.peek().is_some() {
                return;
            }
            if crate::stores::privacy_lock::is_scope_locked_sync(
                crate::stores::privacy_lock::LockScope::Wallet,
            ) {
                error.set(Some(
                    "Wallet is locked. Unlock Privacy Lock to authorize payments.".to_string(),
                ));
                return;
            }
            paying.set(true);
            error.set(None);
            status.set(None);
            preimage_error.set(None);

            let server = server_for_pay.clone();
            let sha = sha_for_pay.clone();
            let cursor = cursor_for_pay.clone();
            let target = target_for_pay.clone();
            #[cfg(feature = "cashu")]
            let cashu_details = cashu_for_pay.clone();
            let selected_mint = active_mint.clone();

            spawn(async move {
                if crate::stores::privacy_lock::is_scope_locked_sync(
                    crate::stores::privacy_lock::LockScope::Wallet,
                ) {
                    error.set(Some(
                        "Wallet is locked. Unlock Privacy Lock to authorize payments.".to_string(),
                    ));
                    paying.set(false);
                    return;
                }
                // Direct Cashu BUD-07 X-Cashu proof path (preserves NUT-18 mint list + unit).
                #[cfg(feature = "cashu")]
                if rail_id == rail_ids::CASHU_DIRECT
                    && let Some(details) = cashu_details
                {
                    if details.amount != active_amount_sats {
                        error.set(Some("Cashu challenge amount mismatch; please re-select rail".to_string()));
                        paying.set(false);
                        return;
                    }
                    match blossom_payment::pay_with_cashu(&details).await {
                        Ok(proof) => {
                            submit_proof(&server, &sha, operation, cursor.as_deref(), proof);
                        }
                        Err(e) => error.set(Some(e)),
                    }
                    paying.set(false);
                    return;
                }

                // Refuse Lightning execution if no verified BOLT11 invoice exists.
                if target.bolt11.is_none() || target.amount_sats == 0 {
                    error.set(Some("No verified Lightning invoice is available for this rail".to_string()));
                    paying.set(false);
                    return;
                }

                // All Lightning-settled rails (NWC, Cashu->LN melt, WebLN) route via coordinator.
                match coordinator::pay_via_rail(&rail_id, &target, selected_mint.as_deref()).await {
                    CoordinatorPayOutcome::Paid {
                        proof_medium,
                        proof,
                        ..
                    } => {
                        if proof_medium == "lightning"
                            && proof.len() == 64
                            && proof.chars().all(|c| c.is_ascii_hexdigit())
                        {
                            submit_proof(
                                &server,
                                &sha,
                                operation,
                                cursor.as_deref(),
                                BlossomPaymentProof {
                                    method: "lightning".to_string(),
                                    proof,
                                },
                            );
                        } else if proof_medium == "cashu" {
                            submit_proof(
                                &server,
                                &sha,
                                operation,
                                cursor.as_deref(),
                                BlossomPaymentProof {
                                    method: "cashu".to_string(),
                                    proof,
                                },
                            );
                        } else {
                            // Some wallets settle BOLT11 without returning a preimage.
                            // Show a clear note and expose manual preimage entry below.
                            status.set(Some(
                                "Payment settled, but the wallet did not return a preimage. Paste your 64-character hex preimage below to complete the request."
                                    .to_string(),
                            ));
                        }
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        // NEVER auto-retry an ambiguous payment (prevents double-spend).
                        ambiguous_warning.set(Some(reason));
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        error.set(Some(reason));
                    }
                }
                paying.set(false);
            });
        }
    };

    #[cfg(feature = "cashu")]
    let has_any_supported_method = lightning.is_some() || cashu.is_some();
    #[cfg(not(feature = "cashu"))]
    let has_any_supported_method = lightning.is_some();
    let short_sha = nostrblue_protocol::format::truncate_mid(&sha, 8, 6, "…");

    rsx! {
        Modal {
            open: modal_shown,
            size: ModalSize::Md,
            class: "rounded-2xl p-5 space-y-4".to_string(),
            on_close: move |_| {
                close();
            },
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5",
                    div { class: "w-9 h-9 rounded-xl bg-amber-500/12 border border-amber-500/25 flex items-center justify-center text-amber-600 dark:text-amber-400 shrink-0",
                        WalletIcon { class: "w-4 h-4".to_string() }
                    }
                    div {
                        DialogTitle { class: "text-base font-semibold text-foreground",
                            "Payment required to {op_verb}"
                        }
                        p { class: "text-xs text-muted-foreground font-mono truncate",
                            "{server} · {short_sha}"
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close payment prompt",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| close(),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            if active_amount_sats > 0 {
                div { class: "flex items-baseline justify-between px-3.5 py-2.5 rounded-xl bg-muted/40 border border-border",
                    span { class: "text-xs font-medium text-muted-foreground", "Server fee" }
                    span { class: "text-xl font-bold text-foreground", "{active_amount_sats} sats" }
                }
            }

            if let Some((ln_sats, cashu_sats)) = amount_mismatch {
                div { class: "p-3 rounded-xl bg-amber-500/12 border border-amber-500/30 text-amber-800 dark:text-amber-200 text-xs flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "This server quoted different amounts per rail ({ln_sats} sats via Lightning vs {cashu_sats} sats via Cashu). Verify the active rail's fee above before paying."
                    }
                }
            }

            if let Some(reason) = prompt.reason.as_deref() {
                p { class: "text-xs text-muted-foreground leading-relaxed", "{reason}" }
            }

            if !has_any_supported_method {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "This server requested a payment method that could not be parsed or is unavailable in this build." }
                }
            } else {
                WalletRailPicker {
                    options: options.clone(),
                    selected_rail: active_rail.clone(),
                    asset: Some(PaymentAsset::BtcSats),
                    on_select: move |id: String| {
                        selected_rail.set(Some(id));
                        error.set(None);
                        preimage_error.set(None);
                    },
                    compact: true,
                }

                // External QR / Copy BOLT11 panel when External QR rail is selected
                if active_rail.as_deref() == Some(rail_ids::EXTERNAL_QR) {
                    if let Some(ref details) = lightning_for_qr {
                        {
                            let inv_qr = details.invoice.clone();
                            let inv_copy = details.invoice.clone();
                            #[cfg(feature = "external_payment_uris")]
                            let open_wallet_btn = {
                                let inv_open = details.invoice.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs font-semibold rounded-xl border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let inv = inv_open.clone();
                                            spawn(async move {
                                                let _ = crate::platform::lightning::open_lightning_invoice(&inv).await;
                                            });
                                        },
                                        "Open Wallet App"
                                    }
                                }
                            };
                            #[cfg(not(feature = "external_payment_uris"))]
                            let open_wallet_btn = rsx! {};

                            rsx! {
                                div { class: "space-y-3 pt-1",
                                    div { class: "flex justify-center bg-white rounded-xl p-2.5 border border-border",
                                        QrCodeSvg {
                                            value: inv_qr.trim().to_uppercase(),
                                            label: "BOLT11 Lightning invoice QR code".to_string(),
                                            class: "w-[180px] h-[180px]".to_string(),
                                        }
                                    }
                                    div { class: "flex flex-wrap justify-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |_| {
                                                let inv = inv_copy.clone();
                                                spawn(async move {
                                                    match crate::platform::clipboard::copy_to_clipboard(&inv).await {
                                                        Ok(()) => status.set(Some("Invoice copied to clipboard".to_string())),
                                                        Err(e) => error.set(Some(format!("Copy failed: {e}"))),
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Copy BOLT11 Invoice"
                                        }
                                        {open_wallet_btn}
                                    }
                                }
                            }
                        }
                    }
                }

                // Manual preimage submission path: shown on the External QR rail,
                // or whenever a Lightning wallet settled / left an ambiguous outcome
                // without returning the preimage automatically.
                if let Some(ref details) = lightning_for_qr {
                    if active_rail.as_deref() == Some(rail_ids::EXTERNAL_QR)
                        || ambiguous_warning.read().is_some()
                        || status
                            .read()
                            .as_deref()
                            .is_some_and(|s| s.contains("preimage"))
                    {
                        {
                            let inv_for_verify = details.invoice.clone();
                            let srv_submit = server_for_preimage.clone();
                            let sha_submit = sha_for_preimage.clone();
                            let cursor_submit = cursor_for_preimage.clone();
                            rsx! {
                                div { class: "space-y-2 pt-2 border-t border-border/70",
                                    label {
                                        class: "block text-xs font-medium text-foreground",
                                        "Paid externally? Paste payment preimage (64-char hex)"
                                    }
                                    div { class: "flex gap-2",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 min-w-0 px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                            placeholder: "64-character hex preimage…",
                                            value: "{manual_preimage}",
                                            oninput: move |evt| {
                                                manual_preimage.set(evt.value());
                                                preimage_error.set(None);
                                            },
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: manual_preimage.read().trim().is_empty(),
                                            class: "px-3.5 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition shrink-0 cursor-pointer",
                                            onclick: move |_| {
                                                let raw = manual_preimage.read().clone();
                                                match verify_preimage_for_invoice(&raw, &inv_for_verify) {
                                                    Ok(valid_hex) => {
                                                        preimage_error.set(None);
                                                        submit_proof(
                                                            &srv_submit,
                                                            &sha_submit,
                                                            operation,
                                                            cursor_submit.as_deref(),
                                                            BlossomPaymentProof {
                                                                method: "lightning".to_string(),
                                                                proof: valid_hex,
                                                            },
                                                        );
                                                    }
                                                    Err(msg) => {
                                                        preimage_error.set(Some(msg));
                                                    }
                                                }
                                            },
                                            "Submit Preimage"
                                        }
                                    }
                                    if let Some(perr) = preimage_error.read().as_ref() {
                                        div { class: "p-2 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                            span { "{perr}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(warn) = ambiguous_warning.read().as_ref() {
                    div { class: "p-3 rounded-xl bg-amber-500/12 border border-amber-500/30 text-amber-800 dark:text-amber-200 text-xs space-y-1",
                        p { class: "font-semibold flex items-center gap-1.5",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Payment status ambiguous — not auto-retrying"
                        }
                        p { "{warn}" }
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
                if let Some(s) = status.read().as_ref() {
                    div { class: "p-2.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{s}" }
                    }
                }
            }

            div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/70",
                button {
                    r#type: "button",
                    class: "px-3.5 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent text-foreground transition cursor-pointer",
                    onclick: move |_| close(),
                    "Cancel"
                }
                if has_any_supported_method
                    && active_rail.as_deref() != Some(rail_ids::EXTERNAL_QR)
                    && active_option.as_ref().is_some_and(|o| o.readiness.is_ready())
                    && ambiguous_warning.read().is_none()
                {
                    button {
                        r#type: "button",
                        disabled: *paying.read(),
                        class: "px-4 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                        onclick: handle_execute,
                        if *paying.read() {
                            "Paying…"
                        } else if active_amount_sats > 0 {
                            "Pay {active_amount_sats} sats & {op_verb}"
                        } else {
                            "Pay & {op_verb}"
                        }
                    }
                }
            }
        }
    }
}

/// Validate a user-supplied 64-character hex Lightning preimage locally
/// against the BOLT11 invoice's `payment_hash` (`SHA256(preimage) == payment_hash`).
/// Returns the normalized lowercase 64-character hex preimage on success.
fn verify_preimage_for_invoice(preimage_input: &str, bolt11: &str) -> Result<String, String> {
    let trimmed = preimage_input.trim();
    if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(
            "Preimage must be a 64-character hexadecimal string (32 bytes).".to_string(),
        );
    }
    let preimage_bytes = hex::decode(trimmed)
        .map_err(|_| "Preimage contains invalid hexadecimal characters.".to_string())?;
    let invoice: lightning_invoice::Bolt11Invoice = bolt11
        .trim()
        .parse()
        .map_err(|e| format!("Failed to parse Lightning invoice: {e}"))?;
    use sha2::{Digest, Sha256};
    let computed_hash = Sha256::digest(&preimage_bytes);
    let expected_hash: &[u8] = invoice.payment_hash().as_ref();
    if computed_hash.as_slice() != expected_hash {
        return Err(
            "Preimage does not match this invoice's payment hash. Double-check the preimage from your wallet."
                .to_string(),
        );
    }
    Ok(trimmed.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::verify_preimage_for_invoice;

    fn signed_invoice_for_preimage(preimage: &[u8; 32]) -> String {
        use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
        use bitcoin::secp256k1::{ecdsa::RecoverableSignature, Message, Secp256k1, SecretKey};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x55; 32]).unwrap();
        let now = crate::platform::timestamp::now_secs();
        InvoiceBuilder::new(Currency::Bitcoin)
            .amount_milli_satoshis(10_000)
            .description("blossom external qr test".to_string())
            .payment_hash(Sha256::hash(preimage))
            .payment_secret(PaymentSecret([0x66; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(now))
            .expiry_time(std::time::Duration::from_secs(3600))
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    #[test]
    fn verify_preimage_accepts_matching_hex_and_normalizes_case() {
        let preimage = [0xABu8; 32];
        let bolt11 = signed_invoice_for_preimage(&preimage);
        let upper = hex::encode_upper(preimage);
        let verified = verify_preimage_for_invoice(&format!("  {upper}  "), &bolt11)
            .expect("matching preimage must succeed");
        assert_eq!(verified, hex::encode(preimage));
    }

    #[test]
    fn verify_preimage_rejects_malformed_or_mismatched_preimage() {
        let preimage = [0x12u8; 32];
        let bolt11 = signed_invoice_for_preimage(&preimage);
        assert!(verify_preimage_for_invoice("abcd", &bolt11).is_err());
        assert!(verify_preimage_for_invoice(&"z".repeat(64), &bolt11).is_err());
        let wrong = hex::encode([0x34u8; 32]);
        let err = verify_preimage_for_invoice(&wrong, &bolt11).unwrap_err();
        assert!(err.contains("does not match"), "unexpected error: {err}");
    }
}
