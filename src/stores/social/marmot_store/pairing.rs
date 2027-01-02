use std::collections::BTreeMap;

use super::*;

// ---------------------------------------------------------------------------
// Device pairing (`marmot-pairing` SAS), `0x800e` Device Group, & `0x8010` PQ ReInit
// ---------------------------------------------------------------------------

pub(super) async fn fetch_own_key_package_event_by_id(
    kp_event_id_hex: &str,
) -> Result<Event, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let event_id = nostr::event::EventId::from_hex(kp_event_id_hex.trim())
        .map_err(|e| format!("Invalid peer KeyPackage event ID: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    let id_filter = Filter::new()
        .id(event_id)
        .author(our_pk)
        .kind(Kind::Custom(KIND_KEY_PACKAGE))
        .limit(1);

    // 1. Check local database first.
    if let Ok(local) = client.database().query(id_filter.clone()).await
        && let Some(ev) = local.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    // 2. Query our NIP-65 write relays + pool by event ID.
    let write_relays = fallback_group_relays();
    let connected: Vec<String> =
        relay::coverage::ensure_gossip_relays_connected_with_policy(&client, &write_relays, true)
            .await
            .into_iter()
            .map(|u| u.to_string())
            .collect();
    if !connected.is_empty()
        && let Ok(events) = relay::connection::fetch_events_from_relays(
            &client,
            id_filter.clone(),
            connected.clone(),
            Duration::from_secs(6),
        )
        .await
        && let Some(ev) = events.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    if let Ok(events) = nostr_client::fetch(id_filter, nostr_client::FetchProfile::Std).await
        && let Some(ev) = events.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    // 3. Fallback: fetch all of our own kind-30443 KeyPackages and match ID.
    let (all_kps, _, _) = fetch_peer_key_packages_raw(&client, our_pk).await;
    all_kps
        .into_iter()
        .find(|e| e.id == event_id)
        .ok_or_else(|| {
            format!(
                "Could not fetch new device KeyPackage event {} from relays; wait a moment and retry",
                kp_event_id_hex
            )
        })
}

static PENDING_PAIRING_APPROVAL_OPTIONS: OnceLock<Mutex<MarmotPairingApprovalOptions>> =
    OnceLock::new();

fn pending_approval_options_lock() -> &'static Mutex<MarmotPairingApprovalOptions> {
    PENDING_PAIRING_APPROVAL_OPTIONS
        .get_or_init(|| Mutex::new(MarmotPairingApprovalOptions::default()))
}

fn detect_local_platform() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        "Web"
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "mobile_platform"))]
    {
        "Android"
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "mobile_platform"), target_os = "linux"))]
    {
        "Linux"
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "mobile_platform"), target_os = "macos"))]
    {
        "macOS"
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "mobile_platform"), target_os = "windows"))]
    {
        "Windows"
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(feature = "mobile_platform"),
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    {
        "Desktop"
    }
}

pub(super) async fn execute_pairing_link_device_commit(
    device_group_id_hex: &str,
    peer_kp_event: Event,
    peer_slot_hex: String,
    session_gen: u64,
) -> Result<MarmotGroupSummary, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(device_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let options = pending_approval_options_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let local_platform = detect_local_platform().to_string();
    let own_label = format!("nostr.blue ({local_platform})");
    let peer_slot_for_sync = peer_slot_hex.clone();
    let peer_label_for_sync = options.peer_label.clone();
    let add_to_all_chats = options.add_to_all_chats;
    let bring_history = options.bring_history;
    let relays = fallback_group_relays();
    let res = match call_marmot_engine(MarmotWorkerRequest::PairingLinkDeviceCommit {
        device_group_id_hex: device_group_id_hex.to_string(),
        peer_kp_event,
        peer_slot_hex,
        relays,
        now_secs: timestamp::now_secs(),
        own_label: Some(own_label),
        own_platform: Some(local_platform),
        peer_label: options.peer_label,
        peer_platform: Some("Linked".to_string()),
        add_to_all_chats: Some(add_to_all_chats),
        bring_history: Some(bring_history),
    })
    .await?
    {
        MarmotWorkerResponse::DeviceLink(r) => *r,
        _ => return Err("Unexpected response from Marmot PairingLinkDeviceCommit".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        res.effects,
        false,
        session_gen,
    ))
    .await;

    let dg_id_for_sync = res.device_group_id_hex.clone();
    let mut confirmed_summary = None;
    if !res.is_founding
        && let (Some(commit_ev), Some(pending_ref)) = (res.commit_event_445, res.pending_ref)
    {
        confirmed_summary = publish_staged_commit_classified(
            &pubkey_hex,
            &res.device_group_id_hex,
            pending_ref,
            commit_ev,
            res.group_relays,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    } else if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.device_group_id_hex,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    }

    drop(_guard);

    // Kick off automatic post-link device sync:
    // 1. Trigger maintenance immediately so `kind 478` PQ seed transfer lands first.
    // 2. Enroll the newly linked device into eligible chats (`add_to_all_chats`)
    //    and stream `kind 473` history bundles (`bring_history`), tracking live
    //    progress in `MARMOT_DEVICE_SYNC_PROGRESS`.
    if !peer_slot_for_sync.is_empty() && (add_to_all_chats || bring_history) {
        spawn_post_link_device_sync(
            dg_id_for_sync,
            peer_slot_for_sync,
            peer_label_for_sync,
            add_to_all_chats,
            bring_history,
            session_gen,
        );
    }

    if let Some(summary) = confirmed_summary {
        return Ok(summary);
    }

    MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == res.device_group_id_hex)
        .cloned()
        .ok_or_else(|| "Device group summary unavailable after linking".to_string())
}

