//! Conditionally mounted `xslms1:` / `xslms1:c:` Multisig QR Ceremony, Vault Share,
//! and Offline Cosigning QR Modals rendered from [`super::ScrupleSavingTab`].
//!
//! Includes:
//! - [`reassemble_or_passthrough_xslms`]: multi-line `xslms1:c:` chunk paste reassembler.
//! - [`MultisigCosignQrModal`]: `Show Cosign QR` (`xslms1:p:` / `xslms1:c:`) & `Scan Cosign QR`
//!   (camera + paste reassembly + load or merge into the Cosigning Workbench).
//! - [`MultisigJoinQrModal`]: `Share My Cosigner Key` (`xslms1:k:`), `Respond to Invite` (`xslms1:i:` -> `xslms1:r:`),
//!   `Import Final Vault` (`xslms1:v:` with Security Code verification), and Web-safe `xslms1:l:` LAN notice.
//! - [`MultisigVaultQrModal`]: displays an existing vault's compact `xslms1:v:` animated QR,
//!   `XXXX-XXXX` Security Code, and full `.scruple-vault.json` download.

use dioxus::prelude::*;
use nostrblue_protocol::nips::scruple_multisig_qr::{
    classify_xslms_qr, ChunkedQrAssembler, LanHandoffPointer, MultisigQrKind,
};
use nostrblue_protocol::scruple_tips::format_grains_exact;
use nostrblue_protocol::scruple_types::{
    CosignerRole, FinalVaultQrPreview, PairingInviteSummary, PartialTxInspection,
    DEFAULT_MULTISIG_POOL_SIZE,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};

use super::{format_address_grouped, format_scruple_unit, truncate_mid, AnimatedXslmsQr};
use crate::components::icons::{
    AlertTriangleIcon, CameraIcon, CheckCircleIcon, DownloadIcon, QrCodeIcon, ShieldIcon,
};
use crate::components::qr_scanner::QrLiveScanner;
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

/// If `raw` contains one or more `xslms1:c:` chunk frames (newline or whitespace separated),
/// feed them through [`ChunkedQrAssembler`] to recover the complete inner `xslms1:` payload;
/// otherwise return `raw.trim()`.
pub(super) fn reassemble_or_passthrough_xslms(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste or scan an xslms1: payload first.".to_string());
    }
    let lines: Vec<&str> = trimmed
        .split_whitespace()
        .filter(|tok| !tok.is_empty())
        .collect();
    let has_chunks = lines.iter().any(|l| ChunkedQrAssembler::is_chunk_frame(l));
    if !has_chunks {
        return Ok(trimmed.to_string());
    }
    let mut asm = ChunkedQrAssembler::new();
    for token in lines {
        if !ChunkedQrAssembler::is_chunk_frame(token) {
            continue;
        }
        let prog = asm
            .feed(token)
            .map_err(|e| format!("Invalid animated QR frame: {e}"))?;
        if let Some(done) = prog.completed {
            return Ok(done);
        }
    }
    if let Some((got, total)) = asm.progress() {
        Err(format!(
            "Incomplete animated QR paste: received {got} of {total} frames. Paste all frames or scan with camera."
        ))
    } else {
        Err("Could not reassemble xslms1:c: chunks.".to_string())
    }
}

/// Operating mode for [`MultisigCosignQrModal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CosignQrModalMode {
    Show {
        partial_tx_json: String,
    },
    Scan {
        initial_qr: Option<String>,
        has_existing_partial: bool,
    },
}

