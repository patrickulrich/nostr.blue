//! Marmot Linked Devices, KeyPackage Management, Peer PQ Key Pinning &
//! 7-Emoji SAS Pairing (`/marmot/devices`).

use dioxus::prelude::*;
use nostrblue_core::hooks::use_stale_guard;
use nostrblue_core::lifecycle::{
    MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_PAIRING_STATUS, MARMOT_PEER_PQ_ALERTS,
    marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::{auth_store, nostr_client, relay};
use nostrblue_icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, KeyIcon, LockIcon, QrCodeIcon,
    RefreshIcon, RotateCwIcon, ShieldIcon, SpinnerIcon, TrashIcon, XIcon,
};
use nostrblue_platform::timestamp::now_secs;
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, MarmotLinkedDeviceInfo,
    MarmotOwnedKeyPackageHealth,
};
use nostrblue_shared_ui::components::ConfirmModal;
use nostrblue_ui::toast::{ToastOptions, consume_toast};

fn format_expiry_remaining(expiry_secs: u64, now: u64) -> String {
    if expiry_secs <= now {
        return "Expired".to_string();
    }
    let rem = expiry_secs.saturating_sub(now);
    let days = rem / 86_400;
    let hours = (rem % 86_400) / 3_600;
    if days > 0 {
        format!("{days}d {hours}h remaining")
    } else if hours > 0 {
        format!("{hours}h remaining")
    } else {
        format!("{}m remaining", (rem / 60).max(1))
    }
}