/// Automatically enroll a newly linked sibling device into eligible active chats
/// (`add_to_all_chats`) and deliver `kind 473` history (`bring_history`),
/// reporting per-chat progress and closed/leftover chats in `MARMOT_DEVICE_SYNC_PROGRESS`.
fn spawn_post_link_device_sync(
    device_group_id_hex: String,
    target_slot_hex: String,
    target_label: Option<String>,
    add_to_all_chats: bool,
    bring_history: bool,
    session_gen: u64,
) {
    platform_spawn::spawn_forever_catch_unwind("marmot_post_link_device_sync", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        // Prompt immediate maintenance pass so `kind 478` account PQ seed transfer
        // and private KP requests go out right away.
        run_maintenance_pass_if_due(session_gen, true).await;

        let active_chats: Vec<(String, String, u16)> = MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| {
                !g.is_device_group
                    && !g.is_removed
                    && !g.is_unrecoverable
                    && !g.pending_confirmation
                    && g.lifecycle == GroupLifecycle::Active
            })
            .map(|g| (g.mls_group_id_hex.clone(), g.name.clone(), g.ciphersuite))
            .collect();

        let total = active_chats.len();
        let update_progress = |active: bool,
                               synced: usize,
                               history_sent: usize,
                               closed: Vec<String>,
                               leftover: Vec<String>,
                               msg: Option<String>| {
            if dioxus::core::Runtime::try_current().is_some() {
                MARMOT_DEVICE_SYNC_PROGRESS
                    .resolve()
                    .set(MarmotDeviceSyncProgress {
                        active,
                        target_slot_hex: Some(target_slot_hex.clone()),
                        target_label: target_label.clone(),
                        total_chats: total,
                        synced_chats: synced,
                        history_sent_chats: history_sent,
                        chats_closed_to_linked_devices: closed,
                        leftover_chats: leftover,
                        status_message: msg,
                    });
            }
        };

        if total == 0 {
            update_progress(
                false,
                0,
                0,
                Vec::new(),
                Vec::new(),
                Some("Device linked — no active chats to sync yet.".to_string()),
            );
            return;
        }

        update_progress(
            true,
            0,
            0,
            Vec::new(),
            Vec::new(),
            Some("Waiting for new device to join device group and exchange keys…".to_string()),
        );

        // Request private KPs for both PQ and classical suites so the newly
        // linked device supplies them once it finishes joining & PQ seed adoption.
        let _ = request_sibling_private_key_packages(
            &device_group_id_hex,
            &target_slot_hex,
            CIPHERSUITE_PQ_0X0020,
            (total as u32).clamp(2, 16),
        )
        .await;
        let _ = request_sibling_private_key_packages(
            &device_group_id_hex,
            &target_slot_hex,
            CIPHERSUITE_CLASSICAL_0X0001,
            (total as u32).clamp(2, 16),
        )
        .await;

        // Allow brief settling window for the new device to process the Welcome
        // and hand off private KPs (`kind 460`).
        crate::platform::timer::sleep(Duration::from_secs(6)).await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        let _ = sync_group_messages_subset(Some(std::slice::from_ref(&device_group_id_hex)), true)
            .await;

        let mut synced = 0usize;
        let mut history_sent = 0usize;
        let mut closed = Vec::new();
        let mut leftover = Vec::new();

        for (chat_gid, chat_name, _suite) in &active_chats {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let display_name = if chat_name.trim().is_empty() {
                chat_gid.chars().take(12).collect::<String>()
            } else {
                chat_name.clone()
            };
            if add_to_all_chats {
                match sync_own_devices_into_chat(chat_gid).await {
                    Ok(_) => {
                        synced += 1;
                    }
                    Err(e)
                        if e.contains("closed")
                            || e.contains("0x800d")
                            || e.contains("unsupported") =>
                    {
                        closed.push(display_name.clone());
                    }
                    Err(e) if e.contains("already in this chat") => {
                        synced += 1;
                    }
                    Err(_) => {
                        leftover.push(display_name.clone());
                    }
                }
            }
            if bring_history
                && send_chat_history_to_device(&device_group_id_hex, &target_slot_hex, chat_gid)
                    .await
                    .is_ok()
            {
                history_sent += 1;
            }
            update_progress(
                true,
                synced,
                history_sent,
                closed.clone(),
                leftover.clone(),
                Some(format!("Syncing chats ({synced}/{total})…")),
            );
        }

        let summary_msg = if leftover.is_empty() && closed.is_empty() {
            format!("Synced {synced}/{total} chats ({history_sent} history transfers sent).")
        } else {
            format!(
                "Synced {synced}/{total} chats; {} waiting for sibling keys, {} closed to linked devices.",
                leftover.len(),
                closed.len()
            )
        };
        update_progress(false, synced, history_sent, closed, leftover, Some(summary_msg));
    });
}

pub async fn pairing_start_new_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    match call_marmot_engine(MarmotWorkerRequest::PairingStartNewDevice {
        kp_event_id_hex,
        kp_ref_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingStartNewDevice".to_string()),
    }
}