/// Conditionally mounted `Show Cosign QR` / `Scan Cosign QR` modal for the Cosigning Workbench.
#[component]
pub fn MultisigCosignQrModal(
    mode: CosignQrModalMode,
    on_loaded: EventHandler<(String, PartialTxInspection)>,
    on_merge_requested: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;

    let is_show = matches!(mode, CosignQrModalMode::Show { .. });
    let initial_scan_text = match &mode {
        CosignQrModalMode::Scan { initial_qr, .. } => initial_qr.clone().unwrap_or_default(),
        CosignQrModalMode::Show { .. } => String::new(),
    };
    let has_existing_partial = match &mode {
        CosignQrModalMode::Scan {
            has_existing_partial,
            ..
        } => *has_existing_partial,
        CosignQrModalMode::Show { .. } => false,
    };

    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut show_frames = use_signal(Vec::<String>::new);
    let mut show_raw = use_signal(String::new);

    let mut scan_input = use_signal(|| initial_scan_text);
    let mut camera_open = use_signal(|| false);
    let mut decoded_result = use_signal(|| Option::<(String, PartialTxInspection)>::None);

    // Encode PartialTx JSON -> `xslms1:p:` / `xslms1:c:` frames on mount in Show mode,
    // or auto-decode `initial_qr` in Scan mode.
    {
        let mode_clone = mode.clone();
        use_effect(move || match &mode_clone {
            CosignQrModalMode::Show { partial_tx_json } => {
                let json = partial_tx_json.clone();
                busy.set(true);
                error.set(None);
                spawn(async move {
                    match scruple::encode_partial_tx_qr(&json).await {
                        Ok((raw, frames)) => {
                            show_raw.set(raw);
                            show_frames.set(frames);
                        }
                        Err(e) => error.set(Some(e)),
                    }
                    busy.set(false);
                });
            }
            CosignQrModalMode::Scan {
                initial_qr: Some(qr),
                ..
            } if !qr.trim().is_empty() => {
                let raw = qr.clone();
                busy.set(true);
                error.set(None);
                spawn(async move {
                    match reassemble_or_passthrough_xslms(&raw) {
                        Ok(payload) => match scruple::decode_partial_tx_qr(&payload).await {
                            Ok(res) => decoded_result.set(Some(res)),
                            Err(e) => error.set(Some(e)),
                        },
                        Err(e) => error.set(Some(e)),
                    }
                    busy.set(false);
                });
            }
            _ => {}
        });
    }

    let mut decode_current = move |raw: String| {
        let assembled = match reassemble_or_passthrough_xslms(&raw) {
            Ok(p) => p,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        busy.set(true);
        error.set(None);
        decoded_result.set(None);
        spawn(async move {
            match scruple::decode_partial_tx_qr(&assembled).await {
                Ok(res) => decoded_result.set(Some(res)),
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    rsx! {
        Modal {
            open: true,
            title: Some(
                if is_show {
                    "Cosign Request QR (xslms1:p:)".to_string()
                } else {
                    "Scan or Paste Cosign QR (xslms1:p:)".to_string()
                },
            ),
            size: ModalSize::Lg,
            anchor: ModalAnchor::Top,
            dismissible: !*busy.read(),
            on_close: move |_| {
                if !*busy.peek() {
                    camera_open.set(false);
                    on_close.call(());
                }
            },
            ModalBody {
                div { class: "space-y-4 text-xs",
                    if is_show {
                        if *busy.read() {
                            div { class: "py-8 flex items-center justify-center gap-2 text-muted-foreground",
                                div { class: "w-4 h-4 rounded-full border-2 border-teal-500 border-t-transparent animate-spin" }
                                span { "Encoding compact PartialTx QR…" }
                            }
                        } else if !show_frames.read().is_empty() {
                            p { class: "text-muted-foreground leading-relaxed text-center",
                                "Scan this QR code from a cosigner device to inspect outputs, sign offline with their SQIsign key, and return the signed QR to merge."
                            }
                            AnimatedXslmsQr {
                                frames: show_frames,
                                full_payload: Some(show_raw.read().clone()),
                            }
                        }
                    } else {
                        div { class: "space-y-2.5",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "font-medium text-foreground",
                                    "Cosign Payload (xslms1:p: or multi-line xslms1:c: frames)"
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
                                    "Open Animated QR Camera"
                                }
                            }
                            textarea {
                                rows: 4,
                                class: "w-full p-2.5 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                                placeholder: "xslms1:p:… (or paste all xslms1:c:… frames)",
                                value: "{scan_input.read()}",
                                oninput: move |evt| {
                                    scan_input.set(evt.value());
                                    error.set(None);
                                },
                            }
                            button {
                                r#type: "button",
                                disabled: *busy.read() || scan_input.read().trim().is_empty(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let raw = scan_input.peek().clone();
                                    decode_current(raw);
                                },
                                QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                if *busy.read() { "Verifying & Decoding…" } else { "Decode & Inspect Cosign QR" }
                            }
                        }

                        if let Some((ref decoded_json, ref insp)) = *decoded_result.read() {
                            {
                                let json_load = decoded_json.clone();
                                let json_merge = decoded_json.clone();
                                let insp_load = insp.clone();
                                rsx! {
                                    div { class: "rounded-xl border border-teal-500/35 bg-teal-500/[0.06] p-3.5 space-y-2.5",
                                        div { class: "flex items-center justify-between gap-2 flex-wrap font-mono text-[11px]",
                                            span { class: "font-semibold text-foreground",
                                                "txid: {truncate_mid(&insp.txid_hex, 12, 8)}"
                                            }
                                            span { class: "text-muted-foreground",
                                                "{insp.estimated_bytes} B · Fee {format_grains_exact(insp.fee_grains)}"
                                            }
                                        }
                                        if insp.high_fee_warning {
                                            div { class: "rounded-lg border border-destructive/50 bg-destructive/10 p-2 text-destructive font-semibold",
                                                "HIGH FEE WARNING: verify outputs and fee carefully before signing!"
                                            }
                                        }
                                        div { class: "space-y-1.5",
                                            for (idx, out) in insp.outputs.iter().enumerate() {
                                                div {
                                                    key: "qr-out-{idx}",
                                                    class: "rounded-lg bg-background border border-border p-2 flex flex-wrap items-center justify-between gap-2",
                                                    div { class: "min-w-0",
                                                        div { class: "font-mono text-[11px] break-all",
                                                            "{format_address_grouped(&out.address_bech32m)}"
                                                        }
                                                        span {
                                                            class: if out.is_vault_change {
                                                                "inline-block mt-0.5 px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold"
                                                            } else {
                                                                "inline-block mt-0.5 px-1.5 py-0.5 rounded bg-amber-500/12 text-amber-800 dark:text-amber-200 text-[10px] font-semibold"
                                                            },
                                                            if out.is_vault_change { "Vault Change" } else { "External Recipient" }
                                                        }
                                                    }
                                                    span { class: "font-mono font-bold tabular-nums",
                                                        "{format_scruple_unit(out.amount_grains, unit)}"
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "flex flex-wrap items-center gap-2 pt-1",
                                            button {
                                                r#type: "button",
                                                class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground font-semibold hover:bg-primary/90 cursor-pointer",
                                                onclick: move |_| {
                                                    on_loaded.call((json_load.clone(), insp_load.clone()));
                                                    on_close.call(());
                                                },
                                                "Load into Workbench"
                                            }
                                            if has_existing_partial {
                                                button {
                                                    r#type: "button",
                                                    class: "px-3.5 py-2 rounded-xl border border-teal-500/45 bg-teal-500/10 hover:bg-teal-500/20 text-teal-800 dark:text-teal-200 font-semibold cursor-pointer",
                                                    onclick: move |_| {
                                                        on_merge_requested.call(json_merge.clone());
                                                        on_close.call(());
                                                    },
                                                    "Merge Signatures into Active Tx"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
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
                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        camera_open.set(false);
                        on_close.call(());
                    },
                    "Close"
                }
            }
        }

        if *camera_open.read() {
            QrLiveScanner {
                hint: "Point at static xslms1:p: or animated xslms1:c: Cosign QR".to_string(),
                on_scan: move |decoded: String| {
                    camera_open.set(false);
                    scan_input.set(decoded.clone());
                    decode_current(decoded);
                },
                on_close: move |_| camera_open.set(false),
            }
        }
    }
}

/// Initial mode for [`MultisigJoinQrModal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinQrModalMode {
    ShareKey,
    JoinOrRespond { initial_qr: Option<String> },
}

/// Conditionally mounted `Share My Cosigner Key (xslms1:k:)` / `Join or Respond to Vault (xslms1:i:/v:/l:)` modal.
#[component]
pub fn MultisigJoinQrModal(
    initial_mode: JoinQrModalMode,
    on_close: EventHandler<()>,
    on_vault_imported: EventHandler<String>,
) -> Element {
    let mut tab_share = use_signal(|| matches!(initial_mode, JoinQrModalMode::ShareKey));
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    // Share My Key (`xslms1:k:`) state
    let mut share_role = use_signal(|| CosignerRole::Desktop);
    let mut share_label = use_signal(|| "My Device".to_string());
    let mut share_account = use_signal(|| "0".to_string());
    let mut share_raw = use_signal(String::new);
    let mut share_frames = use_signal(Vec::<String>::new);

    // Join / Pair (`xslms1:i:`, `xslms1:v:`, `xslms1:l:`) state
    let initial_qr_str = match &initial_mode {
        JoinQrModalMode::JoinOrRespond { initial_qr } => initial_qr.clone().unwrap_or_default(),
        JoinQrModalMode::ShareKey => String::new(),
    };
    let mut join_input = use_signal(|| initial_qr_str);
    let mut camera_open = use_signal(|| false);
    let mut resp_role = use_signal(|| CosignerRole::Phone);
    let mut resp_label = use_signal(|| "Cosigner Device".to_string());

    let mut generated_response =
        use_signal(|| Option::<(String, PairingInviteSummary)>::None);
    let mut response_frames = use_signal(Vec::<String>::new);
    let mut vault_preview = use_signal(|| Option::<(String, FinalVaultQrPreview)>::None);
    let mut lan_notice = use_signal(|| Option::<String>::None);

    // If opened with a pre-scanned `xslms1:v:` or `xslms1:l:`, auto-inspect immediately.
    {
        let initial_opt = match &initial_mode {
            JoinQrModalMode::JoinOrRespond { initial_qr } => initial_qr.clone(),
            JoinQrModalMode::ShareKey => None,
        };
        use_effect(move || {
            let Some(ref qr) = initial_opt else {
                return;
            };
            if qr.trim().is_empty() {
                return;
            }
            match classify_xslms_qr(qr) {
                Some(MultisigQrKind::FinalVault) => {
                    let q = qr.trim().to_string();
                    busy.set(true);
                    spawn(async move {
                        match scruple::preview_final_vault_qr(&q).await {
                            Ok(prev) => vault_preview.set(Some((q, prev))),
                            Err(e) => error.set(Some(e)),
                        }
                        busy.set(false);
                    });
                }
                Some(MultisigQrKind::LanHandoff) => {
                    let detail = LanHandoffPointer::decode(qr)
                        .map(|p| format!("{}:{}", p.ip, p.port))
                        .unwrap_or_else(|_| "local LAN peer".to_string());
                    lan_notice.set(Some(format!(
                        "Detected a local-network LAN pairing pointer ({detail}). Browser and cross-platform wallets use air-gapped QR handoffs instead of local HTTP callbacks — switch the initiating device to Animated QR mode and scan its xslms1:i: or xslms1:v: QR code."
                    )));
                }
                _ => {}
            }
        });
    }

    let current_join_raw = join_input.read().clone();
    let detected_kind = classify_xslms_qr(&current_join_raw);

    rsx! {
        Modal {
            open: true,
            title: Some("Multisig QR Pairing & Key Share (xslms1:)".to_string()),
            size: ModalSize::Lg,
            anchor: ModalAnchor::Top,
            dismissible: !*busy.read(),
            on_close: move |_| {
                if !*busy.peek() {
                    camera_open.set(false);
                    on_close.call(());
                }
            },
            ModalBody {
                div { class: "space-y-4 text-xs",
                    div { class: "inline-flex items-center p-1 rounded-xl bg-muted/60 border border-border/70 gap-1",
                        button {
                            r#type: "button",
                            class: if !*tab_share.read() {
                                "px-3 py-1.5 rounded-lg bg-background text-foreground shadow-xs font-semibold cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                            },
                            onclick: move |_| {
                                tab_share.set(false);
                                error.set(None);
                            },
                            "Join / Respond to QR"
                        }
                        button {
                            r#type: "button",
                            class: if *tab_share.read() {
                                "px-3 py-1.5 rounded-lg bg-background text-foreground shadow-xs font-semibold cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                            },
                            onclick: move |_| {
                                tab_share.set(true);
                                error.set(None);
                            },
                            "Share My Cosigner Key (xslms1:k:)"
                        }
                    }

                    if *tab_share.read() {
                        div { class: "space-y-3",
                            p { class: "text-muted-foreground leading-relaxed",
                                "Export a SQIsign Proof-of-Possession key share QR (xslms1:k:) that another device can scan when setting up a single-address M-of-N vault."
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                                div { class: "space-y-1",
                                    label { class: "font-medium text-foreground block", "Device Role" }
                                    select {
                                        class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                        onchange: move |evt| {
                                            let r = match evt.value().as_str() {
                                                "phone" => CosignerRole::Phone,
                                                "other" => CosignerRole::Other,
                                                _ => CosignerRole::Desktop,
                                            };
                                            share_role.set(r);
                                        },
                                        option { value: "desktop", selected: *share_role.read() == CosignerRole::Desktop, "Desktop" }
                                        option { value: "phone", selected: *share_role.read() == CosignerRole::Phone, "Phone / Mobile" }
                                        option { value: "other", selected: *share_role.read() == CosignerRole::Other, "Other Cosigner" }
                                    }
                                }
                                div { class: "space-y-1",
                                    label { class: "font-medium text-foreground block", "Label (max 32 B)" }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                        value: "{share_label.read()}",
                                        oninput: move |evt| share_label.set(evt.value()),
                                    }
                                }
                                div { class: "space-y-1",
                                    label { class: "font-medium text-foreground block", "HD Account" }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                        value: "{share_account.read()}",
                                        oninput: move |evt| share_account.set(evt.value()),
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "px-4 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let role = *share_role.peek();
                                    let lbl = share_label.peek().clone();
                                    let acct = share_account.peek().trim().parse::<u32>().unwrap_or(0);
                                    busy.set(true);
                                    error.set(None);
                                    spawn(async move {
                                        match scruple::export_cosigner_key_share_qr(
                                            role,
                                            &lbl,
                                            acct,
                                            DEFAULT_MULTISIG_POOL_SIZE,
                                        )
                                        .await
                                        {
                                            Ok((raw, frames)) => {
                                                share_raw.set(raw);
                                                share_frames.set(frames);
                                            }
                                            Err(e) => error.set(Some(e)),
                                        }
                                        busy.set(false);
                                    });
                                },
                                if *busy.read() { "Signing PoP…" } else { "Generate Signed Key Share QR" }
                            }

                            if !share_frames.read().is_empty() {
                                AnimatedXslmsQr {
                                    frames: share_frames,
                                    full_payload: Some(share_raw.read().clone()),
                                    label: Some("Scan this xslms1:k: QR from the vault creator".to_string()),
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "font-medium text-foreground",
                                    "Paste or Scan Pairing Invite (xslms1:i:) or Final Vault (xslms1:v:)"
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
                                class: "w-full p-2.5 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                                placeholder: "xslms1:i:…, xslms1:v:…, or multi-line xslms1:c:… frames",
                                value: "{join_input.read()}",
                                oninput: move |evt| {
                                    join_input.set(evt.value());
                                    error.set(None);
                                    lan_notice.set(None);
                                    vault_preview.set(None);
                                    generated_response.set(None);
                                },
                            }

                            if let Some(kind) = detected_kind {
                                div { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[11px] font-medium",
                                    QrCodeIcon { class: "w-3 h-3".to_string() }
                                    "Detected: {kind.display_name()}"
                                }
                            }

                            if let Some(ref notice) = *lan_notice.read() {
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-950 dark:text-amber-100",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                    p { class: "leading-relaxed", "{notice}" }
                                }
                            }

                            if matches!(detected_kind, Some(MultisigQrKind::Invite)) {
                                div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-2.5",
                                    p { class: "font-semibold text-foreground",
                                        "Respond to Pairing Invite with Your SQIsign Keypool"
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                        select {
                                            class: "px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            onchange: move |evt| {
                                                let r = match evt.value().as_str() {
                                                    "desktop" => CosignerRole::Desktop,
                                                    "other" => CosignerRole::Other,
                                                    _ => CosignerRole::Phone,
                                                };
                                                resp_role.set(r);
                                            },
                                            option { value: "phone", selected: *resp_role.read() == CosignerRole::Phone, "Phone / Mobile" }
                                            option { value: "desktop", selected: *resp_role.read() == CosignerRole::Desktop, "Desktop" }
                                            option { value: "other", selected: *resp_role.read() == CosignerRole::Other, "Other Cosigner" }
                                        }
                                        input {
                                            r#type: "text",
                                            class: "px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            placeholder: "This device label (e.g. Phone)",
                                            value: "{resp_label.read()}",
                                            oninput: move |evt| resp_label.set(evt.value()),
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *busy.read(),
                                        class: "w-full py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            let raw = join_input.peek().clone();
                                            let role = *resp_role.peek();
                                            let lbl = resp_label.peek().clone();
                                            busy.set(true);
                                            error.set(None);
                                            spawn(async move {
                                                match reassemble_or_passthrough_xslms(&raw) {
                                                    Ok(payload) => {
                                                        match scruple::respond_to_pairing_invite_qr(
                                                            &payload, role, &lbl,
                                                        )
                                                        .await
                                                        {
                                                            Ok((r_raw, r_frames, invite, _pk)) => {
                                                                response_frames.set(r_frames);
                                                                generated_response
                                                                    .set(Some((r_raw, invite)));
                                                            }
                                                            Err(e) => error.set(Some(e)),
                                                        }
                                                    }
                                                    Err(e) => error.set(Some(e)),
                                                }
                                                busy.set(false);
                                            });
                                        },
                                        if *busy.read() { "Deriving Keypool & Signing PoP…" } else { "Generate Signed Pairing Response QR (xslms1:r:)" }
                                    }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    disabled: *busy.read() || join_input.read().trim().is_empty(),
                                    class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        let raw = join_input.peek().clone();
                                        error.set(None);
                                        lan_notice.set(None);
                                        vault_preview.set(None);
                                        let assembled = match reassemble_or_passthrough_xslms(&raw) {
                                            Ok(p) => p,
                                            Err(e) => {
                                                error.set(Some(e));
                                                return;
                                            }
                                        };
                                        match classify_xslms_qr(&assembled) {
                                            Some(MultisigQrKind::FinalVault) => {
                                                busy.set(true);
                                                spawn(async move {
                                                    match scruple::preview_final_vault_qr(&assembled).await {
                                                        Ok(prev) => vault_preview.set(Some((assembled, prev))),
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                    busy.set(false);
                                                });
                                            }
                                            Some(MultisigQrKind::LanHandoff) => {
                                                let detail = LanHandoffPointer::decode(&assembled)
                                                    .map(|p| format!("{}:{}", p.ip, p.port))
                                                    .unwrap_or_else(|_| "local LAN peer".to_string());
                                                lan_notice.set(Some(format!(
                                                    "Detected a LAN pairing pointer ({detail}). Switch the initiating wallet to Animated QR mode and scan its xslms1:i: or xslms1:v: QR instead."
                                                )));
                                            }
                                            Some(MultisigQrKind::Invite) => {
                                                join_input.set(assembled);
                                            }
                                            Some(MultisigQrKind::Response | MultisigQrKind::KeyShare) => {
                                                error.set(Some(
                                                    "That is a cosigner key/response QR. Open 'Create Multisig Vault' to add cosigners to a new vault."
                                                        .to_string(),
                                                ));
                                            }
                                            Some(MultisigQrKind::CosignRequest) => {
                                                error.set(Some(
                                                    "That is a PartialTx Cosign QR (xslms1:p:). Use 'Scan Cosign QR' in the Offline Cosigning Workbench below."
                                                        .to_string(),
                                                ));
                                            }
                                            _ => {
                                                error.set(Some(
                                                    "Unrecognized xslms1: payload. Expected xslms1:i:, xslms1:v:, or xslms1:c:."
                                                        .to_string(),
                                                ));
                                            }
                                        }
                                    },
                                    if *busy.read() { "Inspecting…" } else { "Inspect QR Payload" }
                                }
                            }

                            if let Some((ref r_raw, ref invite)) =
                                *generated_response.read()
                            {
                                div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/[0.06] p-4 space-y-3",
                                    div { class: "flex items-center gap-1.5 font-semibold text-emerald-800 dark:text-emerald-200",
                                        CheckCircleIcon { class: "w-4 h-4".to_string() }
                                        "Pairing Response Ready for \"{invite.vault_name}\" ({invite.threshold}-of-{invite.total_keys})"
                                    }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Have the vault creator scan this animated QR. Once they assemble all cosigners, scan their Final Vault QR (xslms1:v:) and verify the 8-char Security Code matches."
                                    }
                                    AnimatedXslmsQr {
                                        frames: response_frames,
                                        full_payload: Some(r_raw.clone()),
                                    }
                                }
                            }

                            if let Some((ref v_qr, ref prev)) = *vault_preview.read() {
                                {
                                    let qr_to_import = v_qr.clone();
                                    rsx! {
                                        div { class: "rounded-xl border border-teal-500/40 bg-teal-500/[0.07] p-4 space-y-3",
                                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                div { class: "flex items-center gap-2",
                                                    ShieldIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400".to_string() }
                                                    span { class: "font-semibold text-foreground text-sm",
                                                        "{prev.vault_name}"
                                                    }
                                                    span { class: "px-2 py-0.5 rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 text-[10px] font-semibold",
                                                        "{prev.threshold}-of-{prev.total_cosigners}"
                                                    }
                                                }
                                                span { class: "px-2 py-0.5 rounded-full border border-border text-[10px] font-medium",
                                                    if prev.is_local_cosigner { "This device is a cosigner" } else { "Watch-Only" }
                                                }
                                            }

                                            div { class: "rounded-xl border border-border bg-background p-3 text-center space-y-1",
                                                span { class: "text-[10px] uppercase tracking-wider text-muted-foreground block",
                                                    "Verify Vault Security Code Matches All Devices"
                                                }
                                                div { class: "text-xl font-mono font-bold tracking-widest text-teal-700 dark:text-teal-300",
                                                    "{prev.security_code}"
                                                }
                                            }

                                            div { class: "space-y-1 text-[11px] text-muted-foreground",
                                                p { class: "font-mono break-all", "Address: {prev.bech32m_address}" }
                                                p { "Pool size: {prev.pool_size} key(s)/cosigner · Cosigners: {prev.cosigner_labels.join(\", \")}" }
                                            }

                                            button {
                                                r#type: "button",
                                                disabled: *busy.read(),
                                                class: "w-full py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                onclick: move |_| {
                                                    let q = qr_to_import.clone();
                                                    busy.set(true);
                                                    error.set(None);
                                                    spawn(async move {
                                                        match scruple::import_final_vault_qr(&q).await {
                                                            Ok(vid) => {
                                                                busy.set(false);
                                                                on_vault_imported.call(vid);
                                                                on_close.call(());
                                                            }
                                                            Err(e) => {
                                                                error.set(Some(e));
                                                                busy.set(false);
                                                            }
                                                        }
                                                    });
                                                },
                                                if *busy.read() { "Verifying SQIsign Curves & Importing…" } else { "Security Code Matches — Import Vault" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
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
                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        camera_open.set(false);
                        on_close.call(());
                    },
                    "Close"
                }
            }
        }

        if *camera_open.read() {
            QrLiveScanner {
                hint: "Point at xslms1:i:, xslms1:v:, or animated xslms1:c: QR".to_string(),
                on_scan: move |decoded: String| {
                    camera_open.set(false);
                    join_input.set(decoded.clone());
                    error.set(None);
                    if matches!(classify_xslms_qr(&decoded), Some(MultisigQrKind::FinalVault)) {
                        busy.set(true);
                        spawn(async move {
                            match scruple::preview_final_vault_qr(&decoded).await {
                                Ok(prev) => vault_preview.set(Some((decoded, prev))),
                                Err(e) => error.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    }
                },
                on_close: move |_| camera_open.set(false),
            }
        }
    }
}

/// Conditionally mounted modal displaying a saved vault's compact `xslms1:v:` animated QR,
/// Security Code, and full zero-secret `.scruple-vault.json` download.
#[component]
pub fn MultisigVaultQrModal(
    vault_id: String,
    vault_name: String,
    security_code: String,
    on_close: EventHandler<()>,
) -> Element {
    let mut busy = use_signal(|| true);
    let mut error = use_signal(|| Option::<String>::None);
    let mut raw_qr = use_signal(String::new);
    let mut frames = use_signal(Vec::<String>::new);
    let mut download_msg = use_signal(|| Option::<Result<String, String>>::None);

    {
        let vid = vault_id.clone();
        use_effect(move || {
            let id = vid.clone();
            busy.set(true);
            error.set(None);
            spawn(async move {
                match scruple::export_final_vault_qr(&id, true).await {
                    Ok((raw, f)) => {
                        raw_qr.set(raw);
                        frames.set(f);
                    }
                    Err(e) => error.set(Some(e)),
                }
                busy.set(false);
            });
        });
    }

    let vid_dl = vault_id.clone();
    let vname_dl = vault_name.clone();

    rsx! {
        Modal {
            open: true,
            title: Some(format!("Share Vault QR · {vault_name}")),
            size: ModalSize::Md,
            anchor: ModalAnchor::Top,
            on_close: move |_| on_close.call(()),
            ModalBody {
                div { class: "space-y-4 text-xs text-center",
                    div { class: "rounded-xl border border-border bg-muted/30 p-3 space-y-1",
                        span { class: "text-[10px] uppercase tracking-wider text-muted-foreground block",
                            "Vault Security Code"
                        }
                        div { class: "text-xl font-mono font-bold tracking-widest text-teal-700 dark:text-teal-300",
                            "{security_code}"
                        }
                    }

                    if *busy.read() {
                        div { class: "py-6 flex items-center justify-center gap-2 text-muted-foreground",
                            div { class: "w-4 h-4 rounded-full border-2 border-teal-500 border-t-transparent animate-spin" }
                            span { "Building compact xslms1:v: QR…" }
                        }
                    } else if !frames.read().is_empty() {
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "Compact xslms1:v: QR carries your rotating keypool (omitting offline backup_reserve for faster scanning). Use Download .scruple-vault.json for the complete zero-secret backup."
                        }
                        AnimatedXslmsQr {
                            frames,
                            full_payload: Some(raw_qr.read().clone()),
                        }
                    }

                    div { class: "flex justify-center pt-1",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-semibold cursor-pointer",
                            onclick: move |_| {
                                let id = vid_dl.clone();
                                let safe_name: String = vname_dl
                                    .chars()
                                    .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                                    .collect();
                                let fname = format!("{safe_name}.scruple-vault.json");
                                spawn(async move {
                                    match scruple::export_multisig_vault_backup(&id).await {
                                        Ok(json) => {
                                            match crate::platform::download::save_file(
                                                &fname,
                                                &json,
                                                "application/json",
                                            ) {
                                                Ok(()) => download_msg.set(Some(Ok(format!(
                                                    "Saved {fname}."
                                                )))),
                                                Err(e) => download_msg.set(Some(Err(e))),
                                            }
                                        }
                                        Err(e) => download_msg.set(Some(Err(e))),
                                    }
                                });
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            "Download .scruple-vault.json"
                        }
                    }

                    if let Some(ref err) = *error.read() {
                        p { class: "text-destructive break-words", "{err}" }
                    }
                    if let Some(ref msg) = *download_msg.read() {
                        match msg {
                            Ok(ok) => rsx! { p { class: "text-emerald-600 dark:text-emerald-400", "{ok}" } },
                            Err(err) => rsx! { p { class: "text-destructive break-words", "{err}" } },
                        }
                    }
                }
            }
            ModalFooter {
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    "Done"
                }
            }
        }
    }
}