#[component]
pub fn MarmotDevices() -> Element {
    let toast = consume_toast();
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    let auth_pk = auth_store::AUTH_STATE.read().pubkey.clone().unwrap_or_default();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let kp_ref = MARMOT_KEY_PACKAGE_REF.read().clone();
    let pairing_status = MARMOT_PAIRING_STATUS.read().clone();
    let pq_alerts = MARMOT_PEER_PQ_ALERTS.read().clone();
    let device_groups: Vec<_> = MARMOT_GROUPS
        .read()
        .iter()
        .filter(|g| g.is_device_group)
        .cloned()
        .collect();

    let mut busy = use_signal(|| false);
    let mut checking_requests = use_signal(|| false);
    let mut kp_health: Signal<Option<MarmotOwnedKeyPackageHealth>> = use_signal(|| None);
    let mut linked_devices: Signal<Vec<MarmotLinkedDeviceInfo>> = use_signal(Vec::new);
    let mut loading_details = use_signal(|| false);
    let mut reload_trigger = use_signal(|| 0u64);
    type EditingSlotTuple = (String, String, String, bool, bool);
    let mut editing_slot: Signal<Option<EditingSlotTuple>> = use_signal(|| None);
    let mut pending_unlink: Signal<Option<(String, String, String)>> = use_signal(|| None);
    let init_stale = use_stale_guard();

    let active_device_group_id = device_groups.first().map(|g| g.mls_group_id_hex.clone());
    let dg_count = device_groups.len();
    let dg_epoch = device_groups.first().map(|g| g.epoch).unwrap_or(0);

    // Initialize Marmot engine on deep-link mount once signer & user relays are
    // ready (`P2-39`), then hydrate KeyPackage health, linked devices, and PQ alerts.
    use_effect(use_reactive(
        &(
            is_auth,
            has_signer,
            relays_applied,
            auth_pk,
            dg_count,
            dg_epoch,
            *reload_trigger.read(),
        ),
        move |(authed, signer_ready, relays_ready, _, _, _, _)| {
            if !authed {
                kp_health.set(None);
                linked_devices.set(Vec::new());
                loading_details.set(false);
                return;
            }
            if !signer_ready || !relays_ready {
                loading_details.set(true);
                return;
            }
            let stamp = init_stale.bump();
            loading_details.set(true);
            spawn(async move {
                if let Some(port) = marmot_ui_port() {
                    let _ = port.ensure_initialized().await;
                    let health = port.check_own_key_package_health().await.ok();
                    let devices = port.list_linked_devices().await.unwrap_or_default();
                    let _ = port.list_peer_pq_key_alerts().await;
                    if !init_stale.is_stale(stamp) {
                        kp_health.set(health);
                        linked_devices.set(devices);
                        loading_details.set(false);
                    }
                } else if !init_stale.is_stale(stamp) {
                    loading_details.set(false);
                }
            });
        },
    ));

    let health_snap = kp_health.read().clone();
    let devices_snap = linked_devices.read().clone();
    let now = now_secs();

    rsx! {
        div { class: "min-h-screen bg-background text-foreground pb-12",
            header { class: "sticky top-0 z-20 h-[calc(52px+var(--safe-area-top))] lg:h-[52px] pt-safe-top lg:pt-0 px-4 bg-background/85 backdrop-blur-md border-b border-border/70 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2.5",
                    Link {
                        to: route_paths::marmot(),
                        class: "p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "text-base font-bold", "Devices & KeyPackages" }
                }
                if is_auth {
                    button {
                        r#type: "button",
                        disabled: *loading_details.read(),
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            let next = reload_trigger.peek().wrapping_add(1);
                            reload_trigger.set(next);
                        },
                        RefreshIcon {
                            class: if *loading_details.read() {
                                "w-3.5 h-3.5 animate-spin".to_string()
                            } else {
                                "w-3.5 h-3.5".to_string()
                            },
                        }
                        "Refresh"
                    }
                }
            }

            if !is_auth {
                div { class: "max-w-xl mx-auto p-6 text-center text-sm text-muted-foreground",
                    "Sign in to manage Marmot KeyPackages and linked devices."
                }
            } else {
                div { class: "max-w-2xl mx-auto px-4 py-5 space-y-5",
                    // 1. KeyPackage Slot Status (kind 30443) + Real Health Metrics
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                KeyIcon { class: "w-4 h-4 text-primary".to_string() }
                                h2 { class: "text-sm font-bold", "KeyPackage Slots (kind 30443)" }
                            }
                            if let Some(ref h) = health_snap {
                                if h.needs_rotation {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                        AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                        "Rotation Due"
                                    }
                                } else if h.primary_kp_ref_hex.is_some() {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                        CheckCircleIcon { class: "w-3 h-3".to_string() }
                                        "Healthy"
                                    }
                                } else {
                                    span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                        "Not Published"
                                    }
                                }
                            } else if kp_ref.is_some() {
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
                            {
                                let has_pq = health_snap
                                    .as_ref()
                                    .is_some_and(|h| {
                                        h.secondary_kp_ref_hex.is_some()
                                            || h.owned_packages
                                                .iter()
                                                .any(|p| p.ciphersuite == CIPHERSUITE_PQ_0X0020)
                                    });
                                let has_classical = health_snap
                                    .as_ref()
                                    .is_some_and(|h| {
                                        h.primary_kp_ref_hex.is_some()
                                            || h.owned_packages
                                                .iter()
                                                .any(|p| p.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
                                    });
                                rsx! {
                                    span {
                                        title: "MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44",
                                        class: if has_pq {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-mono font-semibold"
                                        } else {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-muted text-muted-foreground text-[11px] font-mono font-medium"
                                        },
                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                        "0x0020 (MLKEM768-X25519 + ChaCha20 + SHA-384 + ML-DSA-44)"
                                    }
                                    span {
                                        title: "MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519",
                                        class: if has_classical {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-mono font-semibold"
                                        } else {
                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-muted text-muted-foreground text-[11px] font-mono font-medium"
                                        },
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        "0x0001 (X25519 + AES128-GCM + SHA-256 + Ed25519)"
                                    }
                                }
                            }
                        }
                        if let Some(ref h) = health_snap {
                            div { class: "rounded-xl bg-muted/50 border border-border/60 p-2.5 space-y-1.5 text-[11px]",
                                div { class: "flex items-center justify-between gap-2 text-muted-foreground",
                                    span { "Owned valid slots: {h.owned_packages.len()}" }
                                    if let Some(exp) = h.soonest_expiry_secs {
                                        span { class: "font-mono text-foreground",
                                            "Soonest expiry: {format_expiry_remaining(exp, now)}"
                                        }
                                    }
                                }
                                if let Some(ref primary) = h.primary_kp_ref_hex {
                                    div { class: "space-y-0.5",
                                        span { class: "text-[10px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                            "Primary 0x0001 KeyPackage Ref"
                                        }
                                        code { class: "text-[10px] font-mono break-all text-foreground", "{primary}" }
                                    }
                                }
                                if let Some(ref secondary) = h.secondary_kp_ref_hex {
                                    div { class: "space-y-0.5",
                                        span { class: "text-[10px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                            "Post-Quantum 0x0020 KeyPackage Ref"
                                        }
                                        code { class: "text-[10px] font-mono break-all text-foreground", "{secondary}" }
                                    }
                                }
                            }
                        } else if let Some(ref kp) = kp_ref {
                            div { class: "rounded-xl bg-muted/50 border border-border/60 p-2.5 space-y-0.5",
                                span { class: "text-[10px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                    "Active KeyPackage Ref"
                                }
                                code { class: "text-[11px] font-mono break-all text-foreground", "{kp}" }
                            }
                        }
                        div { class: "flex items-center gap-2 pt-1 flex-wrap",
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
                                                Ok(_) => {
                                                    toast.success("KeyPackages published".to_string(), ToastOptions::new());
                                                    let next = reload_trigger.peek().wrapping_add(1);
                                                    reload_trigger.set(next);
                                                }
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
                                                Ok(_) => {
                                                    toast.success("KeyPackages rotated".to_string(), ToastOptions::new());
                                                    let next = reload_trigger.peek().wrapping_add(1);
                                                    reload_trigger.set(next);
                                                }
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
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                QrCodeIcon { class: "w-4 h-4 text-primary".to_string() }
                                h2 { class: "text-sm font-bold", "Link Another Device (SAS Pairing)" }
                            }
                            button {
                                r#type: "button",
                                disabled: *checking_requests.read() || *busy.read(),
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    if *checking_requests.peek() || *busy.peek() {
                                        return;
                                    }
                                    checking_requests.set(true);
                                    let toast = toast;
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.sync_welcomes_and_messages().await {
                                                Ok(n) => {
                                                    if n > 0 {
                                                        toast.success(
                                                            format!("Synced {n} inbox update(s)"),
                                                            ToastOptions::new(),
                                                        );
                                                    } else {
                                                        toast.info(
                                                            "Inbox checked — no new pairing requests yet".to_string(),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                    let next = reload_trigger.peek().wrapping_add(1);
                                                    reload_trigger.set(next);
                                                }
                                                Err(e) => toast.error(
                                                    format!("Sync failed: {e}"),
                                                    ToastOptions::new(),
                                                ),
                                            }
                                        }
                                        checking_requests.set(false);
                                    });
                                },
                                if *checking_requests.read() {
                                    SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                } else {
                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                }
                                "Check for Requests"
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Pair another device signed into your Nostr identity over NIP-59 (kinds 452–456). Start on the new device, tap \"Check for Requests\" on your existing device, and verify all 7 emojis match on both screens."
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
                                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                    onclick: move |_| {
                                                        if *busy.peek() {
                                                            return;
                                                        }
                                                        busy.set(true);
                                                        let toast = toast;
                                                        spawn(async move {
                                                            if let Some(port) = marmot_ui_port() {
                                                                match port.pairing_answer_existing_device().await {
                                                                    Ok(_) => toast.info(
                                                                        "Answered incoming pairing request".to_string(),
                                                                        ToastOptions::new(),
                                                                    ),
                                                                    Err(e) => toast.error(
                                                                        format!("Answer failed: {e}"),
                                                                        ToastOptions::new(),
                                                                    ),
                                                                }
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
                                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 text-white text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                    onclick: {
                                                        let dgid = active_device_group_id.clone();
                                                        move |_| {
                                                            if *busy.peek() {
                                                                return;
                                                            }
                                                            let dgid = dgid.clone();
                                                            let toast = toast;
                                                            busy.set(true);
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port.pairing_confirm_sas(dgid).await {
                                                                        Ok(_) => {
                                                                            toast.success("SAS confirmed".to_string(), ToastOptions::new());
                                                                            let next = reload_trigger.peek().wrapping_add(1);
                                                                            reload_trigger.set(next);
                                                                        }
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
                                                class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                                onclick: move |_| {
                                                    if *busy.peek() {
                                                        return;
                                                    }
                                                    busy.set(true);
                                                    let toast = toast;
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port()
                                                            && let Err(e) = port.pairing_cancel().await
                                                        {
                                                            toast.error(
                                                                format!("Cancel pairing failed: {e}"),
                                                                ToastOptions::new(),
                                                            );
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
                                        if *busy.peek() {
                                            return;
                                        }
                                        busy.set(true);
                                        let toast = toast;
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.pairing_start_new_device().await {
                                                    Ok(_) => toast.info(
                                                        "Pairing request broadcast to your inbox".to_string(),
                                                        ToastOptions::new(),
                                                    ),
                                                    Err(e) => toast.error(
                                                        format!("Start pairing failed: {e}"),
                                                        ToastOptions::new(),
                                                    ),
                                                }
                                            }
                                            busy.set(false);
                                        });
                                    },
                                    "Request Link (This is New Device)"
                                }
                            }
                        }
                    }

                    // 3. Linked Device Roster (`0x800e` DeviceRosterV1)
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-bold",
                                "Linked Devices ({devices_snap.len()})"
                            }
                            if let Some(dg) = device_groups.first() {
                                div { class: "flex items-center gap-1.5",
                                    span { class: "text-[11px] font-mono text-muted-foreground",
                                        "Epoch {dg.epoch}"
                                    }
                                    if dg.shows_post_quantum_badge() {
                                        span {
                                            title: "MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44",
                                            class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                            "PQ"
                                        }
                                    }
                                }
                            }
                        }
                        if devices_snap.is_empty() && device_groups.is_empty() {
                            p { class: "text-xs text-muted-foreground",
                                "No multi-device sync group active yet. Link another device above to automatically admit sibling Welcomes (kinds 459–461) and include linked devices in new encrypted chats."
                            }
                        } else if devices_snap.is_empty() {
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
                                        if dg.shows_post_quantum_badge() {
                                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                "PQ"
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "space-y-2",
                                for dev in devices_snap {
                                    {
                                        let slot = dev.slot_id_hex.clone();
                                        let dg_id = dev.device_group_id_hex.clone();
                                        let short_slot: String = slot.chars().take(12).collect();
                                        let is_editing = editing_slot
                                            .read()
                                            .as_ref()
                                            .is_some_and(|(_, s, _, _, _)| s == &slot);
                                        let label_init = dev.label.clone();
                                        let add_all_init = dev.add_to_all_chats;
                                        let bring_hist = dev.bring_history;
                                        let keep_inactive = dev.keep_while_inactive;
                                        rsx! {
                                            div {
                                                key: "dev-{slot}",
                                                class: "rounded-xl border border-border/70 bg-background p-3 space-y-2",
                                                div { class: "flex items-start justify-between gap-2",
                                                    div { class: "min-w-0 space-y-0.5",
                                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                                            span { class: "text-xs font-semibold text-foreground truncate",
                                                                if dev.label.is_empty() { "Linked Device" } else { "{dev.label}" }
                                                            }
                                                            if dev.is_self {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-primary/15 text-primary text-[10px] font-semibold",
                                                                    "This device"
                                                                }
                                                            }
                                                            span { class: "px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium",
                                                                "{dev.status}"
                                                            }
                                                        }
                                                        p { class: "text-[11px] text-muted-foreground font-mono truncate",
                                                            "Slot {short_slot}… · {dev.client} ({dev.platform})"
                                                        }
                                                        p { class: "text-[10px] text-muted-foreground",
                                                            if dev.add_to_all_chats {
                                                                "Auto-join new chats: On"
                                                            } else {
                                                                "Auto-join new chats: Off"
                                                            }
                                                            " · "
                                                            if dev.bring_history {
                                                                "History sync (kind 473): On"
                                                            } else {
                                                                "History sync (kind 473): Off"
                                                            }
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1 shrink-0",
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read(),
                                                            class: "px-2 py-1 rounded-lg border border-border bg-card hover:bg-accent text-[11px] font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                                            onclick: {
                                                                let dg_e = dg_id.clone();
                                                                let sl_e = slot.clone();
                                                                let lb_e = label_init.clone();
                                                                move |_| {
                                                                    if is_editing {
                                                                        editing_slot.set(None);
                                                                    } else {
                                                                        editing_slot.set(Some((
                                                                            dg_e.clone(),
                                                                            sl_e.clone(),
                                                                            lb_e.clone(),
                                                                            add_all_init,
                                                                            bring_hist,
                                                                        )));
                                                                    }
                                                                }
                                                            },
                                                            if is_editing { "Close" } else { "Edit" }
                                                        }
                                                        if !dev.is_self {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *busy.read(),
                                                                title: "Unlink device",
                                                                class: "p-1.5 rounded-lg hover:bg-destructive/15 text-muted-foreground hover:text-destructive disabled:opacity-50 cursor-pointer",
                                                                onclick: {
                                                                    let dg_u = dg_id.clone();
                                                                    let sl_u = slot.clone();
                                                                    let lb_u = if dev.label.is_empty() {
                                                                        "Linked Device".to_string()
                                                                    } else {
                                                                        dev.label.clone()
                                                                    };
                                                                    move |_| {
                                                                        pending_unlink.set(Some((
                                                                            dg_u.clone(),
                                                                            sl_u.clone(),
                                                                            lb_u.clone(),
                                                                        )));
                                                                    }
                                                                },
                                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                                if is_editing
                                                    && let Some((_, _, ed_label, ed_add_all, ed_bring_hist)) =
                                                        editing_slot.read().clone()
                                                {
                                                    div { class: "pt-2 border-t border-border/60 space-y-2",
                                                        input {
                                                            r#type: "text",
                                                            value: "{ed_label}",
                                                            placeholder: "Device name",
                                                            class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-card text-xs text-foreground",
                                                            oninput: move |e| {
                                                                let next = editing_slot.peek().clone().map(|(dg, sl, _, aa, bh)| (dg, sl, e.value(), aa, bh));
                                                                editing_slot.set(next);
                                                            },
                                                        }
                                                        label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: ed_add_all,
                                                                onchange: move |e| {
                                                                    let checked = e.checked();
                                                                    let next = editing_slot.peek().clone().map(|(dg, sl, lb, _, bh)| (dg, sl, lb, checked, bh));
                                                                    editing_slot.set(next);
                                                                },
                                                            }
                                                            span { "Automatically include this device in newly created chats" }
                                                        }
                                                        label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: ed_bring_hist,
                                                                onchange: move |e| {
                                                                    let checked = e.checked();
                                                                    let next = editing_slot.peek().clone().map(|(dg, sl, lb, aa, _)| (dg, sl, lb, aa, checked));
                                                                    editing_slot.set(next);
                                                                },
                                                            }
                                                            span { "Bring encrypted chat history to this device (kind 473)" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read(),
                                                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                if *busy.peek() {
                                                                    return;
                                                                }
                                                                let Some((dg, sl, lb, aa, bh)) = editing_slot.peek().clone() else {
                                                                    return;
                                                                };
                                                                busy.set(true);
                                                                let toast = toast;
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port
                                                                            .update_linked_device_entry(
                                                                                dg,
                                                                                sl,
                                                                                lb,
                                                                                aa,
                                                                                bh,
                                                                                keep_inactive,
                                                                            )
                                                                            .await
                                                                        {
                                                                            Ok(()) => {
                                                                                editing_slot.set(None);
                                                                                toast.success(
                                                                                    if bh {
                                                                                        "Device settings saved — syncing encrypted chat history (kind 473)".to_string()
                                                                                    } else {
                                                                                        "Device settings updated".to_string()
                                                                                    },
                                                                                    ToastOptions::new(),
                                                                                );
                                                                                let next = reload_trigger.peek().wrapping_add(1);
                                                                                reload_trigger.set(next);
                                                                            }
                                                                            Err(e) => toast.error(
                                                                                format!("Update failed: {e}"),
                                                                                ToastOptions::new(),
                                                                            ),
                                                                        }
                                                                    }
                                                                    busy.set(false);
                                                                });
                                                            },
                                                            "Save Device"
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

                    // 4. Peer Post-Quantum Identity Key (`0x8011`) Security Alerts
                    if !pq_alerts.is_empty() {
                        section { class: "rounded-2xl border border-amber-500/40 bg-amber-500/8 p-4 space-y-3",
                            div { class: "flex items-center gap-2 text-amber-700 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                h2 { class: "text-sm font-bold",
                                    "Peer Post-Quantum Identity Alerts ({pq_alerts.len()})"
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                "One or more peers presented a different or missing 0x8011 ML-DSA-44 post-quantum identity key compared to their previously pinned key. Verify out-of-band before confirming."
                            }
                            div { class: "space-y-2",
                                for (idx, alert) in pq_alerts.iter().enumerate() {
                                    {
                                        let acc = alert.account_id_hex.clone();
                                        let obs = alert.observed_pq_key_hash_hex.clone();
                                        let acc_confirm = acc.clone();
                                        let obs_confirm = obs.clone();
                                        let acc_dismiss = acc.clone();
                                        let obs_dismiss = obs.clone();
                                        let obs_short = obs
                                            .as_deref()
                                            .map(|h| format!("{}…", &h[..h.len().min(16)]))
                                            .unwrap_or_else(|| "missing 0x8011 (downgrade)".to_string());
                                        let pin_short = alert
                                            .pinned_pq_key_hash_hex
                                            .as_deref()
                                            .map(|h| format!("{}…", &h[..h.len().min(16)]))
                                            .unwrap_or_else(|| "none".to_string());
                                        rsx! {
                                            div {
                                                key: "pq-alert-{idx}-{acc}",
                                                class: "rounded-xl border border-border bg-background p-3 space-y-2",
                                                div { class: "text-xs space-y-0.5",
                                                    p { class: "font-semibold text-foreground",
                                                        "Peer: {truncate_pubkey(&acc)}"
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground font-mono",
                                                        "Pinned: {pin_short} · Observed: {obs_short}"
                                                    }
                                                }
                                                div { class: "flex items-center gap-2",
                                                    button {
                                                        r#type: "button",
                                                        disabled: *busy.read(),
                                                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                        onclick: move |_| {
                                                            if *busy.peek() {
                                                                return;
                                                            }
                                                            let acc = acc_confirm.clone();
                                                            let obs = obs_confirm.clone();
                                                            let toast = toast;
                                                            busy.set(true);
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port.confirm_peer_pq_key(acc, obs).await {
                                                                        Ok(()) => toast.success(
                                                                            "Peer post-quantum key confirmed".to_string(),
                                                                            ToastOptions::new(),
                                                                        ),
                                                                        Err(e) => toast.error(
                                                                            format!("Confirm failed: {e}"),
                                                                            ToastOptions::new(),
                                                                        ),
                                                                    }
                                                                }
                                                                busy.set(false);
                                                            });
                                                        },
                                                        "Confirm Key"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *busy.read(),
                                                        class: "px-3 py-1.5 rounded-lg border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                                        onclick: move |_| {
                                                            if *busy.peek() {
                                                                return;
                                                            }
                                                            let acc = acc_dismiss.clone();
                                                            let obs = obs_dismiss.clone();
                                                            let toast = toast;
                                                            busy.set(true);
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port.dismiss_peer_pq_key_alert(acc, obs).await {
                                                                        Ok(()) => toast.info(
                                                                            "Alert dismissed".to_string(),
                                                                            ToastOptions::new(),
                                                                        ),
                                                                        Err(e) => toast.error(
                                                                            format!("Dismiss failed: {e}"),
                                                                            ToastOptions::new(),
                                                                        ),
                                                                    }
                                                                }
                                                                busy.set(false);
                                                            });
                                                        },
                                                        "Dismiss"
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

            if let Some((dg_id, slot_id, dev_label)) = pending_unlink.read().clone() {
                ConfirmModal {
                    title: format!("Unlink \"{dev_label}\"?"),
                    message: "This removes the device from your encrypted account device group and removes its leaf from active chats. It will no longer receive new sibling Welcomes or messages.".to_string(),
                    confirm_text: Some("Unlink Device".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| pending_unlink.set(None),
                    on_confirm: move |_| {
                        if *busy.peek() {
                            return;
                        }
                        let dg = dg_id.clone();
                        let sl = slot_id.clone();
                        let toast = toast;
                        busy.set(true);
                        spawn(async move {
                            if let Some(port) = marmot_ui_port() {
                                match port.unlink_device(dg, sl).await {
                                    Ok(()) => {
                                        pending_unlink.set(None);
                                        toast.success("Device unlinked".to_string(), ToastOptions::new());
                                        let next = reload_trigger.peek().wrapping_add(1);
                                        reload_trigger.set(next);
                                    }
                                    Err(e) => toast.error(
                                        format!("Unlink failed: {e}"),
                                        ToastOptions::new(),
                                    ),
                                }
                            }
                            busy.set(false);
                        });
                    },
                }
            }
        }
    }
}