/// High-level new-device pairing starter: ensures our primary `0x0001`
/// KeyPackage is published on relays, uses its REAL published event ID +
/// KeyPackageRef (never reusing `kp_ref` as `kp_event_id`), and broadcasts
/// `PairingRequest (452)` to our own `kind 10050` inbox.
pub async fn pairing_start_new_device_flow() -> Result<Option<MarmotPairingStatus>, String> {
    ensure_initialized_async().await?;
    let mut health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: timestamp::now_secs(),
        current_relays: fallback_group_relays(),
    })
    .await?
    {
        MarmotWorkerResponse::KeyPackageHealth(h) => *h,
        _ => return Err("Unexpected response from CheckOwnKeyPackageHealth".to_string()),
    };
    if health.primary_published_event_id_hex.is_none() || health.primary_kp_ref_hex.is_none() {
        ensure_key_package_published().await?;
        health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
            now_secs: timestamp::now_secs(),
            current_relays: fallback_group_relays(),
        })
        .await?
        {
            MarmotWorkerResponse::KeyPackageHealth(h) => *h,
            _ => return Err("Unexpected response from CheckOwnKeyPackageHealth".to_string()),
        };
    }
    let kp_event_id_hex = health
        .primary_published_event_id_hex
        .ok_or_else(|| "Primary KeyPackage has not been confirmed by relays yet".to_string())?;
    let kp_ref_hex = health
        .primary_kp_ref_hex
        .ok_or_else(|| "Primary KeyPackageRef unavailable".to_string())?;
    let (status, outbound_kind, outbound_content) =
        pairing_start_new_device(kp_event_id_hex, kp_ref_hex).await?;
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub async fn pairing_handle_message(
    kind: u16,
    content: String,
    created_at: u64,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let (status, outbound_kind, outbound_content, partition_ops) = match call_marmot_engine(
        MarmotWorkerRequest::PairingHandleMessage {
            kind,
            content,
            created_at,
            now_secs: timestamp::now_secs(),
        },
    )
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => (status, outbound_kind, outbound_content, partition_ops),
        _ => return Err("Unexpected response from Marmot PairingHandleMessage".to_string()),
    };

    // Persist dirty partition ops (e.g. `DeviceGroupWelcomeExpectation`) BEFORE
    // publishing any outbound pairing step (`Reveal 454` / `Confirm 455` / `Cancel 456`).
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    if status.is_some() {
        *MARMOT_PAIRING_STATUS.write() = status.clone();
    }

    if let (Some(out_kind), Some(out_content)) = (outbound_kind, outbound_content.clone())
        && auth_store::session_current(session_gen)
    {
        publish_pairing_message_to_self(out_kind, out_content).await?;
    }

    // Existing device reached `Linked` -> found or link the `0x800e` device group
    // and deliver the device-group Welcome to the new device!
    maybe_execute_pairing_link_commit(&status, session_gen).await?;

    Ok((status, outbound_kind, outbound_content))
}

pub(super) async fn maybe_execute_pairing_link_commit(
    status: &Option<MarmotPairingStatus>,
    session_gen: u64,
) -> Result<(), String> {
    let Some(st) = status.as_ref() else {
        return Ok(());
    };
    if !st.ready_to_link_group || !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let Some(dg_id) = st.device_group_id_hex.as_deref() else {
        return Ok(());
    };
    let cached = pairing_peer_kp_cache_lock()
        .lock()
        .ok()
        .and_then(|mut g| g.take());
    let (peer_kp_ev, peer_slot_hex) = match cached {
        Some(pair) => pair,
        None => {
            let eid = st
                .peer_key_package_event_id_hex
                .as_deref()
                .ok_or_else(|| "Missing peer KeyPackage event ID on Linked status".to_string())?;
            let ev = fetch_own_key_package_event_by_id(eid).await?;
            (ev, st.peer_slot_hex.clone().unwrap_or_default())
        }
    };
    execute_pairing_link_device_commit(dg_id, peer_kp_ev, peer_slot_hex, session_gen).await?;
    Ok(())
}

pub async fn pairing_answer_existing_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
    peer_kp_event: Option<Event>,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    match call_marmot_engine(MarmotWorkerRequest::PairingAnswerExistingDevice {
        kp_event_id_hex,
        kp_ref_hex,
        peer_kp_event,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingAnswerExistingDevice".to_string()),
    }
}

/// High-level existing-device pairing answer: reads the incoming request's
/// `peer_key_package_event_id_hex`, fetches and verifies that `kind 30443`
/// KeyPackage from relays, caches it for the post-SAS `LinkDevice` commit,
/// and broadcasts `PairingAnswer (453)`.
pub async fn pairing_answer_existing_device_flow() -> Result<Option<MarmotPairingStatus>, String> {
    ensure_initialized_async().await?;
    let current = MARMOT_PAIRING_STATUS
        .peek()
        .clone()
        .ok_or_else(|| "No incoming device pairing request received yet".to_string())?;
    let peer_eid = current
        .peer_key_package_event_id_hex
        .ok_or_else(|| "Incoming pairing request is missing KeyPackage event ID".to_string())?;
    let peer_ref = current
        .peer_key_package_ref_hex
        .ok_or_else(|| "Incoming pairing request is missing KeyPackageRef".to_string())?;
    let peer_kp_ev = fetch_own_key_package_event_by_id(&peer_eid).await?;
    let (status, outbound_kind, outbound_content) =
        pairing_answer_existing_device(peer_eid, peer_ref, Some(peer_kp_ev.clone())).await?;
    let peer_slot = status
        .as_ref()
        .and_then(|s| s.peer_slot_hex.clone())
        .unwrap_or_default();
    if let Ok(mut cache) = pairing_peer_kp_cache_lock().lock() {
        *cache = Some((peer_kp_ev, peer_slot));
    }
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub async fn pairing_confirm_sas(
    device_group_id_hex: Option<String>,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    match call_marmot_engine(MarmotWorkerRequest::PairingConfirmSas {
        device_group_id_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            // Persist `DeviceGroupWelcomeExpectation` BEFORE returning `Confirm (455)`.
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingConfirmSas".to_string()),
    }
}

pub async fn pairing_confirm_sas_flow(
    device_group_id_hex: Option<String>,
) -> Result<Option<MarmotPairingStatus>, String> {
    pairing_confirm_sas_with_options_flow(
        device_group_id_hex,
        MarmotPairingApprovalOptions::default(),
    )
    .await
}

pub async fn pairing_confirm_sas_with_options_flow(
    device_group_id_hex: Option<String>,
    options: MarmotPairingApprovalOptions,
) -> Result<Option<MarmotPairingStatus>, String> {
    if let Ok(mut guard) = pending_approval_options_lock().lock() {
        *guard = options;
    }
    let session_gen = auth_store::session_generation();
    let (status, outbound_kind, outbound_content) =
        pairing_confirm_sas(device_group_id_hex).await?;
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    maybe_execute_pairing_link_commit(&status, session_gen).await?;
    Ok(status)
}

pub async fn pairing_report_sas_mismatch_flow() -> Result<Option<MarmotPairingStatus>, String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    if let Ok(mut cache) = pairing_peer_kp_cache_lock().lock() {
        *cache = None;
    }
    let (status, outbound_kind, outbound_content, partition_ops) =
        match call_marmot_engine(MarmotWorkerRequest::PairingReportSasMismatch {
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            } => (status, outbound_kind, outbound_content, partition_ops),
            _ => return Err("Unexpected response from Marmot PairingReportSasMismatch".to_string()),
        };
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    *MARMOT_PAIRING_STATUS.write() = status.clone();
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub(super) fn arm_sibling_welcome_retry_timer(session_gen: u64) {
    let attempt = SIBLING_WELCOME_RETRY_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    if attempt >= 5 {
        return;
    }
    if SIBLING_WELCOME_RETRY_ARMED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let delay_ms: u32 = match attempt {
        0 => 5_000,
        1 => 15_000,
        2 => 45_000,
        3 => 90_000,
        _ => 180_000,
    };
    platform_spawn::spawn_forever_catch_unwind("marmot_sibling_welcome_retry", async move {
        crate::platform::timer::sleep_ms(delay_ms).await;
        SIBLING_WELCOME_RETRY_ARMED.store(false, Ordering::SeqCst);
        if !auth_store::session_current(session_gen) {
            return;
        }
        run_maintenance_pass_if_due(session_gen, true).await;
    });
}


pub async fn list_linked_devices() -> Result<Vec<MarmotLinkedDeviceInfo>, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::ListLinkedDevices).await? {
        MarmotWorkerResponse::LinkedDevices { devices } => Ok(devices),
        _ => Err("Unexpected response from ListLinkedDevices".to_string()),
    }
}

