//! Conditionally mounted HTLC Swap Invoice generator & secret-free invoice manager modal.
//!
//! Security invariants:
//! - Mounted conditionally (`if *open.read() { HtlcInvoiceModal { ... } }`).
//! - The one-time `preimage_hex` returned by `CreateHtlcInvoice` is held strictly inside
//!   `Signal<Option<Zeroizing<String>>>`, hidden behind an explicit reveal toggle, copied
//!   via `platform::clipboard::copy_to_clipboard` (never `CopyButton`), and scrubbed via
//!   panic-free `try_write()` in BOTH `on_close` and `use_drop`.

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::{
    HtlcHashAlgorithm, LOCK_TAG_HTLC_SHA256, MAX_MEMO_LEN,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::{
    federation_display_name, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, KeyIcon, LockIcon, TrashIcon,
};
use crate::stores::scruple::{self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::utils::format::format_relative_time_or;

#[derive(Clone, Debug)]
struct CreatedInvoicePublic {
    htlc_digest_hex: String,
    receiver_pk_hex: String,
    hash_alg: HtlcHashAlgorithm,
    amount_grains: u64,
    memo: String,
}

#[component]
pub fn HtlcInvoiceModal(on_close: EventHandler<()>) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_xsl = unit == ScrupleDisplayUnit::Xsl;
    let feds = store.federations().read().clone();
    let saved_invoices = store.htlc_invoices().read().clone();

    let mut selected_fed = use_signal(String::new);
    let mut hash_alg = use_signal(|| HtlcHashAlgorithm::Blake3);
    let mut amount_input = use_signal(String::new);
    let mut memo_input = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    let mut created_public = use_signal(|| Option::<CreatedInvoicePublic>::None);
    let mut created_preimage = use_signal(|| Option::<Zeroizing<String>>::None);
    let mut preimage_revealed = use_signal(|| false);
    let mut preimage_copied = use_signal(|| false);
    let mut confirm_delete_digest = use_signal(|| Option::<String>::None);
    let mut delete_busy_digest = use_signal(|| Option::<String>::None);

    use_drop(move || {
        if let Ok(mut g) = created_preimage.try_write() {
            if let Some(ref mut s) = *g {
                s.zeroize();
            }
            *g = None;
        }
    });

    let mut close_and_scrub = move || {
        if *busy.peek() {
            return;
        }
        if let Ok(mut g) = created_preimage.try_write() {
            if let Some(ref mut s) = *g {
                s.zeroize();
            }
            *g = None;
        }
        on_close.call(());
    };

    let active_fed = {
        let sel = selected_fed.read().clone();
        if !sel.is_empty() {
            feds.iter().find(|f| f.federation_id == sel).cloned()
        } else {
            feds.first().cloned()
        }
    };
    let supports_sha256 = active_fed
        .as_ref()
        .is_none_or(|f| f.supported_lock_tags.contains(&LOCK_TAG_HTLC_SHA256));

    let memo_bytes = memo_input.read().len();
    let memo_too_long = memo_bytes > MAX_MEMO_LEN;

    rsx! {
        Modal {
            open: true,
            title: Some("HTLC Atomic Swap Invoices".to_string()),
            size: ModalSize::Lg,
            anchor: ModalAnchor::Top,
            dismissible: !*busy.read(),
            on_close: move |_| close_and_scrub(),
            ModalBody {
                div { class: "space-y-5 text-xs",
                    // Newly generated invoice + one-time preimage reveal card
                    if let Some(ref inv) = *created_public.read() {
                        div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/[0.08] p-4 space-y-3",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                div { class: "inline-flex items-center gap-1.5 font-semibold text-emerald-800 dark:text-emerald-200",
                                    CheckCircleIcon { class: "w-4 h-4".to_string() }
                                    "HTLC Invoice Created ({inv.hash_alg.short_label()})"
                                }
                                if inv.amount_grains > 0 {
                                    span { class: "font-mono font-bold text-foreground tabular-nums",
                                        "{format_scruple_unit(inv.amount_grains, unit)}"
                                    }
                                } else {
                                    span { class: "text-[11px] text-muted-foreground", "Open Amount" }
                                }
                            }

                            div { class: "space-y-2",
                                div { class: "rounded-lg border border-border bg-background/80 p-2.5 space-y-1",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-[11px] font-medium text-muted-foreground",
                                            "Shareable Payment Hash Digest ({inv.hash_alg.short_label()})"
                                        }
                                        CopyButton {
                                            value: inv.htlc_digest_hex.clone(),
                                            label: Some("Copy Digest".to_string()),
                                            icon: true,
                                        }
                                    }
                                    p { class: "font-mono text-[11px] break-all select-all text-foreground",
                                        "{inv.htlc_digest_hex}"
                                    }
                                }

                                div { class: "rounded-lg border border-border bg-background/80 p-2.5 space-y-1",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-[11px] font-medium text-muted-foreground",
                                            "Your Receiver SQIsign Public Key"
                                        }
                                        CopyButton {
                                            value: inv.receiver_pk_hex.clone(),
                                            label: Some("Copy Pubkey".to_string()),
                                            icon: true,
                                        }
                                    }
                                    p { class: "font-mono text-[11px] break-all select-all text-foreground",
                                        "{inv.receiver_pk_hex}"
                                    }
                                }

                                if !inv.memo.trim().is_empty() {
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Memo: {inv.memo}"
                                    }
                                }
                            }

                            // One-time preimage secret reveal (NEVER passed to CopyButton!)
                            if created_preimage.read().is_some() {
                                div { class: "rounded-lg border border-amber-500/45 bg-amber-500/10 p-3 space-y-2",
                                    div { class: "flex items-start gap-2 text-amber-950 dark:text-amber-100",
                                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-0.5",
                                            p { class: "font-semibold",
                                                "Secret Preimage (Saved Encrypted in Vault · One-Time Display)"
                                            }
                                            p { class: "text-[11px] opacity-90",
                                                "Keep this preimage private! Revealing it settles the HTLC. Your wallet automatically unlocks incoming notes matching this digest."
                                            }
                                        }
                                    }

                                    if *preimage_revealed.read() {
                                        if let Some(ref pre) = *created_preimage.read() {
                                            div { class: "p-2 rounded-lg border border-border bg-background font-mono text-[11px] break-all select-all text-foreground",
                                                "{pre.as_str()}"
                                            }
                                        }
                                    }

                                    div { class: "flex flex-wrap items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg border border-amber-500/40 bg-background hover:bg-accent text-foreground text-[11px] font-medium cursor-pointer",
                                            onclick: move |_| {
                                                let next = !*preimage_revealed.peek();
                                                preimage_revealed.set(next);
                                            },
                                            if *preimage_revealed.read() { "Hide Preimage" } else { "Reveal Preimage" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: if *preimage_copied.read() {
                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-emerald-600 text-white text-[11px] font-semibold cursor-pointer"
                                            } else {
                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let maybe_pre = created_preimage
                                                    .peek()
                                                    .as_ref()
                                                    .map(|z| Zeroizing::new(z.as_str().to_string()));
                                                if let Some(secret) = maybe_pre {
                                                    spawn(async move {
                                                        if crate::platform::clipboard::copy_to_clipboard(
                                                            secret.as_str(),
                                                        )
                                                        .await
                                                        .is_ok()
                                                        {
                                                            preimage_copied.set(true);
                                                        }
                                                    });
                                                }
                                            },
                                            KeyIcon { class: "w-3 h-3".to_string() }
                                            if *preimage_copied.read() { "Copied Preimage" } else { "Copy Preimage" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1.5 rounded-lg text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                if let Ok(mut g) = created_preimage.try_write() {
                                                    if let Some(ref mut s) = *g {
                                                        s.zeroize();
                                                    }
                                                    *g = None;
                                                }
                                                preimage_revealed.set(false);
                                                preimage_copied.set(false);
                                            },
                                            "Scrub from Screen"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Generator form
                    div { class: "rounded-xl border border-border bg-muted/20 p-4 space-y-3",
                        div { class: "flex items-center gap-1.5 font-semibold text-foreground",
                            LockIcon { class: "w-3.5 h-3.5 text-teal-500".to_string() }
                            "Generate New HTLC Swap Invoice"
                        }

                        if feds.len() > 1 {
                            div { class: "space-y-1",
                                label { class: "font-medium text-foreground block", "Target Mint (optional)" }
                                select {
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                    value: "{selected_fed.read()}",
                                    onchange: move |evt| selected_fed.set(evt.value()),
                                    option { value: "", "Any Joined Mint" }
                                    for f in feds.iter() {
                                        option {
                                            key: "{f.federation_id}",
                                            value: "{f.federation_id}",
                                            "{federation_display_name(f)}"
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                            button {
                                r#type: "button",
                                class: if *hash_alg.read() == HtlcHashAlgorithm::Blake3 {
                                    "px-3 py-2 rounded-xl border border-teal-500/50 bg-teal-500/12 text-teal-800 dark:text-teal-200 font-semibold text-left cursor-pointer"
                                } else {
                                    "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium text-left cursor-pointer"
                                },
                                onclick: move |_| hash_alg.set(HtlcHashAlgorithm::Blake3),
                                div { "BLAKE3 (0x02)" }
                                div { class: "text-[10px] text-muted-foreground font-normal",
                                    "Native SIP-0002 HTLC"
                                }
                            }
                            button {
                                r#type: "button",
                                class: if *hash_alg.read() == HtlcHashAlgorithm::Sha256 {
                                    "px-3 py-2 rounded-xl border border-teal-500/50 bg-teal-500/12 text-teal-800 dark:text-teal-200 font-semibold text-left cursor-pointer"
                                } else {
                                    "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium text-left cursor-pointer"
                                },
                                onclick: move |_| hash_alg.set(HtlcHashAlgorithm::Sha256),
                                div { "SHA-256 (0x03)" }
                                div { class: "text-[10px] text-muted-foreground font-normal",
                                    if supports_sha256 {
                                        "Cross-chain / Lightning swap"
                                    } else {
                                        "Selected mint has not advertised 0x03 yet"
                                    }
                                }
                            }
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                            div { class: "space-y-1",
                                label { class: "font-medium text-foreground block",
                                    if in_xsl { "Expected Amount XSL (optional)" } else { "Expected grains (optional)" }
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                    placeholder: "0 = open amount",
                                    value: "{amount_input.read()}",
                                    oninput: move |evt| {
                                        amount_input.set(evt.value());
                                        error.set(None);
                                    },
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "font-medium text-foreground block",
                                    "Memo ({memo_bytes}/{MAX_MEMO_LEN} B)"
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                    placeholder: "Swap partner / order ID…",
                                    value: "{memo_input.read()}",
                                    oninput: move |evt| {
                                        memo_input.set(evt.value());
                                        error.set(None);
                                    },
                                }
                            }
                        }

                        if let Some(ref err) = *error.read() {
                            p { class: "text-destructive break-words", "{err}" }
                        }

                        button {
                            r#type: "button",
                            disabled: *busy.read() || memo_too_long,
                            class: "w-full py-2.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let raw_amt = amount_input.peek().trim().to_string();
                                let grains = if raw_amt.is_empty() || raw_amt == "0" {
                                    0u64
                                } else {
                                    match parse_scruple_input_to_grains(&raw_amt, in_xsl) {
                                        Ok(g) => g,
                                        Err(e) => {
                                            error.set(Some(e));
                                            return;
                                        }
                                    }
                                };
                                let fed = selected_fed.peek().clone();
                                let alg = *hash_alg.peek();
                                let memo = memo_input.peek().clone();
                                busy.set(true);
                                error.set(None);
                                spawn(async move {
                                    let fed_opt = (!fed.is_empty()).then_some(fed.as_str());
                                    match scruple::create_htlc_invoice(fed_opt, grains, alg, &memo).await {
                                        Ok(inv) => {
                                            if let Ok(mut g) = created_preimage.try_write() {
                                                if let Some(ref mut prev) = *g {
                                                    prev.zeroize();
                                                }
                                                *g = Some(Zeroizing::new(inv.preimage_hex));
                                            }
                                            created_public.set(Some(CreatedInvoicePublic {
                                                htlc_digest_hex: inv.htlc_digest_hex,
                                                receiver_pk_hex: inv.receiver_pk_hex,
                                                hash_alg: inv.hash_alg,
                                                amount_grains: inv.amount_grains,
                                                memo: inv.memo,
                                            }));
                                            preimage_revealed.set(false);
                                            preimage_copied.set(false);
                                            amount_input.set(String::new());
                                            memo_input.set(String::new());
                                        }
                                        Err(e) => error.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            if *busy.read() { "Generating Preimage & Saving…" } else { "Generate HTLC Invoice" }
                        }
                    }

                    // Saved HTLC Invoices (secret-free summaries; preimages remain encrypted in vault)
                    div { class: "space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            h3 { class: "font-semibold text-foreground",
                                "Saved HTLC Invoices ({saved_invoices.len()})"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Preimages stay encrypted inside your vault"
                            }
                        }
                        if saved_invoices.is_empty() {
                            p { class: "text-muted-foreground py-3 text-center rounded-xl border border-border/60 bg-muted/15",
                                "No HTLC invoices stored in this compartment yet."
                            }
                        } else {
                            div { class: "divide-y divide-border/60 rounded-xl border border-border overflow-hidden",
                                for item in saved_invoices.iter() {
                                    {
                                        let digest = item.htlc_digest_hex.clone();
                                        let digest_copy = digest.clone();
                                        let digest_arm = digest.clone();
                                        let digest_del = digest.clone();
                                        let is_armed = confirm_delete_digest.read().as_deref()
                                            == Some(digest.as_str());
                                        let is_deleting = delete_busy_digest.read().as_deref()
                                            == Some(digest.as_str());
                                        rsx! {
                                            div {
                                                key: "{digest}",
                                                class: "p-3 bg-card flex flex-wrap items-center justify-between gap-2",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        span { class: "px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-semibold",
                                                            "{item.hash_alg.short_label()}"
                                                        }
                                                        span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                            if item.amount_grains > 0 {
                                                                "{format_scruple_unit(item.amount_grains, unit)}"
                                                            } else {
                                                                "Open amount"
                                                            }
                                                        }
                                                        if item.claimed {
                                                            span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                                "Claimed"
                                                            }
                                                        }
                                                        span { class: "text-[10px] text-muted-foreground tabular-nums",
                                                            "{format_relative_time_or(item.created_at, \"just now\")}"
                                                        }
                                                    }
                                                    p { class: "font-mono text-[11px] text-muted-foreground",
                                                        "Digest: {truncate_mid(&digest, 14, 10)}"
                                                    }
                                                    if !item.memo.trim().is_empty() {
                                                        p { class: "text-[11px] text-muted-foreground truncate",
                                                            "{item.memo}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    CopyButton {
                                                        value: digest_copy,
                                                        label: Some("Copy Hash".to_string()),
                                                        icon: true,
                                                    }
                                                    if is_armed {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_deleting,
                                                            class: "px-2.5 py-1 rounded-lg bg-destructive text-destructive-foreground text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let d = digest_del.clone();
                                                                delete_busy_digest.set(Some(d.clone()));
                                                                spawn(async move {
                                                                    let _ = scruple::delete_htlc_invoice(&d).await;
                                                                    delete_busy_digest.set(None);
                                                                    confirm_delete_digest.set(None);
                                                                });
                                                            },
                                                            if is_deleting { "Deleting…" } else { "Confirm Delete" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-1 rounded-lg text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                            onclick: move |_| confirm_delete_digest.set(None),
                                                            "Cancel"
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            title: "Delete stored HTLC invoice and preimage",
                                                            class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-destructive/35 text-destructive hover:bg-destructive/10 text-[11px] font-medium cursor-pointer",
                                                            onclick: move |_| confirm_delete_digest.set(Some(digest_arm.clone())),
                                                            TrashIcon { class: "w-3 h-3".to_string() }
                                                            "Delete"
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
            ModalFooter {
                button {
                    r#type: "button",
                    disabled: *busy.read(),
                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                    onclick: move |_| close_and_scrub(),
                    "Close"
                }
            }
        }
    }
}
