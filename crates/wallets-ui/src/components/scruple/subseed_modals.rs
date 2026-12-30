//! Conditionally mounted SIP-0003 Sub-Seed Export & Import modals.
//!
//! Security invariants:
//! - Callers MUST mount these modals conditionally (`if *show.read() { ... }`) so secret
//!   signals never sit dormant in memory while closed.
//! - Secret `xslsubA...` strings are held exclusively in `Signal<Zeroizing<String>>`,
//!   copied via `platform::clipboard::copy_to_clipboard` (never `CopyButton`), and scrubbed
//!   via panic-free `try_write()` in BOTH `on_close` and `use_drop`.
//! - `SubSeedImportModal` never silently trims leading/trailing whitespace (SIP-0003 §3.4);
//!   it offers an explicit "Strip Whitespace" action if needed.

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::{
    inspect_sub_seed_token_offline, SUBSEED_TOKEN_LEN, SUBSEED_TOKEN_PREFIX,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use crate::components::icons::{
    AlertTriangleIcon, CameraIcon, CheckCircleIcon, DownloadIcon, KeyIcon, ShieldIcon,
};
use crate::components::qr_scanner::QrLiveScanner;
use crate::components::QrCodeSvg;
use crate::stores::scruple;

/// Conditionally mounted 2-step reveal-confirmed SIP-0003 `xslsubA...` export modal.
#[component]
pub fn SubSeedExportModal(
    index: u32,
    label: String,
    initial_token: Zeroizing<String>,
    on_close: EventHandler<()>,
) -> Element {
    let mut token = use_signal(|| initial_token);
    let mut ack_risk = use_signal(|| false);
    let mut revealed = use_signal(|| false);
    let mut copied = use_signal(|| false);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);

    use_drop(move || {
        if let Ok(mut g) = token.try_write() {
            g.zeroize();
        }
    });

    let inspect_fp = inspect_sub_seed_token_offline(token.read().as_str())
        .ok()
        .map(|i| i.fingerprint_hex);

    let mut close_and_scrub = move || {
        if let Ok(mut g) = token.try_write() {
            g.zeroize();
        }
        on_close.call(());
    };

    rsx! {
        Modal {
            open: true,
            title: Some(format!("Export SIP-0003 Sub-Seed · Slot #{index}")),
            size: ModalSize::Md,
            anchor: ModalAnchor::Top,
            on_close: move |_| close_and_scrub(),
            ModalBody {
                div { class: "space-y-4 text-xs",
                    div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3.5 flex items-start gap-2.5 text-amber-950 dark:text-amber-100",
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-1",
                            p { class: "font-semibold",
                                "Full Spending Authority for \"{label}\" (Slot #{index})"
                            }
                            p { class: "text-[11px] leading-relaxed opacity-90",
                                "Anyone holding this 105-character xslsubA… token can spend all eCash and L1 funds inside Slot #{index}. It cannot derive your 24-word Root Wallet or any sibling slot."
                            }
                        }
                    }

                    if let Some(ref fp) = inspect_fp {
                        div { class: "flex items-center justify-between px-3 py-2 rounded-xl border border-border bg-muted/30 font-mono text-[11px]",
                            span { class: "text-muted-foreground", "Compartment Fingerprint" }
                            span { class: "font-semibold text-foreground", "{fp}" }
                        }
                    }

                    if !*revealed.read() {
                        div { class: "space-y-3 rounded-xl border border-border bg-muted/20 p-4",
                            label { class: "flex items-start gap-2.5 text-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    class: "mt-0.5 rounded border-border",
                                    checked: *ack_risk.read(),
                                    onchange: move |evt| ack_risk.set(evt.checked()),
                                }
                                span { class: "leading-relaxed",
                                    "I confirm no untrusted screens, cameras, or screen-sharing sessions are watching, and I understand this token grants spending control over Slot #{index}."
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: !*ack_risk.read(),
                                class: "w-full inline-flex items-center justify-center gap-1.5 py-2.5 rounded-xl bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| revealed.set(true),
                                KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                "Reveal Sub-Seed Token & QR"
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            div { class: "flex justify-center",
                                div { class: "p-3 rounded-2xl bg-white border border-border shadow-xs",
                                    QrCodeSvg {
                                        value: token.read().as_str().to_string(),
                                        label: Some(format!("SIP-0003 Sub-Seed Slot #{index} QR")),
                                        class: Some("w-52 h-52".to_string()),
                                    }
                                }
                            }

                            div { class: "p-3 rounded-xl border border-border bg-muted/35 font-mono text-[11px] break-all select-all text-foreground",
                                "{token.read().as_str()}"
                            }

                            div { class: "flex flex-wrap items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: if *copied.read() {
                                        "flex-1 inline-flex items-center justify-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 text-white font-semibold transition cursor-pointer"
                                    } else {
                                        "flex-1 inline-flex items-center justify-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let secret = Zeroizing::new(token.peek().as_str().to_string());
                                        feedback.set(None);
                                        spawn(async move {
                                            match crate::platform::clipboard::copy_to_clipboard(
                                                secret.as_str(),
                                            )
                                            .await
                                            {
                                                Ok(()) => {
                                                    copied.set(true);
                                                    feedback.set(Some(Ok(
                                                        "Copied xslsubA… token to clipboard. Clear your clipboard after pasting.".to_string(),
                                                    )));
                                                }
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                        });
                                    },
                                    if *copied.read() {
                                        CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Copied Token"
                                    } else {
                                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Copy xslsubA… Token"
                                    }
                                }

                                if !cfg!(feature = "mobile_platform") {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center justify-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-semibold transition cursor-pointer",
                                        onclick: move |_| {
                                            let secret = Zeroizing::new(token.peek().as_str().to_string());
                                            let fname = format!("scruple-subseed-slot-{index}.txt");
                                            match crate::platform::download::save_private_file(
                                                &fname,
                                                secret.as_str(),
                                                "text/plain",
                                            ) {
                                                Ok(()) => feedback.set(Some(Ok(format!(
                                                    "Saved private token file ({fname}). Store it offline."
                                                )))),
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                        },
                                        DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Save Private File"
                                    }
                                }
                            }

                            if cfg!(feature = "mobile_platform") {
                                p { class: "text-[11px] text-muted-foreground",
                                    "Raw secret file sharing is disabled on Android for security; scan the QR code or copy directly."
                                }
                            }
                        }
                    }

                    if let Some(ref fb) = *feedback.read() {
                        match fb {
                            Ok(ok) => rsx! {
                                p { class: "text-emerald-600 dark:text-emerald-400 break-words", "{ok}" }
                            },
                            Err(err) => rsx! {
                                p { class: "text-destructive break-words", "{err}" }
                            },
                        }
                    }
                }
            }
            ModalFooter {
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                    onclick: move |_| close_and_scrub(),
                    "Done & Clear from Screen"
                }
            }
        }
    }
}