pub async fn update_linked_device_entry(
    device_group_id_hex: &str,
    slot_id_hex: &str,
    label: String,
    add_to_all_chats: bool,
    bring_history: bool,
    keep_while_inactive: bool,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(device_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::UpdateLinkedDeviceEntry {
        device_group_id_hex: device_group_id_hex.to_string(),
        slot_id_hex: slot_id_hex.to_string(),
        label,
        add_to_all_chats,
        bring_history,
        keep_while_inactive,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from UpdateLinkedDeviceEntry".to_string()),
    };
    let _ = finish_staged_commit_flow(&pubkey_hex, device_group_id_hex, staged, session_gen).await?;
    drop(_guard);

    // When `bring_history` is enabled for a linked sibling device, kick off a
    // background canonical inner `kind 473` history sync for active chats.
    if bring_history {
        let dg_owned = device_group_id_hex.to_string();
        let slot_owned = slot_id_hex.to_string();
        platform_spawn::spawn_forever_catch_unwind("marmot_bring_history_sync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let active_chats: Vec<String> = MARMOT_GROUPS
                .peek()
                .iter()
                .filter(|g| {
                    !g.is_device_group
                        && !g.is_removed
                        && !g.pending_confirmation
                        && g.lifecycle == GroupLifecycle::Active
                })
                .map(|g| g.mls_group_id_hex.clone())
                .collect();
            for chat_gid in active_chats {
                if !auth_store::session_current(session_gen) {
                    break;
                }
                if let Err(e) =
                    send_chat_history_to_device(&dg_owned, &slot_owned, &chat_gid).await
                {
                    log::debug!(
                        "Marmot kind-473 history delivery skipped for chat {chat_gid}: {e}"
                    );
                }
            }
        });
    }
    Ok(())
}

pub async fn unlink_device(device_group_id_hex: &str, slot_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let target_leaf_sig_hex = list_linked_devices()
        .await
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|d| d.slot_id_hex.eq_ignore_ascii_case(slot_id_hex))
                .and_then(|d| d.leaf_signature_key_hex)
        });
    {
        let lock = group_commit_lock(device_group_id_hex);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let staged = match call_marmot_engine(MarmotWorkerRequest::UnlinkDevice {
            device_group_id_hex: device_group_id_hex.to_string(),
            slot_id_hex: slot_id_hex.to_string(),
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::StagedCommit(s) => *s,
            _ => return Err("Unexpected response from UnlinkDevice".to_string()),
        };
        let _ =
            finish_staged_commit_flow(&pubkey_hex, device_group_id_hex, staged, session_gen).await?;
    }

    // Best-effort removal of the unlinked device's leaf from active chat groups
    // that support `RemoveOwnAccountDevices`.
    if let Some(leaf_sig) = target_leaf_sig_hex
        && !leaf_sig.is_empty()
    {
        let chat_gids: Vec<String> = MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| !g.is_device_group && !g.is_removed && g.lifecycle != GroupLifecycle::Disbanded)
            .map(|g| g.mls_group_id_hex.clone())
            .collect();
        for chat_gid in chat_gids {
            if !auth_store::session_current(session_gen) {
                break;
            }
            let lock = group_commit_lock(&chat_gid);
            let _guard = lock.lock().await;
            if let Ok(MarmotWorkerResponse::StagedCommit(staged)) = call_marmot_engine(
                MarmotWorkerRequest::RemoveOwnAccountDevices {
                    chat_group_id_hex: chat_gid.clone(),
                    leaf_signature_keys_hex: vec![leaf_sig.clone()],
                    now_secs: timestamp::now_secs(),
                },
            )
            .await
            {
                let _ =
                    finish_staged_commit_flow(&pubkey_hex, &chat_gid, *staged, session_gen).await;
            }
        }
    }
    Ok(())
}


pub async fn pairing_cancel(
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    if let Ok(mut cache) = pairing_peer_kp_cache_lock().lock() {
        *cache = None;
    }
    match call_marmot_engine(MarmotWorkerRequest::PairingCancel).await? {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingCancel".to_string()),
    }
}

/// Request single-use private KeyPackages (`kind 459`) from a sibling device
/// inside our trusted `0x800e` Device Group so we can admit it to existing chats.
pub async fn request_sibling_private_key_packages(
    device_group_id_hex: &str,
    target_slot_hex: &str,
    ciphersuite: u16,
    want: u32,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(device_group_id_hex);
    let _guard = lock.lock().await;
    let enc = match call_marmot_engine(MarmotWorkerRequest::DeviceGroupRequestPrivateKeyPackages {
        device_group_id_hex: device_group_id_hex.to_string(),
        target_slot_hex: target_slot_hex.to_string(),
        ciphersuite,
        want,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => {
            return Err(
                "Unexpected response from DeviceGroupRequestPrivateKeyPackages".to_string(),
            );
        }
    };
    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_guard);

    let mut relays = enc.group_relays;
    if relays.is_empty() {
        relays = fallback_group_relays();
    }
    if let Some(outer_ev) = enc.outer_event {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_ev.id.to_hex());
        }
        publish_queue::enqueue_targeted(outer_ev, QueueEventType::Group, relays, HashMap::new())
            .await?;
    } else if enc.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex,
            device_group_id_hex.to_string(),
            session_gen,
        );
    }
    Ok(())
}

