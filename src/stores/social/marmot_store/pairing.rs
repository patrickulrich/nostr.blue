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
        relay::coverage::ensure_gossip_relays_connected(&client, &write_relays)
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
    let relays = fallback_group_relays();
    let res = match call_marmot_engine(MarmotWorkerRequest::PairingLinkDeviceCommit {
        device_group_id_hex: device_group_id_hex.to_string(),
        peer_kp_event,
        peer_slot_hex,
        relays,
        now_secs: timestamp::now_secs(),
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

    if !res.is_founding
        && let (Some(commit_ev), Some(pending_ref)) = (res.commit_event_445, res.pending_ref)
    {
        if let Some(summary) = publish_staged_commit_classified(
            &pubkey_hex,
            &res.device_group_id_hex,
            pending_ref,
            commit_ev,
            res.group_relays,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?
        {
            return Ok(summary);
        }
    } else if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.device_group_id_hex,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    }

    MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == res.device_group_id_hex)
        .cloned()
        .ok_or_else(|| "Device group summary unavailable after linking".to_string())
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
    let session_gen = auth_store::session_generation();
    let (status, outbound_kind, outbound_content) =
        pairing_confirm_sas(device_group_id_hex).await?;
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    maybe_execute_pairing_link_commit(&status, session_gen).await?;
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