/// Conditionally mounted SIP-0003 `xslsubA...` compartment import modal.
/// Works standalone even before a 24-word Root Funding Key is created.
#[component]
pub fn SubSeedImportModal(
    #[props(default)]
    initial_token: Option<String>,
    on_close: EventHandler<()>,
    #[props(default)]
    on_imported: Option<EventHandler<()>>,
) -> Element {
    let mut raw_token =
        use_signal(|| Zeroizing::new(initial_token.unwrap_or_default()));
    let mut label = use_signal(String::new);
    let mut open_immediately = use_signal(|| true);
    let mut camera_open = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    use_drop(move || {
        if let Ok(mut g) = raw_token.try_write() {
            g.zeroize();
        }
    });

    let mut close_and_scrub = move || {
        if *busy.peek() {
            return;
        }
        camera_open.set(false);
        if let Ok(mut g) = raw_token.try_write() {
            g.zeroize();
        }
        on_close.call(());
    };

    let current_raw = raw_token.read().as_str().to_string();
    let has_surrounding_ws = !current_raw.is_empty()
        && current_raw.trim() != current_raw
        && current_raw.trim().starts_with(SUBSEED_TOKEN_PREFIX);
    let inspection = if current_raw.is_empty() {
        None
    } else {
        Some(inspect_sub_seed_token_offline(&current_raw))
    };
    let valid_inspection = inspection.as_ref().and_then(|r| r.as_ref().ok()).cloned();

    rsx! {
        Modal {
            open: true,
            title: Some("Import SIP-0003 Sub-Seed Compartment".to_string()),
            size: ModalSize::Md,
            anchor: ModalAnchor::Top,
            dismissible: !*busy.read(),
            on_close: move |_| close_and_scrub(),
            ModalBody {
                div { class: "space-y-4 text-xs",
                    div { class: "rounded-xl border border-teal-500/35 bg-teal-500/[0.08] p-3 flex items-start gap-2.5 text-teal-950 dark:text-teal-100",
                        ShieldIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400 shrink-0 mt-0.5".to_string() }
                        p { class: "text-[11px] leading-relaxed",
                            "Open an isolated SIP-0003 xslsubA… wallet compartment stored encrypted in your local device keychain. Imported compartments never sync over Nostr and can be used even without a 24-word Root Wallet."
                        }
                    }

                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            label { class: "font-medium text-foreground",
                                "Sub-Seed Token ({SUBSEED_TOKEN_LEN} chars, exact xslsubA…)"
                            }
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "inline-flex items-center gap-1 text-teal-600 dark:text-teal-400 font-medium hover:underline cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    error.set(None);
                                    camera_open.set(true);
                                },
                                CameraIcon { class: "w-3.5 h-3.5".to_string() }
                                "Scan QR"
                            }
                        }
                        textarea {
                            rows: 3,
                            autocomplete: "off",
                            class: "w-full p-2.5 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "xslsubA…",
                            value: "{raw_token.read().as_str()}",
                            oninput: move |evt| {
                                raw_token.set(Zeroizing::new(evt.value()));
                                error.set(None);
                            },
                        }
                        if has_surrounding_ws {
                            div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 px-2.5 py-2 flex items-center justify-between gap-2 text-[11px]",
                                span { class: "text-amber-800 dark:text-amber-200",
                                    "SIP-0003 strictly forbids surrounding whitespace around xslsubA… tokens."
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold shrink-0 cursor-pointer",
                                    onclick: move |_| {
                                        let trimmed = raw_token.peek().as_str().trim().to_string();
                                        raw_token.set(Zeroizing::new(trimmed));
                                        error.set(None);
                                    },
                                    "Strip Whitespace"
                                }
                            }
                        }
                    }

                    if let Some(ref insp_res) = inspection {
                        match insp_res {
                            Ok(info) => rsx! {
                                div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 space-y-1 text-emerald-900 dark:text-emerald-200",
                                    div { class: "flex items-center gap-1.5 font-semibold",
                                        CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Valid SIP-0003 Envelope · Slot #{info.subseed_index}"
                                    }
                                    p { class: "font-mono text-[11px] opacity-90",
                                        "Fingerprint: {info.fingerprint_hex} · Namespace: imp_{info.compartment_id_hex}"
                                    }
                                }
                            },
                            Err(msg) => rsx! {
                                p { class: "text-destructive break-words",
                                    "Invalid SIP-0003 envelope: {msg}"
                                }
                            },
                        }
                    }

                    div { class: "space-y-1",
                        label { class: "font-medium text-foreground block",
                            "Compartment Label (optional)"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                            placeholder: valid_inspection
                                .as_ref()
                                .map(|i| format!("Imported Slot #{}", i.subseed_index))
                                .unwrap_or_else(|| "Travel Allowance, Hot Device…".to_string()),
                            value: "{label.read()}",
                            oninput: move |evt| label.set(evt.value()),
                        }
                    }

                    label { class: "flex items-center gap-2 text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: *open_immediately.read(),
                            onchange: move |evt| open_immediately.set(evt.checked()),
                        }
                        span { "Switch to this compartment immediately after import" }
                    }

                    if let Some(ref err) = *error.read() {
                        p { class: "text-destructive break-words", "{err}" }
                    }
                }
            }
            ModalFooter {
                button {
                    r#type: "button",
                    disabled: *busy.read(),
                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                    onclick: move |_| close_and_scrub(),
                    "Cancel"
                }
                button {
                    r#type: "button",
                    disabled: *busy.read() || valid_inspection.is_none(),
                    class: "px-4 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        let tok = Zeroizing::new(raw_token.peek().as_str().to_string());
                        let lbl = label.peek().clone();
                        let open_now = *open_immediately.peek();
                        busy.set(true);
                        error.set(None);
                        spawn(async move {
                            match scruple::import_sub_seed_compartment(
                                tok.as_str(),
                                lbl,
                                open_now,
                            )
                            .await
                            {
                                Ok(_) => {
                                    if let Ok(mut g) = raw_token.try_write() {
                                        g.zeroize();
                                    }
                                    busy.set(false);
                                    if let Some(cb) = on_imported {
                                        cb.call(());
                                    }
                                    on_close.call(());
                                }
                                Err(e) => {
                                    error.set(Some(e));
                                    busy.set(false);
                                }
                            }
                        });
                    },
                    if *busy.read() { "Importing Compartment…" } else { "Import Sub-Seed" }
                }
            }
        }

        if *camera_open.read() {
            QrLiveScanner {
                hint: "Point at a SIP-0003 xslsubA… sub-seed QR code".to_string(),
                on_scan: move |decoded: String| {
                    camera_open.set(false);
                    raw_token.set(Zeroizing::new(decoded));
                    error.set(None);
                },
                on_close: move |_| camera_open.set(false),
            }
        }
    }
}