/// Add our own linked sibling devices into an existing `0x800d` chat group via
/// `SendIntent::AddOwnAccountDevices` (which queues `kind 461` sibling Welcomes
/// over our trusted Device Group automatically on commit confirmation).
/// If no validated sibling private KeyPackages are cached yet, automatically
/// broadcasts an inner `kind 459` `PrivateKeyPackageRequest` inside the trusted
/// device group so online siblings supply them.
pub async fn sync_own_devices_into_chat(
    chat_group_id_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(chat_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    match call_marmot_engine(MarmotWorkerRequest::DeviceGroupAddOwnDevicesToChat {
        chat_group_id_hex: chat_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await
    {
        Ok(MarmotWorkerResponse::StagedCommit(s)) => {
            finish_staged_commit_flow(&pubkey_hex, chat_group_id_hex, *s, session_gen).await
        }
        Ok(_) => Err("Unexpected response from DeviceGroupAddOwnDevicesToChat".to_string()),
        Err(err) if err.contains("no validated sibling private KeyPackages") => {
            drop(_guard);
            let device_group_id = MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.is_device_group)
                .map(|g| g.mls_group_id_hex.clone());
            let chat_suite = MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == chat_group_id_hex)
                .map(|g| g.ciphersuite)
                .unwrap_or(CIPHERSUITE_PQ_0X0020);
            if let Some(dg_id) = device_group_id {
                let _ = request_sibling_private_key_packages(&dg_id, "", chat_suite, 4).await;
                return Err(
                    "Requested private KeyPackages from your linked devices; try syncing again once they respond."
                        .to_string(),
                );
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}


/// Broadcast a self-addressed NIP-59 `marmot-pairing` SAS message (`kinds 452..=456`)
/// to our own `kind 10050` inbox relays so sibling devices can pair live.
pub async fn publish_pairing_message_to_self(kind: u16, content: String) -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer available for pairing".to_string())?
        .as_nostr_signer();
    use nostr::event::FinalizeUnsignedEvent;
    let mut rumor = nostr::event::EventBuilder::new(Kind::Custom(kind), content)
        .tag(nostr::event::Tag::public_key(our_pk))
        .finalize_unsigned(our_pk);
    rumor.ensure_id();
    let wrapped = signer::gift_wrap(&*active_signer, our_pk, rumor)
        .await
        .map_err(|e| format!("Failed gift-wrapping pairing message: {e}"))?;
    let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, our_pk)
        .await
        .into_iter()
        .map(|u| u.to_string())
        .collect();
    let targets = if inbox_urls.is_empty() {
        fallback_group_relays()
    } else {
        inbox_urls
    };
    publish_queue::enqueue_targeted(wrapped, QueueEventType::Group, targets, HashMap::new())
        .await
        .map(|_| ())
}

const KIND_HISTORY_DELIVERY: u16 = 473;
const HISTORY_INLINE_MAX_CLASSICAL: usize = 23_552;
const HISTORY_INLINE_MAX_PQ: usize = 22_528;
const HISTORY_MAX_INLINE_BUNDLES: usize = 8;
const HISTORY_BLOSSOM_MAX_PLAINTEXT: usize = 8 * 1024 * 1024;
const HISTORY_MAX_BLOSSOM_BUNDLES: usize = 16;
const HISTORY_MAX_REINIT_LINKS: usize = 64;

fn extract_blossom_origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?;
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    nostrblue_protocol::validation::validate_blossom_server_url(&origin).ok()
}

fn build_history_bundle_json(
    chat_hex: &str,
    lineage: &[serde_json::Value],
    chunk: &[serde_json::Value],
) -> Option<serde_json::Value> {
    let mut from_tuple: Option<(u64, u64, String)> = None;
    let mut to_tuple: Option<(u64, u64, String)> = None;
    for item in chunk {
        let ep = item.get("epoch").and_then(|v| v.as_u64()).unwrap_or(0);
        let ev = item.get("event")?;
        let at = ev.get("created_at").and_then(|v| v.as_u64()).unwrap_or(0);
        let id = ev
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())?;
        let tup = (ep, at, id);
        if from_tuple.as_ref().is_none_or(|f| tup < *f) {
            from_tuple = Some(tup.clone());
        }
        if to_tuple.as_ref().is_none_or(|t| tup > *t) {
            to_tuple = Some(tup);
        }
    }
    let (from_ep, from_at, from_id) = from_tuple?;
    let (to_ep, to_at, to_id) = to_tuple?;
    let from = serde_json::json!({ "epoch": from_ep, "at": from_at, "id": from_id });
    let to = serde_json::json!({ "epoch": to_ep, "at": to_at, "id": to_id });
    if lineage.is_empty() {
        Some(serde_json::json!({
            "v": 1,
            "chat": chat_hex,
            "from": from,
            "to": to,
            "events": chunk,
        }))
    } else {
        Some(serde_json::json!({
            "v": 2,
            "chat": chat_hex,
            "from": from,
            "to": to,
            "events": chunk,
            "lineage": lineage,
        }))
    }
}

