//! Conditionally mounted Local M-of-N Multisig Vault Setup Wizard Modal (`4.2b`).
//!
//! Workflow:
//! 1. **Configure**: Choose preset (`2-of-3 Personal`, `2-of-2 Dual Device`, or `Custom` `1 <= M <= N <= 15`),
//!    vault name (`<= 32` UTF-8 bytes), pool mode (`20` rotating keys vs `1` single-address key),
//!    HD account index, and local device role/label.
//! 2. **Pair Cosigners**: Share the generated `xslms1:i:` Pairing Invite QR, scan/paste cosigner
//!    `xslms1:r:` / `xslms1:k:` QRs (verified with SQIsign PoP in the worker), paste raw 166-hex
//!    pubkeys (for single-address vaults), or generate an Offline Paper Backup key with a mandatory
//!    3-word confirmation quiz and owner-only file save (`save_private_file`).
//! 3. **Verify & Share**: Displays the `XXXX-XXXX` Vault Security Code, compact `xslms1:v:` animated QR,
//!    and full `.scruple-vault.json` download.
//!
//! Security & Dioxus 0.7.10 invariants:
//! - Mounted conditionally by `saving_tab.rs` (`if *wizard_open.read() { MultisigVaultWizardModal { ... } }`).
//! - Ephemeral paper backup mnemonic lives strictly in `Signal<Option<Zeroizing<String>>>`,
//!   scrubbed via `try_write()` in BOTH `on_close` and `use_drop`.
//! - Async worker volatile-key teardown (`ClearEphemeralBackupKeys`) runs via
//!   `platform::spawn::spawn_forever_catch_unwind` after peeking `has_ephemeral_backup` synchronously.

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::nips::scruple_multisig_qr::MAX_LABEL_BYTES;
use nostrblue_protocol::scruple_types::{
    CosignerRole, CreateVaultCosignerInput, PairingInviteSummary, DEFAULT_MULTISIG_BACKUP_RESERVE,
    DEFAULT_MULTISIG_POOL_SIZE, MAX_MULTISIG_COSIGNERS, PK_LEN,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::multisig_cosign_qr_modal::reassemble_or_passthrough_xslms;
use super::{truncate_mid, AnimatedXslmsQr};
use crate::components::icons::{
    AlertTriangleIcon, CameraIcon, CheckCircleIcon, DownloadIcon, KeyIcon, LockIcon, PlusIcon,
    ShieldIcon, TrashIcon,
};
use crate::components::qr_scanner::QrLiveScanner;
use crate::stores::scruple::{self, CreatedFinalVaultResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WizardStep {
    Configure,
    PairCosigners,
    VerifyAndShare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddCosignerMethod {
    Qr,
    RawHex,
    PaperBackup,
}

#[derive(Clone, Debug)]
struct WizardCosignerEntry {
    is_local: bool,
    ephemeral_backup_id: Option<String>,
    input: CreateVaultCosignerInput,
    preview_pk_hex: String,
}

#[derive(Clone, Debug)]
struct PendingPaperBackup {
    backup_id: String,
    pubkey_hex: String,
    pubkeys_hex: Vec<String>,
    backup_reserve_hex: Vec<String>,
    verify_word_indices: [usize; 3],
    label: String,
}

#[component]
pub fn MultisigVaultWizardModal(
    on_close: EventHandler<()>,
    on_created: EventHandler<String>,
) -> Element {
    let mut step = use_signal(|| WizardStep::Configure);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    // Step 1: Configuration
    let mut vault_name = use_signal(|| "Personal Cold Vault".to_string());
    let mut threshold = use_signal(|| 2u8);
    let mut total_keys = use_signal(|| 3u8);
    let mut rotating_pool = use_signal(|| true);
    let mut account_input = use_signal(|| "0".to_string());
    let mut local_role = use_signal(|| CosignerRole::Desktop);
    let mut local_label = use_signal(|| "This Device".to_string());

    // Step 2: Pairing session & cosigners
    let mut invite_raw = use_signal(String::new);
    let mut invite_frames = use_signal(Vec::<String>::new);
    let mut invite_summary = use_signal(|| Option::<PairingInviteSummary>::None);
    let mut cosigners = use_signal(Vec::<WizardCosignerEntry>::new);
    let mut add_method = use_signal(|| AddCosignerMethod::Qr);
    let mut qr_paste = use_signal(String::new);
    let mut camera_open = use_signal(|| false);
    let mut raw_pk_input = use_signal(String::new);
    let mut raw_pk_label = use_signal(|| "Hardware Cosigner".to_string());
    let mut raw_pk_role = use_signal(|| CosignerRole::Other);

    // Ephemeral paper backup state (secret mnemonic isolated in `Signal<Option<Zeroizing<String>>>`)
    let mut has_ephemeral_backup = use_signal(|| false);
    let mut pending_paper = use_signal(|| Option::<PendingPaperBackup>::None);
    let mut backup_mnemonic = use_signal(|| Option::<Zeroizing<String>>::None);
    let mut backup_label_input = use_signal(|| "Paper Backup".to_string());
    let mut backup_copied = use_signal(|| false);
    let mut backup_file_msg = use_signal(|| Option::<Result<String, String>>::None);
    let mut quiz_w0 = use_signal(String::new);
    let mut quiz_w1 = use_signal(String::new);
    let mut quiz_w2 = use_signal(String::new);

    // Step 3: Created final vault
    let mut created_vault = use_signal(|| Option::<CreatedFinalVaultResult>::None);
    let mut final_qr_frames = use_signal(Vec::<String>::new);
    let mut download_msg = use_signal(|| Option::<Result<String, String>>::None);

    use_drop(move || {
        if let Ok(mut g) = backup_mnemonic.try_write() {
            if let Some(ref mut s) = *g {
                s.zeroize();
            }
            *g = None;
        }
        let had_ephemeral = has_ephemeral_backup
            .try_peek()
            .is_ok_and(|g| *g);
        if had_ephemeral {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "scruple-clear-ephemeral-backup-keys",
                async move {
                    let _ = scruple::clear_ephemeral_backup_keys().await;
                },
            );
        }
    });

    let mut close_and_scrub = move || {
        if *busy.peek() {
            return;
        }
        camera_open.set(false);
        if let Ok(mut g) = backup_mnemonic.try_write() {
            if let Some(ref mut s) = *g {
                s.zeroize();
            }
            *g = None;
        }
        let had_ephemeral = *has_ephemeral_backup.peek();
        if had_ephemeral {
            has_ephemeral_backup.set(false);
            crate::platform::spawn::spawn_forever_catch_unwind(
                "scruple-clear-ephemeral-backup-keys",
                async move {
                    let _ = scruple::clear_ephemeral_backup_keys().await;
                },
            );
        }
        on_close.call(());
    };

    let m_val = *threshold.read();
    let n_val = *total_keys.read();
    let pool_size: u32 = if *rotating_pool.read() {
        DEFAULT_MULTISIG_POOL_SIZE
    } else {
        1
    };
    let name_bytes = vault_name.read().trim().len();
    let config_valid = name_bytes > 0
        && name_bytes <= MAX_LABEL_BYTES
        && m_val >= 1
        && m_val <= n_val
        && usize::from(n_val) <= MAX_MULTISIG_COSIGNERS;

    let current_cosigners = cosigners.read().clone();
    let remaining_slots = usize::from(n_val).saturating_sub(current_cosigners.len());

    let mut verify_and_add_qr = move |raw: String| {
        let assembled = match reassemble_or_passthrough_xslms(&raw) {
            Ok(p) => p,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let inv = invite_summary.peek().clone();
        let expected_sid = inv.as_ref().map(|i| i.session_id_hex.clone());
        let expected_init_pk = inv.as_ref().map(|i| i.initiator_pubkey_hex.clone());
        let expected_pool = inv.as_ref().map(|i| i.pool_size).unwrap_or(pool_size);
        busy.set(true);
        error.set(None);
        spawn(async move {
            match scruple::verify_cosigner_qr(
                &assembled,
                expected_sid.as_deref(),
                expected_init_pk.as_deref(),
                Some(expected_pool),
            )
            .await
            {
                Ok(verified) => {
                    let first_pk = verified.pubkeys_hex.first().cloned().unwrap_or_default();
                    let duplicate = cosigners.peek().iter().any(|c| {
                        c.preview_pk_hex.eq_ignore_ascii_case(&first_pk)
                            || c.input
                                .pubkeys_hex
                                .iter()
                                .any(|p| p.eq_ignore_ascii_case(&first_pk))
                    });
                    if duplicate {
                        error.set(Some(
                            "This cosigner public key is already added to the vault.".to_string(),
                        ));
                    } else {
                        cosigners.with_mut(|list| {
                            list.push(WizardCosignerEntry {
                                is_local: false,
                                ephemeral_backup_id: None,
                                preview_pk_hex: first_pk,
                                input: CreateVaultCosignerInput {
                                    role: verified.role,
                                    label: verified.label,
                                    pubkeys_hex: verified.pubkeys_hex,
                                    backup_reserve_hex: verified.backup_reserve_hex,
                                },
                            });
                        });
                        qr_paste.set(String::new());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    // Quiz match check for pending offline paper backup
    let paper_quiz_ok = {
        if let (Some(paper), Some(mnem)) = (pending_paper.read().as_ref(), backup_mnemonic.read().as_ref()) {
            let words: Vec<&str> = mnem.as_str().split_whitespace().collect();
            let check_word = |idx_1based: usize, input: &str| -> bool {
                words
                    .get(idx_1based.saturating_sub(1))
                    .is_some_and(|w| w.eq_ignore_ascii_case(input.trim()))
            };
            check_word(paper.verify_word_indices[0], &quiz_w0.read())
                && check_word(paper.verify_word_indices[1], &quiz_w1.read())
                && check_word(paper.verify_word_indices[2], &quiz_w2.read())
        } else {
            false
        }
    };

    rsx! {
        Modal {
            open: true,
            title: Some("Create Local M-of-N Multisig Vault".to_string()),
            size: ModalSize::Lg,
            anchor: ModalAnchor::Top,
            dismissible: !*busy.read(),
            on_close: move |_| close_and_scrub(),
            ModalBody {
                div { class: "space-y-4 text-xs",
                    // Progress indicator
                    div { class: "grid grid-cols-3 gap-1.5 text-[11px]",
                        for (idx, (st, title)) in [
                            (WizardStep::Configure, "1. Configure"),
                            (WizardStep::PairCosigners, "2. Pair Cosigners"),
                            (WizardStep::VerifyAndShare, "3. Verify & Share"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            {
                                let active = *step.read() == st;
                                rsx! {
                                    div {
                                        key: "wstep-{idx}",
                                        class: if active {
                                            "px-2.5 py-1.5 rounded-lg bg-teal-500/15 text-teal-800 dark:text-teal-200 font-semibold text-center"
                                        } else {
                                            "px-2.5 py-1.5 rounded-lg bg-muted/40 text-muted-foreground font-medium text-center"
                                        },
                                        "{title}"
                                    }
                                }
                            }
                        }
                    }

                    match *step.read() {
                        WizardStep::Configure => rsx! {
                            div { class: "space-y-4",
                                // Quick Presets
                                div { class: "flex flex-wrap items-center gap-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-teal-500/35 bg-teal-500/10 hover:bg-teal-500/18 text-teal-800 dark:text-teal-200 font-semibold cursor-pointer",
                                        onclick: move |_| {
                                            threshold.set(2);
                                            total_keys.set(3);
                                            rotating_pool.set(true);
                                            vault_name.set("2-of-3 Personal Vault".to_string());
                                        },
                                        "2-of-3 Personal Vault"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium cursor-pointer",
                                        onclick: move |_| {
                                            threshold.set(2);
                                            total_keys.set(2);
                                            rotating_pool.set(true);
                                            vault_name.set("2-of-2 Dual Device".to_string());
                                        },
                                        "2-of-2 Dual Device"
                                    }
                                }

                                div { class: "space-y-1",
                                    div { class: "flex items-center justify-between gap-2",
                                        label { class: "font-medium text-foreground", "Vault Name" }
                                        span {
                                            class: if name_bytes > MAX_LABEL_BYTES {
                                                "text-[10px] font-mono text-destructive font-semibold"
                                            } else {
                                                "text-[10px] font-mono text-muted-foreground"
                                            },
                                            "{name_bytes}/{MAX_LABEL_BYTES} bytes"
                                        }
                                    }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                        placeholder: "Family Savings Vault…",
                                        value: "{vault_name.read()}",
                                        oninput: move |evt| {
                                            vault_name.set(evt.value());
                                            error.set(None);
                                        },
                                    }
                                }

                                div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2.5",
                                    div { class: "space-y-1",
                                        label { class: "font-medium text-foreground block", "Required Signatures (M)" }
                                        input {
                                            r#type: "number",
                                            min: "1",
                                            max: "{n_val}",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                            value: "{m_val}",
                                            oninput: move |evt| {
                                                if let Ok(v) = evt.value().trim().parse::<u8>() {
                                                    threshold.set(v.clamp(1, MAX_MULTISIG_COSIGNERS as u8));
                                                }
                                            },
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "font-medium text-foreground block", "Total Cosigners (N)" }
                                        input {
                                            r#type: "number",
                                            min: "1",
                                            max: "{MAX_MULTISIG_COSIGNERS}",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                            value: "{n_val}",
                                            oninput: move |evt| {
                                                if let Ok(v) = evt.value().trim().parse::<u8>() {
                                                    let clamped = v.clamp(1, MAX_MULTISIG_COSIGNERS as u8);
                                                    total_keys.set(clamped);
                                                    if *threshold.peek() > clamped {
                                                        threshold.set(clamped);
                                                    }
                                                }
                                            },
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "font-medium text-foreground block", "HD Account Index" }
                                        input {
                                            r#type: "number",
                                            min: "0",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                            value: "{account_input.read()}",
                                            oninput: move |evt| account_input.set(evt.value()),
                                        }
                                    }
                                }

                                // Pool mode toggle
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                    button {
                                        r#type: "button",
                                        class: if *rotating_pool.read() {
                                            "p-3 rounded-xl border border-teal-500/50 bg-teal-500/10 text-left cursor-pointer"
                                        } else {
                                            "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left cursor-pointer"
                                        },
                                        onclick: move |_| rotating_pool.set(true),
                                        div { class: "font-semibold text-foreground",
                                            "Rotating HD Pool ({DEFAULT_MULTISIG_POOL_SIZE} keys)"
                                        }
                                        div { class: "text-[11px] text-muted-foreground mt-0.5",
                                            "Recommended · Fresh vault receive/change addresses with full SQIsign PoP."
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: if !*rotating_pool.read() {
                                            "p-3 rounded-xl border border-teal-500/50 bg-teal-500/10 text-left cursor-pointer"
                                        } else {
                                            "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left cursor-pointer"
                                        },
                                        onclick: move |_| rotating_pool.set(false),
                                        div { class: "font-semibold text-foreground",
                                            "Single-Address Vault (1 key)"
                                        }
                                        div { class: "text-[11px] text-muted-foreground mt-0.5",
                                            "Compact · Compatible with xslms1:k: Key Shares and raw 166-hex SQIsign pubkeys."
                                        }
                                    }
                                }

                                // Local device identity
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                    div { class: "space-y-1",
                                        label { class: "font-medium text-foreground block", "This Device Role" }
                                        select {
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            onchange: move |evt| {
                                                let r = match evt.value().as_str() {
                                                    "phone" => CosignerRole::Phone,
                                                    "other" => CosignerRole::Other,
                                                    _ => CosignerRole::Desktop,
                                                };
                                                local_role.set(r);
                                            },
                                            option { value: "desktop", selected: *local_role.read() == CosignerRole::Desktop, "Desktop" }
                                            option { value: "phone", selected: *local_role.read() == CosignerRole::Phone, "Phone / Mobile" }
                                            option { value: "other", selected: *local_role.read() == CosignerRole::Other, "Other Cosigner" }
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "font-medium text-foreground block", "This Device Label" }
                                        input {
                                            r#type: "text",
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            value: "{local_label.read()}",
                                            oninput: move |evt| local_label.set(evt.value()),
                                        }
                                    }
                                }
                            }
                        },

                        WizardStep::PairCosigners => rsx! {
                            div { class: "space-y-4",
                                // Pairing Invite QR for remote cosigner devices
                                if n_val > 1 && !invite_frames.read().is_empty() {
                                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-2",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "font-semibold text-foreground",
                                                "Step 2a · Pairing Invite QR (xslms1:i:)"
                                            }
                                            span { class: "text-[11px] text-muted-foreground",
                                                "Other cosigner devices scan this first"
                                            }
                                        }
                                        AnimatedXslmsQr {
                                            frames: invite_frames,
                                            full_payload: Some(invite_raw.read().clone()),
                                        }
                                    }
                                }

                                // Cosigner slots collected so far
                                div { class: "space-y-2",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "font-semibold text-foreground",
                                            "Cosigners Collected ({current_cosigners.len()} / {n_val})"
                                        }
                                        if remaining_slots == 0 {
                                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                "Ready to Create Vault"
                                            }
                                        } else {
                                            span { class: "text-[11px] text-muted-foreground",
                                                "{remaining_slots} more cosigner(s) needed"
                                            }
                                        }
                                    }

                                    div { class: "space-y-1.5",
                                        for (idx, entry) in current_cosigners.iter().enumerate() {
                                            div {
                                                key: "wcos-{idx}",
                                                class: "rounded-xl border border-border bg-card p-2.5 flex items-center justify-between gap-2",
                                                div { class: "min-w-0",
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        span { class: "font-semibold text-foreground",
                                                            "{entry.input.label}"
                                                        }
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px]",
                                                            "{entry.input.role.display_name()}"
                                                        }
                                                        if entry.is_local {
                                                            span { class: "px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-semibold",
                                                                "This Device"
                                                            }
                                                        }
                                                    }
                                                    p { class: "font-mono text-[10px] text-muted-foreground",
                                                        "{truncate_mid(&entry.preview_pk_hex, 16, 10)}"
                                                    }
                                                }
                                                if !entry.is_local {
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1.5 rounded-lg text-destructive hover:bg-destructive/10 cursor-pointer",
                                                        onclick: move |_| {
                                                            cosigners.with_mut(|list| {
                                                                if idx < list.len() {
                                                                    list.remove(idx);
                                                                }
                                                            });
                                                        },
                                                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Add remaining cosigners
                                if remaining_slots > 0 {
                                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-3",
                                        div { class: "flex flex-wrap items-center gap-1.5",
                                            for (m, lbl) in [
                                                (AddCosignerMethod::Qr, "Scan / Paste QR (xslms1:r:/k:)"),
                                                (AddCosignerMethod::PaperBackup, "Generate Paper Backup"),
                                                (AddCosignerMethod::RawHex, "Raw Pubkey Hex"),
                                            ] {
                                                {
                                                    let act = *add_method.read() == m;
                                                    rsx! {
                                                        button {
                                                            key: "{lbl}",
                                                            r#type: "button",
                                                            class: if act {
                                                                "px-2.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-[11px] font-semibold cursor-pointer"
                                                            } else {
                                                                "px-2.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-[11px] font-medium cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                add_method.set(m);
                                                                error.set(None);
                                                            },
                                                            "{lbl}"
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        match *add_method.read() {
                                            AddCosignerMethod::Qr => rsx! {
                                                div { class: "space-y-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        label { class: "font-medium text-foreground",
                                                            "Cosigner Response (xslms1:r:) or Key Share (xslms1:k:)"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read(),
                                                            class: "inline-flex items-center gap-1 text-teal-600 dark:text-teal-400 font-medium hover:underline cursor-pointer",
                                                            onclick: move |_| {
                                                                error.set(None);
                                                                camera_open.set(true);
                                                            },
                                                            CameraIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Scan Cosigner QR"
                                                        }
                                                    }
                                                    textarea {
                                                        rows: 3,
                                                        class: "w-full p-2.5 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                                                        placeholder: "xslms1:r:…, xslms1:k:…, or multi-line xslms1:c:… frames",
                                                        value: "{qr_paste.read()}",
                                                        oninput: move |evt| {
                                                            qr_paste.set(evt.value());
                                                            error.set(None);
                                                        },
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *busy.read() || qr_paste.read().trim().is_empty(),
                                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                        onclick: move |_| {
                                                            let raw = qr_paste.peek().clone();
                                                            verify_and_add_qr(raw);
                                                        },
                                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                        if *busy.read() { "Verifying SQIsign PoP…" } else { "Verify & Add Cosigner" }
                                                    }
                                                }
                                            },

                                            AddCosignerMethod::RawHex => rsx! {
                                                div { class: "space-y-2",
                                                    if pool_size > 1 {
                                                        p { class: "text-amber-800 dark:text-amber-200",
                                                            "Raw 166-hex SQIsign public keys only supply 1 key and require Single-Address Vault mode (pool size = 1). Go back to Step 1 to switch to Single-Address, or use Pairing QR (xslms1:r:) for rotating pools."
                                                        }
                                                    } else {
                                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                            input {
                                                                r#type: "text",
                                                                class: "px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                                placeholder: "Cosigner label",
                                                                value: "{raw_pk_label.read()}",
                                                                oninput: move |evt| raw_pk_label.set(evt.value()),
                                                            }
                                                            select {
                                                                class: "px-2.5 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                                onchange: move |evt| {
                                                                    let r = match evt.value().as_str() {
                                                                        "desktop" => CosignerRole::Desktop,
                                                                        "phone" => CosignerRole::Phone,
                                                                        "backup" => CosignerRole::OfflineBackup,
                                                                        _ => CosignerRole::Other,
                                                                    };
                                                                    raw_pk_role.set(r);
                                                                },
                                                                option { value: "other", selected: *raw_pk_role.read() == CosignerRole::Other, "Other Cosigner" }
                                                                option { value: "desktop", selected: *raw_pk_role.read() == CosignerRole::Desktop, "Desktop" }
                                                                option { value: "phone", selected: *raw_pk_role.read() == CosignerRole::Phone, "Phone / Mobile" }
                                                                option { value: "backup", selected: *raw_pk_role.read() == CosignerRole::OfflineBackup, "Offline Paper Backup" }
                                                            }
                                                        }
                                                        input {
                                                            r#type: "text",
                                                            class: "w-full px-2.5 py-2 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                                                            placeholder: "166-char hex SQIsign public key…",
                                                            value: "{raw_pk_input.read()}",
                                                            oninput: move |evt| {
                                                                raw_pk_input.set(evt.value());
                                                                error.set(None);
                                                            },
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: raw_pk_input.read().trim().len() != PK_LEN * 2,
                                                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                let pk = raw_pk_input.peek().trim().to_ascii_lowercase();
                                                                if pk.len() != PK_LEN * 2 || hex::decode(&pk).is_err() {
                                                                    error.set(Some("Enter a valid 166-character hex SQIsign public key.".to_string()));
                                                                    return;
                                                                }
                                                                let duplicate = cosigners.peek().iter().any(|c| c.preview_pk_hex.eq_ignore_ascii_case(&pk));
                                                                if duplicate {
                                                                    error.set(Some("This SQIsign public key is already in the vault.".to_string()));
                                                                    return;
                                                                }
                                                                let lbl = raw_pk_label.peek().trim().to_string();
                                                                let role = *raw_pk_role.peek();
                                                                cosigners.with_mut(|list| {
                                                                    list.push(WizardCosignerEntry {
                                                                        is_local: false,
                                                                        ephemeral_backup_id: None,
                                                                        preview_pk_hex: pk.clone(),
                                                                        input: CreateVaultCosignerInput {
                                                                            role,
                                                                            label: if lbl.is_empty() { "Cosigner".to_string() } else { lbl },
                                                                            pubkeys_hex: vec![pk],
                                                                            backup_reserve_hex: Vec::new(),
                                                                        },
                                                                    });
                                                                });
                                                                raw_pk_input.set(String::new());
                                                            },
                                                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Add Raw Pubkey"
                                                        }
                                                    }
                                                }
                                            },

                                            AddCosignerMethod::PaperBackup => rsx! {
                                                div { class: "space-y-3",
                                                    if let (Some(paper), Some(mnem)) = (
                                                        pending_paper.read().clone(),
                                                        backup_mnemonic.read().as_ref().map(|z| z.as_str().to_string()),
                                                    ) {
                                                        {
                                                            let words: Vec<String> = mnem.split_whitespace().map(str::to_string).collect();
                                                            let idx0 = paper.verify_word_indices[0];
                                                            let idx1 = paper.verify_word_indices[1];
                                                            let idx2 = paper.verify_word_indices[2];
                                                            rsx! {
                                                                div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2.5",
                                                                    div { class: "flex items-start gap-2 text-amber-950 dark:text-amber-100",
                                                                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                                                        div { class: "space-y-0.5",
                                                                            p { class: "font-semibold",
                                                                                "Write Down These 24 Paper-Backup Words Offline (Shown Once!)"
                                                                            }
                                                                            p { class: "text-[11px] opacity-90",
                                                                                "This ephemeral backup key is NEVER saved on disk or synced to Nostr. Never screenshot or store it in cloud notes."
                                                                            }
                                                                        }
                                                                    }

                                                                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-1.5 font-mono text-[11px]",
                                                                        for (i, w) in words.iter().enumerate() {
                                                                            div {
                                                                                key: "pw-{i}",
                                                                                class: "px-2 py-1 rounded-lg border border-border bg-background flex items-center gap-1.5",
                                                                                span { class: "text-muted-foreground text-[10px] w-4 text-right", "{i + 1}." }
                                                                                span { class: "font-semibold text-foreground", "{w}" }
                                                                            }
                                                                        }
                                                                    }

                                                                    div { class: "flex flex-wrap items-center gap-2",
                                                                        button {
                                                                            r#type: "button",
                                                                            class: if *backup_copied.read() {
                                                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-emerald-600 text-white text-[11px] font-semibold cursor-pointer"
                                                                            } else {
                                                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-[11px] font-semibold cursor-pointer"
                                                                            },
                                                                            onclick: move |_| {
                                                                                if let Some(m) = backup_mnemonic.peek().as_ref() {
                                                                                    let secret = Zeroizing::new(m.as_str().to_string());
                                                                                    spawn(async move {
                                                                                        if crate::platform::clipboard::copy_to_clipboard(secret.as_str()).await.is_ok() {
                                                                                            backup_copied.set(true);
                                                                                        }
                                                                                    });
                                                                                }
                                                                            },
                                                                            KeyIcon { class: "w-3 h-3".to_string() }
                                                                            if *backup_copied.read() { "Copied 24 Words" } else { "Copy 24 Words" }
                                                                        }

                                                                        if !cfg!(feature = "mobile_platform") {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-[11px] font-semibold cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    if let Some(m) = backup_mnemonic.peek().as_ref() {
                                                                                        let sheet = Zeroizing::new(format!(
                                                                                            "Scruple Multisig Offline Paper Backup\nVault: {}\nLabel: {}\nSQIsign Pubkey #0: {}\n\n24-Word BIP-39 Recovery Phrase:\n{}\n",
                                                                                            vault_name.peek(),
                                                                                            paper.label,
                                                                                            paper.pubkey_hex,
                                                                                            m.as_str()
                                                                                        ));
                                                                                        match crate::platform::download::save_private_file(
                                                                                            "scruple-multisig-paper-backup.txt",
                                                                                            sheet.as_str(),
                                                                                            "text/plain",
                                                                                        ) {
                                                                                            Ok(()) => backup_file_msg.set(Some(Ok("Saved private paper-backup sheet (0600 on desktop).".to_string()))),
                                                                                            Err(e) => backup_file_msg.set(Some(Err(e))),
                                                                                        }
                                                                                    }
                                                                                },
                                                                                DownloadIcon { class: "w-3 h-3".to_string() }
                                                                                "Save Private Backup Sheet"
                                                                            }
                                                                        }
                                                                    }

                                                                    if let Some(ref fm) = *backup_file_msg.read() {
                                                                        match fm {
                                                                            Ok(ok) => rsx! { p { class: "text-[11px] text-emerald-700 dark:text-emerald-300", "{ok}" } },
                                                                            Err(err) => rsx! { p { class: "text-[11px] text-destructive", "{err}" } },
                                                                        }
                                                                    }

                                                                    // Mandatory 3-word confirmation quiz
                                                                    div { class: "pt-2 border-t border-amber-500/30 space-y-2",
                                                                        p { class: "font-semibold text-foreground",
                                                                            "Confirm Your Paper Backup (Enter Words #{idx0}, #{idx1}, #{idx2}):"
                                                                        }
                                                                        div { class: "grid grid-cols-3 gap-2",
                                                                            input {
                                                                                r#type: "text",
                                                                                autocomplete: "off",
                                                                                class: "px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs text-foreground",
                                                                                placeholder: "Word #{idx0}",
                                                                                value: "{quiz_w0.read()}",
                                                                                oninput: move |evt| quiz_w0.set(evt.value()),
                                                                            }
                                                                            input {
                                                                                r#type: "text",
                                                                                autocomplete: "off",
                                                                                class: "px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs text-foreground",
                                                                                placeholder: "Word #{idx1}",
                                                                                value: "{quiz_w1.read()}",
                                                                                oninput: move |evt| quiz_w1.set(evt.value()),
                                                                            }
                                                                            input {
                                                                                r#type: "text",
                                                                                autocomplete: "off",
                                                                                class: "px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-xs text-foreground",
                                                                                placeholder: "Word #{idx2}",
                                                                                value: "{quiz_w2.read()}",
                                                                                oninput: move |evt| quiz_w2.set(evt.value()),
                                                                            }
                                                                        }
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: !paper_quiz_ok,
                                                                            class: "w-full py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let current_paper = pending_paper.peek().clone();
                                                                                if let Some(p) = current_paper {
                                                                                    cosigners.with_mut(|list| {
                                                                                        list.push(WizardCosignerEntry {
                                                                                            is_local: false,
                                                                                            ephemeral_backup_id: Some(p.backup_id.clone()),
                                                                                            preview_pk_hex: p.pubkey_hex.clone(),
                                                                                            input: CreateVaultCosignerInput {
                                                                                                role: CosignerRole::OfflineBackup,
                                                                                                label: p.label,
                                                                                                pubkeys_hex: p.pubkeys_hex,
                                                                                                backup_reserve_hex: p.backup_reserve_hex,
                                                                                            },
                                                                                        });
                                                                                    });
                                                                                    if let Ok(mut g) = backup_mnemonic.try_write() {
                                                                                        if let Some(ref mut s) = *g {
                                                                                            s.zeroize();
                                                                                        }
                                                                                        *g = None;
                                                                                    }
                                                                                    pending_paper.set(None);
                                                                                    quiz_w0.set(String::new());
                                                                                    quiz_w1.set(String::new());
                                                                                    quiz_w2.set(String::new());
                                                                                    backup_copied.set(false);
                                                                                    backup_file_msg.set(None);
                                                                                }
                                                                            },
                                                                            if paper_quiz_ok {
                                                                                "Confirm & Add Verified Paper Backup"
                                                                            } else {
                                                                                "Enter Matching Words #{idx0}, #{idx1}, #{idx2} to Continue"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        p { class: "text-muted-foreground leading-relaxed",
                                                            "Generate an air-gapped 24-word emergency paper backup cosigner (held strictly in volatile worker RAM until confirmed and scrubbed)."
                                                        }
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            input {
                                                                r#type: "text",
                                                                class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                                placeholder: "Paper Backup label (e.g. Safe Deposit Box)",
                                                                value: "{backup_label_input.read()}",
                                                                oninput: move |evt| backup_label_input.set(evt.value()),
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                disabled: *busy.read(),
                                                                class: "px-3.5 py-2 rounded-xl bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                onclick: move |_| {
                                                                    let acct = account_input.peek().trim().parse::<u32>().unwrap_or(0);
                                                                    let reserve = if pool_size > 1 { DEFAULT_MULTISIG_BACKUP_RESERVE } else { 0 };
                                                                    let lbl = backup_label_input.peek().trim().to_string();
                                                                    busy.set(true);
                                                                    error.set(None);
                                                                    spawn(async move {
                                                                        match scruple::generate_ephemeral_backup_key(acct, pool_size, reserve).await {
                                                                            Ok(sum) => {
                                                                                has_ephemeral_backup.set(true);
                                                                                if let Ok(mut g) = backup_mnemonic.try_write() {
                                                                                    if let Some(ref mut prev) = *g {
                                                                                        prev.zeroize();
                                                                                    }
                                                                                    *g = Some(Zeroizing::new(sum.mnemonic_phrase));
                                                                                }
                                                                                pending_paper.set(Some(PendingPaperBackup {
                                                                                    backup_id: sum.backup_id,
                                                                                    pubkey_hex: sum.pubkey_hex,
                                                                                    pubkeys_hex: sum.pubkeys_hex,
                                                                                    backup_reserve_hex: sum.backup_reserve_hex,
                                                                                    verify_word_indices: sum.verify_word_indices,
                                                                                    label: if lbl.is_empty() { "Paper Backup".to_string() } else { lbl },
                                                                                }));
                                                                                quiz_w0.set(String::new());
                                                                                quiz_w1.set(String::new());
                                                                                quiz_w2.set(String::new());
                                                                            }
                                                                            Err(e) => error.set(Some(e)),
                                                                        }
                                                                        busy.set(false);
                                                                    });
                                                                },
                                                                if *busy.read() { "Generating 24-Word Key…" } else { "Generate Paper Backup Key" }
                                                            }
                                                        }
                                                    }
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                        },

                        WizardStep::VerifyAndShare => rsx! {
                            if let Some(ref res) = *created_vault.read() {
                                {
                                    let bjson = res.backup_json.clone();
                                    let vname_dl = vault_name.read().clone();
                                    rsx! {
                                        div { class: "space-y-4 text-center",
                                            div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 font-semibold",
                                                CheckCircleIcon { class: "w-4 h-4".to_string() }
                                                "Multisig Vault Created & Saved"
                                            }

                                            div { class: "rounded-xl border border-teal-500/40 bg-teal-500/[0.08] p-3.5 space-y-1",
                                                div { class: "inline-flex items-center gap-1.5 text-[11px] font-semibold text-teal-800 dark:text-teal-200",
                                                    ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Vault Security Code — Compare Across Every Cosigner"
                                                }
                                                div { class: "text-2xl font-mono font-bold tracking-widest text-foreground",
                                                    "{res.security_code}"
                                                }
                                            }

                                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                                "Have every cosigner scan this compact xslms1:v: QR to import the vault, and verify their screen shows the identical Security Code above. Download the full .scruple-vault.json backup (zero private keys, preserves offline backup_reserve) for archival."
                                            }

                                            AnimatedXslmsQr {
                                                frames: final_qr_frames,
                                                full_payload: Some(res.compact_qr_raw.clone()),
                                            }

                                            div { class: "flex justify-center",
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-semibold cursor-pointer",
                                                    onclick: move |_| {
                                                        let safe: String = vname_dl
                                                            .chars()
                                                            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                                                            .collect();
                                                        let fname = format!("{safe}.scruple-vault.json");
                                                        match crate::platform::download::save_file(
                                                            &fname,
                                                            &bjson,
                                                            "application/json",
                                                        ) {
                                                            Ok(()) => download_msg.set(Some(Ok(format!("Saved {fname}.")))),
                                                            Err(e) => download_msg.set(Some(Err(e))),
                                                        }
                                                    },
                                                    DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Download Full .scruple-vault.json"
                                                }
                                            }
                                            if let Some(ref msg) = *download_msg.read() {
                                                match msg {
                                                    Ok(ok) => rsx! { p { class: "text-emerald-600 dark:text-emerald-400", "{ok}" } },
                                                    Err(err) => rsx! { p { class: "text-destructive break-words", "{err}" } },
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                    }

                    if let Some(ref err) = *error.read() {
                        p { class: "text-destructive break-words", "{err}" }
                    }
                }
            }
            ModalFooter {
                match *step.read() {
                    WizardStep::Configure => rsx! {
                        button {
                            r#type: "button",
                            disabled: *busy.read(),
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| close_and_scrub(),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: *busy.read() || !config_valid,
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                let name = vault_name.peek().trim().to_string();
                                let m = *threshold.peek();
                                let n = *total_keys.peek();
                                let role = *local_role.peek();
                                let lbl = local_label.peek().trim().to_string();
                                let clean_lbl = if lbl.is_empty() { "This Device".to_string() } else { lbl };
                                let acct = account_input.peek().trim().parse::<u32>().unwrap_or(0);
                                let psize = if *rotating_pool.peek() { DEFAULT_MULTISIG_POOL_SIZE } else { 1 };
                                busy.set(true);
                                error.set(None);
                                spawn(async move {
                                    match scruple::create_pairing_invite_qr(
                                        &name,
                                        m,
                                        n,
                                        role,
                                        &clean_lbl,
                                        acct,
                                        psize,
                                    )
                                    .await
                                    {
                                        Ok((raw, frames, summary)) => {
                                            let init_pk = summary.initiator_pubkey_hex.clone();
                                            invite_raw.set(raw);
                                            invite_frames.set(frames);
                                            invite_summary.set(Some(summary));
                                            // Local device uses empty `pubkeys_hex` so worker derives full pool automatically.
                                            cosigners.set(vec![WizardCosignerEntry {
                                                is_local: true,
                                                ephemeral_backup_id: None,
                                                preview_pk_hex: init_pk,
                                                input: CreateVaultCosignerInput {
                                                    role,
                                                    label: clean_lbl,
                                                    pubkeys_hex: Vec::new(),
                                                    backup_reserve_hex: Vec::new(),
                                                },
                                            }]);
                                            step.set(WizardStep::PairCosigners);
                                        }
                                        Err(e) => error.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            LockIcon { class: "w-3.5 h-3.5".to_string() }
                            if *busy.read() { "Generating Pairing Session…" } else { "Continue to Pair Cosigners" }
                        }
                    },

                    WizardStep::PairCosigners => rsx! {
                        button {
                            r#type: "button",
                            disabled: *busy.read(),
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                step.set(WizardStep::Configure);
                                error.set(None);
                            },
                            "Back"
                        }
                        button {
                            r#type: "button",
                            disabled: *busy.read() || remaining_slots != 0,
                            class: "px-4 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                let name = vault_name.peek().trim().to_string();
                                let m = *threshold.peek();
                                let acct = account_input.peek().trim().parse::<u32>().unwrap_or(0);
                                let psize = if *rotating_pool.peek() { DEFAULT_MULTISIG_POOL_SIZE } else { 1 };
                                let sid = invite_summary.peek().as_ref().map(|i| i.session_id_hex.clone());
                                let entries = cosigners.peek().clone();
                                let inputs: Vec<CreateVaultCosignerInput> = entries.iter().map(|e| e.input.clone()).collect();
                                let ephem_ids: Vec<String> = entries
                                    .iter()
                                    .filter_map(|e| e.ephemeral_backup_id.clone())
                                    .collect();
                                busy.set(true);
                                error.set(None);
                                spawn(async move {
                                    match scruple::create_multisig_vault(
                                        &name,
                                        m,
                                        acct,
                                        psize,
                                        sid.as_deref(),
                                        inputs,
                                        ephem_ids,
                                    )
                                    .await
                                    {
                                        Ok(res) => {
                                            let vid = res.vault_id.clone();
                                            final_qr_frames.set(res.compact_qr_frames.clone());
                                            created_vault.set(Some(res));
                                            has_ephemeral_backup.set(false);
                                            step.set(WizardStep::VerifyAndShare);
                                            on_created.call(vid);
                                        }
                                        Err(e) => error.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            if *busy.read() {
                                "Assembling & Verifying Vault…"
                            } else {
                                "Create {m_val}-of-{n_val} Vault"
                            }
                        }
                    },

                    WizardStep::VerifyAndShare => rsx! {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                            onclick: move |_| close_and_scrub(),
                            "Done"
                        }
                    },
                }
            }
        }

        if *camera_open.read() {
            QrLiveScanner {
                hint: "Point at cosigner xslms1:r:, xslms1:k:, or animated xslms1:c: QR".to_string(),
                on_scan: move |decoded: String| {
                    camera_open.set(false);
                    qr_paste.set(decoded.clone());
                    verify_and_add_qr(decoded);
                },
                on_close: move |_| camera_open.set(false),
            }
        }
    }
}
