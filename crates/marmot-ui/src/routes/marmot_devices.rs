//! Marmot Linked Devices, KeyPackage Management & 7-Emoji SAS Pairing
//! (`/marmot/devices`).

use dioxus::prelude::*;
use nostrblue_core::lifecycle::{
    ACTIVE_MARMOT_WORKSPACE, MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_PAIRING_STATUS,
    marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::auth_store;
use nostrblue_icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, KeyIcon, LockIcon, QrCodeIcon,
    RotateCwIcon, ShieldIcon, SpinnerIcon, XIcon,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

#[component]
pub fn MarmotDevices() -> Element {
    let toast = consume_toast();
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    let kp_ref = MARMOT_KEY_PACKAGE_REF.read().clone();
    let pairing_status = MARMOT_PAIRING_STATUS.read().clone();
    let device_groups: Vec<_> = MARMOT_GROUPS
        .read()
        .iter()
        .filter(|g| g.is_device_group)
        .cloned()
        .collect();

    let mut busy = use_signal(|| false);

    use_effect(move || {
        *ACTIVE_MARMOT_WORKSPACE.write() = true;
    });
    use_drop(move || {
        *ACTIVE_MARMOT_WORKSPACE.write() = false;
    });

    let active_device_group_id = device_groups.first().map(|g| g.mls_group_id_hex.clone());

    rsx! {
        div { class: "min-h-screen bg-background text-foreground pb-12",
            header { class: "sticky top-0 z-20 h-[52px] px-4 bg-background/85 backdrop-blur-md border-b border-border/70 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2.5",
                    Link {
                        to: route_paths::marmot(),
                        class: "p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "text-base font-bold", "Devices & KeyPackages" }
                }
            }

            if !is_auth {
                div { class: "max-w-xl mx-auto p-6 text-center text-sm text-muted-foreground",
                    "Sign in to manage Marmot KeyPackages and linked devices."
                }
            } else {
                div { class: "max-w-2xl mx-auto px-4 py-5 space-y-5",
                    // 1. KeyPackage Slot Status (kind 30443)
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                KeyIcon { class: "w-4 h-4 text-primary".to_string() }
                                h2 { class: "text-sm font-bold", "KeyPackage Slots (kind 30443)" }
                            }
                            if kp_ref.is_some() {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                    CheckCircleIcon { class: "w-3 h-3".to_string() }
                                    "Published"
                                }
                            } else {
                                span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                    "Not Published"
                                }
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Publishes dual ciphersuite KeyPackages to your NIP-65 write relays so peers on any MDK client can invite you to both post-quantum and classical groups."
                        }
                        div { class: "flex items-center gap-2 flex-wrap",
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-mono font-semibold",
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                "0x0020 (X-Wing + ML-DSA-44)"
                            }
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-muted text-foreground text-[11px] font-mono font-medium",
                                LockIcon { class: "w-3 h-3".to_string() }
                                "0x0001 (X25519 + Ed25519)"
                            }
                        }
                        if let Some(ref kp) = kp_ref {
                            div { class: "rounded-xl bg-muted/50 border border-border/60 p-2.5 space-y-0.5",
                                span { class: "text-[10px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                    "Active KeyPackage Ref"
                                }
                                code { class: "text-[11px] font-mono break-all text-foreground", "{kp}" }
                            }
                        }
                        div { class: "flex items-center gap-2 pt-1",
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    if *busy.peek() {
                                        return;
                                    }
                                    busy.set(true);
                                    let toast = toast;
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.publish_own_key_package().await {
                                                Ok(_) => toast.success("KeyPackages published".to_string(), ToastOptions::new()),
                                                Err(e) => toast.error(format!("Publish failed: {e}"), ToastOptions::new()),
                                            }
                                        }
                                        busy.set(false);
                                    });
                                },
                                if *busy.read() {
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                } else {
                                    KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "Publish KeyPackages"
                            }
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    if *busy.peek() {
                                        return;
                                    }
                                    busy.set(true);
                                    let toast = toast;
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.rotate_key_package().await {
                                                Ok(_) => toast.success("KeyPackages rotated".to_string(), ToastOptions::new()),
                                                Err(e) => toast.error(format!("Rotation failed: {e}"), ToastOptions::new()),
                                            }
                                        }
                                        busy.set(false);
                                    });
                                },
                                RotateCwIcon { class: "w-3.5 h-3.5".to_string() }
                                "Rotate Now"
                            }
                        }
                    }

                    // 2. 7-Emoji SAS Device Pairing (`marmot-pairing`)
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                        div { class: "flex items-center gap-2",
                            QrCodeIcon { class: "w-4 h-4 text-primary".to_string() }
                            h2 { class: "text-sm font-bold", "Link Another Device (SAS Pairing)" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Pair another device signed into your Nostr identity over NIP-59 (kinds 452–456). Verify that all 7 emojis match on both devices before confirming."
                        }

                        if let Some(ref st) = pairing_status {
                            {
                                let phase_label = match st.phase.as_str() {
                                    "awaiting_answer" => "Waiting for existing device",
                                    "requested" => "Incoming link request",
                                    "answered" => "Answered — waiting for SAS code",
                                    "comparing" => "Compare 7-emoji code",
                                    "peer_confirmed" => "Other device confirmed — confirm match",
                                    "waiting_for_peer_confirm" => "Confirmed — waiting for other device",
                                    "awaiting_new_device_confirm" => "Confirmed — waiting for new device",
                                    "linked" => "Linked",
                                    "ended" => "Session ended",
                                    other => other,
                                };
                                let can_confirm_sas = !st.sas_emojis.is_empty()
                                    && matches!(st.phase.as_str(), "comparing" | "peer_confirmed");
                                rsx! {
                                    div { class: "rounded-xl border border-primary/40 bg-primary/5 p-3.5 space-y-3",
                                        div { class: "flex items-center justify-between text-xs",
                                            span { class: "font-semibold text-foreground", "Role: {st.role}" }
                                            span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary font-semibold",
                                                "{phase_label}"
                                            }
                                        }
                                        if st.competing_requests {
                                            div { class: "rounded-xl bg-amber-500/12 border border-amber-500/30 p-2.5 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                span { "Multiple device pairing requests detected simultaneously. Cancel unless you initiated all of them." }
                                            }
                                        }
                                        if !st.sas_emojis.is_empty() {
                                            div { class: "space-y-1.5",
                                                p { class: "text-[11px] font-semibold text-muted-foreground",
                                                    "Verify these 7 emojis match your other device:"
                                                }
                                                div { class: "grid grid-cols-7 gap-1.5 text-center",
                                                    for (idx, sas) in st.sas_emojis.iter().enumerate() {
                                                        div {
                                                            key: "sas-{idx}",
                                                            class: "rounded-xl bg-background border border-border p-2 space-y-0.5",
                                                            div { class: "text-xl leading-none", "{sas.symbol}" }
                                                            div { class: "text-[9px] text-muted-foreground truncate", "{sas.description}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if st.phase == "linked" {
                                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 font-medium",
                                                "SAS verified and device link committed. Your new device will join the encrypted device group automatically."
                                            }
                                        }
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            if st.phase.eq_ignore_ascii_case("requested") {
                                                button {
                                                    r#type: "button",
                                                    disabled: *busy.read(),
                                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                                    onclick: move |_| {
                                                        busy.set(true);
                                                        let toast = toast;
                                                        spawn(async move {
                                                            if let Some(port) = marmot_ui_port()
                                                                && let Err(e) = port.pairing_answer_existing_device().await
                                                            {
                                                                toast.error(format!("Answer failed: {e}"), ToastOptions::new());
                                                            }
                                                            busy.set(false);
                                                        });
                                                    },
                                                    "Answer Request"
                                                }
                                            }
                                            if can_confirm_sas {
                                                button {
                                                    r#type: "button",
                                                    disabled: *busy.read(),
                                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 text-white text-xs font-semibold cursor-pointer",
                                                    onclick: {
                                                        let dgid = active_device_group_id.clone();
                                                        move |_| {
                                                            let dgid = dgid.clone();
                                                            let toast = toast;
                                                            busy.set(true);
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port.pairing_confirm_sas(dgid).await {
                                                                        Ok(_) => toast.success("SAS confirmed".to_string(), ToastOptions::new()),
                                                                        Err(e) => toast.error(format!("Confirm failed: {e}"), ToastOptions::new()),
                                                                    }
                                                                }
                                                                busy.set(false);
                                                            });
                                                        }
                                                    },
                                                    CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Confirm 7 Emojis Match"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: *busy.read(),
                                                class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                                onclick: move |_| {
                                                    busy.set(true);
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port() {
                                                            let _ = port.pairing_cancel().await;
                                                        }
                                                        busy.set(false);
                                                    });
                                                },
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                                if matches!(st.phase.as_str(), "linked" | "ended") { "Dismiss" } else { "Cancel" }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        busy.set(true);
                                        let toast = toast;
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.pairing_start_new_device().await {
                                                    Ok(_) => toast.info("Pairing request broadcast to your inbox".to_string(), ToastOptions::new()),
                                                    Err(e) => toast.error(format!("Start pairing failed: {e}"), ToastOptions::new()),
                                                }
                                            }
                                            busy.set(false);
                                        });
                                    },
                                    "Request Link (This is New Device)"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        busy.set(true);
                                        let toast = toast;
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.pairing_answer_existing_device().await {
                                                    Ok(_) => toast.info("Answered incoming pairing request".to_string(), ToastOptions::new()),
                                                    Err(e) => toast.error(format!("No incoming request yet: {e}"), ToastOptions::new()),
                                                }
                                            }
                                            busy.set(false);
                                        });
                                    },
                                    "Approve Incoming Request"
                                }
                            }
                        }
                    }

                    // 3. Linked Device Roster (`is_device_group == true`)
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-2.5",
                        h2 { class: "text-sm font-bold", "Linked Device Sync Groups ({device_groups.len()})" }
                        if device_groups.is_empty() {
                            p { class: "text-xs text-muted-foreground",
                                "No multi-device sync group active yet. Link another device above to automatically admit sibling Welcomes (kinds 459–461) and sync encrypted history."
                            }
                        } else {
                            div { class: "space-y-2",
                                for dg in device_groups {
                                    div {
                                        key: "dg-{dg.mls_group_id_hex}",
                                        class: "rounded-xl border border-border/70 bg-background p-3 flex items-center justify-between gap-2",
                                        div { class: "min-w-0",
                                            p { class: "text-xs font-semibold text-foreground truncate",
                                                if dg.name.is_empty() { "Account Device Group" } else { "{dg.name}" }
                                            }
                                            p { class: "text-[11px] text-muted-foreground font-mono truncate",
                                                "Epoch {dg.epoch} · {dg.member_device_counts.iter().map(|(_, c)| *c).sum::<u32>().max(1)} linked leaves"
                                            }
                                        }
                                        if dg.is_post_quantum {
                                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                "PQ"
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