fn partition_bundled_events_for_cap(
    chat_hex: &str,
    lineage: &[serde_json::Value],
    events: &[serde_json::Value],
    max_plaintext: usize,
    max_bundles: usize,
) -> Option<Vec<serde_json::Value>> {
    let mut bundles: Vec<serde_json::Value> = Vec::new();
    let mut cur: Vec<serde_json::Value> = Vec::new();
    for ev in events {
        cur.push(ev.clone());
        let candidate = build_history_bundle_json(chat_hex, lineage, &cur)?;
        let len = serde_json::to_vec(&candidate).ok()?.len();
        if len <= max_plaintext {
            continue;
        }
        let popped = cur.pop()?;
        if cur.is_empty() {
            return None;
        }
        bundles.push(build_history_bundle_json(chat_hex, lineage, &cur)?);
        cur.clear();
        if bundles.len() >= max_bundles {
            return None;
        }
        cur.push(popped);
        let single = build_history_bundle_json(chat_hex, lineage, &cur)?;
        if serde_json::to_vec(&single).ok()?.len() > max_plaintext {
            return None;
        }
    }
    if !cur.is_empty() {
        if bundles.len() >= max_bundles {
            return None;
        }
        bundles.push(build_history_bundle_json(chat_hex, lineage, &cur)?);
    }
    Some(bundles)
}

/// Collect the target chat plus any local `ReInit` predecessor chain (oldest first)
/// paired with the `ReInitLink` edges leading from each predecessor to `chat_lower`.
fn collect_reinit_history_segments(
    chat_lower: &str,
) -> Vec<(String, Vec<serde_json::Value>)> {
    let groups = MARMOT_GROUPS.peek();
    let mut chain: Vec<(String, String, u64, u16)> = Vec::new();
    let mut cur = chat_lower.to_string();
    let mut visited: HashSet<String> = HashSet::from([cur.clone()]);
    while chain.len() < HISTORY_MAX_REINIT_LINKS {
        let Some(pred_group) = groups.iter().find(|pg| {
            pg.reinit_successor_group_id_hex
                .as_deref()
                .is_some_and(|succ| succ.eq_ignore_ascii_case(&cur))
        }) else {
            break;
        };
        let pred = pred_group.mls_group_id_hex.trim().to_ascii_lowercase();
        if pred.is_empty() || !visited.insert(pred.clone()) {
            break;
        }
        let succ_group = groups
            .iter()
            .find(|sg| sg.mls_group_id_hex.eq_ignore_ascii_case(&cur));
        let cs = succ_group
            .map(|g| {
                if g.ciphersuite != 0 {
                    g.ciphersuite
                } else if g.is_post_quantum {
                    0x0020
                } else {
                    0x0001
                }
            })
            .unwrap_or(0x0020);
        chain.push((pred.clone(), cur, pred_group.epoch, cs));
        cur = pred;
    }
    chain.reverse();
    let mut segments: Vec<(String, Vec<serde_json::Value>)> = Vec::new();
    for idx in 0..chain.len() {
        let pred_chat = chain[idx].0.clone();
        let links: Vec<serde_json::Value> = chain[idx..]
            .iter()
            .map(|(p, s, old_ep, cs)| {
                serde_json::json!({
                    "predecessor": p,
                    "successor": s,
                    "old_epoch": old_ep,
                    "ciphersuite": cs,
                })
            })
            .collect();
        segments.push((pred_chat, links));
    }
    segments.push((chat_lower.to_string(), Vec::new()));
    segments
}

