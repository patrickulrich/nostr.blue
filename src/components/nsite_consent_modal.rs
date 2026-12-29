//! Global capability consent modal for sandboxed NIP-5A/5D sites & napplets.
//!
//! Mounted once at the app shell (`src/routes/layout.rs`) alongside
//! `BlossomPaymentModal` so any active in-app nsite or game requesting
//! `window.napplet` / `window.nostr` permissions prompts the user cleanly.

use dioxus::prelude::*;

use crate::components::icons::{AlertTriangleIcon, ShieldIcon, ZapIcon};
use crate::components::modal::{Modal, ModalBody, ModalFooter, ModalSize};
use crate::services::nsite::broker::{
    respond_to_consent, ConsentDecision, PENDING_NSITE_CONSENT,
};

#[component]
pub fn NsiteConsentModal() -> Element {
    let pending = PENDING_NSITE_CONSENT.read().clone();
    let pending_id = pending.as_ref().map(|r| r.request_id.clone());
    let mut show_raw = use_signal(|| false);
    use_effect(use_reactive(&pending_id, move |_| {
        if *show_raw.peek() {
            show_raw.set(false);
        }
    }));

    let Some(req) = pending else {
        return rsx! {};
    };

    let req_id_close = req.request_id.clone();
    let req_id_deny = req.request_id.clone();
    let req_id_once = req.request_id.clone();
    let req_id_site = req.request_id.clone();

    let title = if req.is_payment {
        "Confirm App Payment".to_string()
    } else if req.is_high_risk {
        "Sensitive Capability Request".to_string()
    } else {
        "App Permission Request".to_string()
    };

    let can_remember = !req.is_high_risk && !req.is_payment;

    rsx! {
        Modal {
            open: true,
            title: Some(title),
            size: Some(ModalSize::Md),
            class: Some("rounded-2xl".to_string()),
            on_close: move |_| {
                respond_to_consent(&req_id_close, ConsentDecision::Deny);
            },
            ModalBody {
                div { class: "space-y-4",
                    // App identity badge
                    div { class: "flex items-center gap-3 p-3 rounded-xl bg-muted/50 border border-border",
                        div {
                            class: if req.is_payment {
                                "w-10 h-10 rounded-xl bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0"
                            } else if req.is_high_risk {
                                "w-10 h-10 rounded-xl bg-destructive/15 text-destructive flex items-center justify-center shrink-0"
                            } else {
                                "w-10 h-10 rounded-xl bg-primary/12 text-primary flex items-center justify-center shrink-0"
                            },
                            if req.is_payment {
                                ZapIcon { class: "w-5 h-5".to_string() }
                            } else if req.is_high_risk {
                                AlertTriangleIcon { class: "w-5 h-5".to_string() }
                            } else {
                                ShieldIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        div { class: "min-w-0 flex-1",
                            div { class: "text-sm font-semibold text-foreground truncate",
                                "{req.site_title}"
                            }
                            div { class: "flex items-center gap-1.5 mt-0.5 text-[11px] text-muted-foreground font-mono",
                                span { class: "truncate", "{req.site_key}" }
                                span { "·" }
                                span { class: "px-1.5 py-0.5 rounded bg-background border border-border text-foreground font-semibold",
                                    "{req.method}"
                                }
                                if let Some(kind) = req.event_kind {
                                    span { class: "px-1.5 py-0.5 rounded bg-background border border-border",
                                        "kind {kind}"
                                    }
                                }
                            }
                        }
                    }

                    // Human summary
                    div { class: "space-y-1.5",
                        p { class: "text-sm font-medium text-foreground",
                            "{req.summary}"
                        }
                        if req.is_payment {
                            div { class: "p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-200 space-y-1",
                                if let Some(sats) = req.payment_amount_sats {
                                    div { class: "text-base font-bold text-foreground flex items-center gap-1.5",
                                        ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                        span { "{sats} sats" }
                                    }
                                }
                                p {
                                    "Payments from sandboxed apps always require per-transaction approval and use your configured wallet rail."
                                }
                            }
                        } else if req.is_high_risk {
                            div { class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-xs text-destructive space-y-1",
                                if req.method == "nip44.decrypt" {
                                    p { class: "font-semibold", "Sensitive decryption request" }
                                    p {
                                        "This app is requesting to decrypt a private NIP-44 message using your account keys. Decryption can never be auto-approved — allow only if you trust this app with the message."
                                    }
                                } else {
                                    p { class: "font-semibold", "High-risk Nostr event kind" }
                                    p {
                                        "This event can modify core account state (profile, follows, relays, Blossom servers, auth/payment tokens, or encrypted wallet/settings data). It can never be auto-approved — inspect carefully before allowing."
                                    }
                                }
                            }
                        }
                    }

                    // Optional payload / invoice preview
                    if let Some(ref preview) = req.preview_json {
                        div { class: "space-y-1.5",
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_raw.peek();
                                    show_raw.set(next);
                                },
                                if *show_raw.read() {
                                    "Hide raw payload"
                                } else if req.is_payment {
                                    "Inspect BOLT11 invoice"
                                } else {
                                    "Inspect unsigned event JSON"
                                }
                            }
                            if *show_raw.read() {
                                pre { class: "p-3 rounded-xl bg-muted/70 border border-border text-[11px] font-mono text-foreground overflow-x-auto max-h-48 whitespace-pre-wrap break-all",
                                    "{preview}"
                                }
                            }
                        }
                    }
                }
            }
            ModalFooter {
                div { class: "flex flex-wrap items-center justify-end gap-2 w-full",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            respond_to_consent(&req_id_deny, ConsentDecision::Deny);
                        },
                        "Deny"
                    }
                    button {
                        r#type: "button",
                        class: if can_remember {
                            "px-3.5 py-2 rounded-xl border border-primary/40 bg-primary/10 hover:bg-primary/20 text-xs font-semibold text-primary transition cursor-pointer"
                        } else {
                            "px-4 py-2 rounded-xl bg-primary hover:bg-primary/90 text-xs font-semibold text-primary-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            respond_to_consent(&req_id_once, ConsentDecision::AllowOnce);
                        },
                        if req.is_payment { "Confirm & Pay" } else { "Allow Once" }
                    }
                    if can_remember {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl bg-primary hover:bg-primary/90 text-xs font-semibold text-primary-foreground transition cursor-pointer",
                            onclick: move |_| {
                                respond_to_consent(&req_id_site, ConsentDecision::AllowForSite);
                            },
                            "Allow for Site"
                        }
                    }
                }
            }
        }
    }
}