/// Build and send canonical inner `kind 473` (`bring_history`) encrypted history
/// bundles for `chat_group_id_hex` (plus any local `ReInit` predecessors as `v: 2`
/// lineage bundles) to `target_slot_hex` inside the trusted `0x800e` device group.
///
/// Only non-expired, non-scrubbed messages are exported, carrying per-event
/// `epoch`, `retention`, moderation `grant`, and derived per-file `keys` — NEVER
/// raw epoch media exporter secrets. History exceeding `8` inline bundles spills
/// automatically to Blossom-hosted chunks (`<= 16 × 8 MiB`).
pub async fn send_chat_history_to_device(
    device_group_id_hex: &str,
    target_slot_hex: &str,
    chat_group_id_hex: &str,
) -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();

    let dg_is_pq = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(device_group_id_hex))
        .map(|g| g.is_post_quantum)
        .unwrap_or(false);
    let max_inline = if dg_is_pq {
        HISTORY_INLINE_MAX_PQ
    } else {
        HISTORY_INLINE_MAX_CLASSICAL
    };
    let chat_lower = chat_group_id_hex.trim().to_ascii_lowercase();
    let target_slot_lower = target_slot_hex.trim().to_ascii_lowercase();
    let segments = collect_reinit_history_segments(&chat_lower);

    let mut sent_bundles = 0usize;
    for (segment_chat_hex, lineage) in segments {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let raw_msgs = peek_group_messages(&segment_chat_hex);
        let mut bundled_events: Vec<serde_json::Value> = Vec::new();
        for m in raw_msgs {
            if m.is_content_scrubbed()
                || m.invalidated
                || m.kind == nostrblue_protocol::marmot_types::KIND_INNER_SYSTEM
                || m.expires_at.is_some_and(|exp| exp <= now)
            {
                continue;
            }
            // Extract prior imported per-file keys AND derive exact per-file
            // MIP-04 keys from `m.media_secret_hex` for every `imeta` attachment
            // — NEVER exporting raw epoch `media_secret_hex`.
            let mut clean_tags: Vec<Vec<String>> = Vec::with_capacity(m.tags.len());
            let mut file_keys_by_sha: BTreeMap<String, String> = BTreeMap::new();
            for tag in &m.tags {
                if tag.first().map(String::as_str) == Some("marmot_file_key")
                    && let (Some(sha), Some(k)) = (tag.get(1), tag.get(2))
                {
                    let sha_lower = sha.trim().to_ascii_lowercase();
                    if sha_lower.len() == 64 && !k.trim().is_empty() {
                        file_keys_by_sha.insert(sha_lower, k.trim().to_string());
                    }
                } else {
                    clean_tags.push(tag.clone());
                }
            }
            if let Some(ref secret_hex) = m.media_secret_hex
                && let Ok(secret_bytes) = hex::decode(secret_hex.trim())
                && secret_bytes.len() == 32
            {
                let mut media_secret = zeroize::Zeroizing::new([0u8; 32]);
                media_secret.copy_from_slice(&secret_bytes);
                let attachments =
                    nostrblue_protocol::marmot_media::parse_imeta_tags(&clean_tags);
                for att in attachments {
                    let sha_lower = att.ciphertext_sha256.trim().to_ascii_lowercase();
                    if !file_keys_by_sha.contains_key(&sha_lower)
                        && let Ok(fk) =
                            nostrblue_protocol::marmot_media::derive_marmot_media_key_for_attachment(
                                &media_secret,
                                &att,
                            )
                    {
                        file_keys_by_sha.insert(sha_lower, hex::encode(fk.as_slice()));
                    }
                }
            }
            let file_keys: Vec<serde_json::Value> = file_keys_by_sha
                .into_iter()
                .map(|(sha, key)| {
                    serde_json::json!({
                        "ciphertext_sha256": sha,
                        "key": key,
                    })
                })
                .collect();

            let mut ev_obj = serde_json::json!({
                "event": {
                    "id": m.event_id.to_ascii_lowercase(),
                    "pubkey": m.sender_pubkey_hex.to_ascii_lowercase(),
                    "created_at": m.created_at,
                    "kind": m.kind,
                    "tags": clean_tags,
                    "content": m.content,
                },
                "epoch": m.epoch,
            });
            if let Some(map) = ev_obj.as_object_mut() {
                if m.retention_seconds > 0 {
                    map.insert(
                        "retention".to_string(),
                        serde_json::json!(m.retention_seconds),
                    );
                }
                if let Some(grant) = m.moderation_grant {
                    map.insert("grant".to_string(), serde_json::json!(grant));
                }
                if !file_keys.is_empty() {
                    map.insert("keys".to_string(), serde_json::Value::Array(file_keys));
                }
            }
            bundled_events.push(ev_obj);
        }

        if bundled_events.is_empty() {
            continue;
        }

        // Keep chronological chat order `(epoch, created_at, id)` for canonical
        // `from`/`to` stretch bounds.
        bundled_events.sort_compact_by(|a, b| {
            let key = |v: &serde_json::Value| {
                let ep = v.get("epoch").and_then(|x| x.as_u64()).unwrap_or(0);
                let at = v
                    .get("event")
                    .and_then(|e| e.get("created_at"))
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let id = v
                    .get("event")
                    .and_then(|e| e.get("id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                (ep, at, id.to_string())
            };
            key(a).cmp(&key(b))
        });

        let (use_blossom, bundle_jsons) = match partition_bundled_events_for_cap(
            &segment_chat_hex,
            &lineage,
            &bundled_events,
            max_inline,
            HISTORY_MAX_INLINE_BUNDLES,
        ) {
            Some(inline) => (false, inline),
            None => {
                // Overflow to Blossom (`<= 16 × 8 MiB`); if even the full history
                // exceeds 16 × 8 MiB, send the newest bundles per MDK D77.
                let mut overflow = partition_bundled_events_for_cap(
                    &segment_chat_hex,
                    &lineage,
                    &bundled_events,
                    HISTORY_BLOSSOM_MAX_PLAINTEXT,
                    HISTORY_MAX_BLOSSOM_BUNDLES,
                );
                if overflow.is_none() {
                    // Trim oldest events until newest stretch fits 16 × 8 MiB.
                    let mut start = bundled_events.len() / 2;
                    while start < bundled_events.len() {
                        if let Some(fit) = partition_bundled_events_for_cap(
                            &segment_chat_hex,
                            &lineage,
                            &bundled_events[start..],
                            HISTORY_BLOSSOM_MAX_PLAINTEXT,
                            HISTORY_MAX_BLOSSOM_BUNDLES,
                        ) {
                            overflow = Some(fit);
                            break;
                        }
                        start = start.saturating_add(((bundled_events.len() - start) / 2).max(1));
                    }
                }
                match overflow {
                    Some(b) => (true, b),
                    None => continue,
                }
            }
        };

        for bundle_json in bundle_jsons {
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            let spec = if !use_blossom {
                serde_json::json!({
                    "to_slot_hex": target_slot_lower,
                    "bundle": bundle_json,
                })
            } else {
                // Seal inside engine/worker, upload ciphertext to Blossom using
                // ephemeral auth, and emit a `blossom`-variant `kind 473` delivery.
                let seal_spec = serde_json::json!({ "bundle": bundle_json });
                let sealed_res = match call_marmot_engine(MarmotWorkerRequest::EncryptGroupAppEvent {
                    mls_group_id_hex: device_group_id_hex.to_string(),
                    inner_kind: KIND_HISTORY_DELIVERY,
                    content: seal_spec.to_string(),
                    tags: vec![vec!["nb_history_seal_blossom".to_string(), "1".to_string()]],
                    now_secs: timestamp::now_secs(),
                    expected_epoch: None,
                    expected_epoch_identity_hex: None,
                    only_to_members: None,
                })
                .await?
                {
                    MarmotWorkerResponse::EncryptedApp(e) => *e,
                    _ => return Err("Unexpected response sealing Blossom history bundle".to_string()),
                };
                #[derive(serde::Deserialize)]
                struct SealedPayload {
                    key_hex: String,
                    ciphertext_sha256_hex: String,
                    ciphertext_b64: String,
                }
                let sealed_json = sealed_res
                    .local_msg
                    .as_ref()
                    .map(|m| m.content.as_str())
                    .ok_or_else(|| "Missing sealed Blossom history payload".to_string())?;
                let sealed: SealedPayload = serde_json::from_str(sealed_json)
                    .map_err(|e| format!("Invalid sealed Blossom history payload: {e}"))?;
                let ciphertext = BASE64_STD
                    .decode(sealed.ciphertext_b64.as_bytes())
                    .map_err(|e| format!("Invalid sealed Blossom history ciphertext_b64: {e}"))?;

                let mut servers = crate::stores::blossom_store::get_servers();
                if servers.is_empty() {
                    servers.push(crate::stores::blossom_store::DEFAULT_SERVER.to_string());
                }
                let ephemeral_keys = Keys::generate();
                let mut uploaded_origins: Vec<String> = Vec::new();
                let mut last_upload_err = String::new();
                for ep in servers.iter().take(4) {
                    if !auth_store::session_current(session_gen) {
                        return Err("Account session changed".to_string());
                    }
                    match crate::stores::blossom_store::upload_raw_blob_with_signer(
                        ciphertext.clone(),
                        "application/octet-stream".to_string(),
                        Some(ep.clone()),
                        &ephemeral_keys,
                    )
                    .await
                    {
                        Ok(url) => {
                            if let Some(origin) = extract_blossom_origin(&url)
                                && !uploaded_origins.contains(&origin)
                            {
                                uploaded_origins.push(origin);
                            }
                        }
                        Err(e) => last_upload_err = e,
                    }
                }
                if uploaded_origins.is_empty() {
                    let url = crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
                        ciphertext,
                        servers.first().cloned(),
                    )
                    .await
                    .map_err(|e| {
                        format!("Blossom history overflow upload failed: {last_upload_err}; {e}")
                    })?;
                    let origin = extract_blossom_origin(&url).ok_or_else(|| {
                        format!("Invalid Blossom origin returned for history upload: {url}")
                    })?;
                    uploaded_origins.push(origin);
                }

                serde_json::json!({
                    "to_slot_hex": target_slot_lower,
                    "blossom_chat_hex": chat_lower,
                    "blossom_key_hex": sealed.key_hex,
                    "blossom_ciphertext_sha256_hex": sealed.ciphertext_sha256_hex,
                    "blossom_servers": uploaded_origins,
                })
            };

            let lock = group_commit_lock(device_group_id_hex);
            let _guard = lock.lock().await;
            let enc = match call_marmot_engine(MarmotWorkerRequest::EncryptGroupAppEvent {
                mls_group_id_hex: device_group_id_hex.to_string(),
                inner_kind: KIND_HISTORY_DELIVERY,
                content: spec.to_string(),
                tags: vec![vec![
                    "nb_history_build".to_string(),
                    if use_blossom { "blossom" } else { "inline" }.to_string(),
                ]],
                now_secs: timestamp::now_secs(),
                expected_epoch: None,
                expected_epoch_identity_hex: None,
                only_to_members: None,
            })
            .await?
            {
                MarmotWorkerResponse::EncryptedApp(e) => *e,
                _ => {
                    return Err("Unexpected response building kind-473 history delivery".to_string());
                }
            };
            commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
            apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
            drop(_guard);

            let mut relays = enc.group_relays;
            if relays.is_empty() {
                relays = fallback_group_relays();
            }
            if let Some(outer_ev) = enc.outer_event {
                if let Ok(mut seen) = seen_events_lock().lock() {
                    seen.insert(outer_ev.id.to_hex());
                }
                publish_queue::enqueue_targeted(
                    outer_ev,
                    QueueEventType::Group,
                    relays,
                    HashMap::new(),
                )
                .await?;
                sent_bundles += 1;
            }
        }
    }
    Ok(sent_bundles)
}

/// Download a Blossom-hosted overflow `kind 473` history bundle, hand it to the
/// engine/worker for SHA-256 verification and ChaCha20-Poly1305 decryption, and
/// apply the resulting imported messages.
pub(super) async fn fetch_and_open_blossom_history_delivery(
    pubkey_hex: &str,
    device_group_id_hex: &str,
    descriptor_json: &str,
    session_gen: u64,
) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Descriptor {
        chat_hex: String,
        #[serde(default)]
        from_slot_hex: String,
        key_b64: String,
        ciphertext_sha256_hex: String,
        blossom_servers: Vec<String>,
    }
    let desc: Descriptor = serde_json::from_str(descriptor_json)
        .map_err(|e| format!("invalid Blossom history descriptor JSON: {e}"))?;
    let mut downloaded: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for server in desc.blossom_servers.iter().take(4) {
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
        let base = server.trim_end_matches('/');
        let url = format!("{base}/{}", desc.ciphertext_sha256_hex);
        if !nostrblue_protocol::validation::is_public_media_url(&url) {
            continue;
        }
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            &url,
            Some(&desc.ciphertext_sha256_hex),
        )
        .await
        {
            Ok(bytes) => {
                downloaded = Some(bytes);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let bytes = downloaded.ok_or_else(|| {
        format!("Failed downloading Blossom history bundle from all servers: {last_err}")
    })?;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let open_spec = serde_json::json!({
        "chat_hex": desc.chat_hex,
        "key_b64": desc.key_b64,
        "ciphertext_sha256_hex": desc.ciphertext_sha256_hex,
        "ciphertext_b64": BASE64_STD.encode(&bytes),
    });
    let res = match call_marmot_engine(MarmotWorkerRequest::EncryptGroupAppEvent {
        mls_group_id_hex: device_group_id_hex.to_string(),
        inner_kind: KIND_HISTORY_DELIVERY,
        content: open_spec.to_string(),
        tags: vec![vec!["nb_history_open_blossom".to_string(), "1".to_string()]],
        now_secs: timestamp::now_secs(),
        expected_epoch: None,
        expected_epoch_identity_hex: None,
        only_to_members: None,
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => return Err("Unexpected response opening Blossom history bundle".to_string()),
    };
    commit_partition_ops(pubkey_hex, &res.partition_ops).await?;
    let imported_ids: Vec<String> = res
        .effects
        .messages
        .iter()
        .map(|m| m.event_id.clone())
        .collect();
    if !imported_ids.is_empty() {
        let provenance = if desc.from_slot_hex.is_empty() {
            MarmotHistoryImportProvenance::AnotherDevice
        } else {
            MarmotHistoryImportProvenance::Device {
                slot_id_hex: desc.from_slot_hex,
                label: None,
            }
        };
        project_imported_history_batches(&[MarmotHistoryImportBatch {
            mls_group_id_hex: desc.chat_hex,
            provenance,
            message_ids: imported_ids,
            imported_at: timestamp::now_secs(),
            in_progress: false,
        }]);
    }
    Box::pin(apply_drained_effects(pubkey_hex, res.effects, false, session_gen)).await;
    Ok(())
}
