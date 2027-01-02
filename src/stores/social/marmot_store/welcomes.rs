use super::*;

// ---------------------------------------------------------------------------
// Pending outbound classical kind-444 Welcomes retry queue
// ---------------------------------------------------------------------------

pub(super) async fn load_pending_outbound_welcomes(pubkey_hex: &str) -> Vec<PendingOutboundWelcome> {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    match secure_storage::lookup_blob(&key).await {
        secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
            serde_json::from_str(&json).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

pub(super) async fn save_pending_outbound_welcomes(pubkey_hex: &str, items: &[PendingOutboundWelcome]) {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    if let Ok(json) = serde_json::to_string(items) {
        let _ = secure_storage::set_blob(&key, &json).await;
    }
}

pub(super) async fn upsert_pending_outbound_welcome(pubkey_hex: &str, welcome: PendingOutboundWelcome) {
    let _guard = outbound_welcomes_mutex().lock().await;
    let mut list = load_pending_outbound_welcomes(pubkey_hex).await;
    if let Some(existing) = list.iter_mut().find(|w| w.id == welcome.id) {
        *existing = welcome;
    } else {
        list.push(welcome);
        if list.len() > 64 {
            let excess = list.len() - 64;
            list.drain(0..excess);
        }
    }
    save_pending_outbound_welcomes(pubkey_hex, &list).await;
}

pub(super) async fn remove_pending_outbound_welcome(pubkey_hex: &str, id: &str) {
    let _guard = outbound_welcomes_mutex().lock().await;
    let mut list = load_pending_outbound_welcomes(pubkey_hex).await;
    let before = list.len();
    list.retain(|w| w.id != id);
    if list.len() != before {
        save_pending_outbound_welcomes(pubkey_hex, &list).await;
    }
}

pub(super) fn welcome_retry_backoff_secs(attempts: u32) -> u64 {
    let shift = attempts.saturating_sub(1).min(8);
    15u64.saturating_mul(1u64 << shift).min(3_600)
}

pub(super) fn next_welcome_pow_target(current: u8, requested: Option<u8>) -> Option<u8> {
    if let Some(req) = requested {
        if req > MAX_WELCOME_POW_DIFFICULTY {
            return None;
        }
        return (req > current).then_some(req);
    }
    WELCOME_POW_LADDER
        .iter()
        .copied()
        .find(|&step| step > current)
}

/// Attempt confirmed delivery of one durable [`PendingOutboundWelcome`] across
/// its unacknowledged inbox relays, pre-checking cached NIP-11 / learned PoW
/// hints and performing bounded reactive PoW escalation (`[16, 20, 22]`)
/// off-UI-thread via `RewrapWelcomeWithPow` without re-prompting `BlueSigner`.
///
/// Returns `(fully_delivered, any_accepted_this_pass, last_error)`.
pub(super) async fn publish_pending_welcome_with_pow(
    pubkey_hex: &str,
    item: &mut PendingOutboundWelcome,
    session_gen: u64,
) -> (bool, bool, Option<String>) {
    let remaining_urls: Vec<String> = item
        .inbox_urls
        .iter()
        .filter(|u| !item.accepted_relays.contains(u))
        .cloned()
        .collect();
    if remaining_urls.is_empty() {
        if !item.bound_welcome_delivered
            && auth_store::session_current(session_gen)
            && let Some(welcome_id_hex) = item.bound_welcome_id_hex.clone()
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkOutboundWelcomeDelivered {
                    welcome_id_hex,
                })
                .await
        {
            if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                log::error!(
                    "Failed persisting MarkOutboundWelcomeDelivered for {}: {e}",
                    item.id
                );
            } else {
                item.bound_welcome_delivered = true;
            }
        }
        return (true, true, None);
    }

    // Ensure the outer gift wrap + reusable seal/rewrap material exist once.
    if item.gift_wrap_event.is_none() {
        let Some(ref rumor_444) = item.welcome_rumor_444 else {
            return (
                false,
                false,
                Some("Pending Welcome missing both gift_wrap_event and rumor_444".to_string()),
            );
        };
        let Ok(peer_pk) = PublicKey::parse(&item.invited_pubkey_hex) else {
            return (false, false, Some("Invalid Welcome recipient pubkey".to_string()));
        };
        let Some(active_signer) = signer::get_signer().map(|s| s.as_nostr_signer()) else {
            return (
                false,
                false,
                Some("No active signer available to seal Welcome".to_string()),
            );
        };
        match signer::gift_wrap_with_seal(&*active_signer, peer_pk, rumor_444.clone()).await {
            Ok((wrap, seal)) => {
                item.gift_wrap_event = Some(wrap);
                item.rewrap_material_b64 = Some(BASE64_STD.encode(seal.as_json().as_bytes()));
            }
            Err(e) => {
                return (
                    false,
                    false,
                    Some(format!("Failed NIP-59 gift-wrapping Welcome: {e}")),
                );
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return (false, false, Some("Account session changed".to_string()));
    }

    // Bind main-thread-sealed classical (`kind 444`) Welcomes onto MDK's
    // `UnsealedWelcome` row so any attached `0xF2E1` ratchet-tree blob
    // atomically transitions to `Released` and MDK tracks delivery custody.
    if item.bound_welcome_id_hex.is_none()
        && let (Some(local_id_hex), Some(wrap)) =
            (item.local_id_hex.clone(), item.gift_wrap_event.clone())
    {
        let wrap_id_hex = wrap.id.to_hex();
        match call_marmot_engine(MarmotWorkerRequest::BindSealedWelcome {
            local_id_hex,
            recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
            gift_wrap_event: wrap,
            rewrap_material_b64: item.rewrap_material_b64.clone(),
            now_secs: timestamp::now_secs(),
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting BindSealedWelcome for {}: {e}",
                        item.id
                    );
                } else {
                    item.bound_welcome_id_hex = Some(wrap_id_hex);
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot BindSealedWelcome");
            }
            Err(e) => {
                log::warn!("Marmot BindSealedWelcome failed for {}: {e}", item.id);
            }
        }
    }

    // Pre-check cached NIP-11 & learned PoW requirements across remaining relays.
    relay::nip11_info::ensure_nip11_for(remaining_urls.clone());
    let precheck_pow = remaining_urls
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
        .filter_map(|parsed| relay::nip11_info::min_pow_difficulty_for(&parsed))
        .filter(|&bits| bits <= MAX_WELCOME_POW_DIFFICULTY)
        .max()
        .unwrap_or(0);
    if precheck_pow > item.last_pow_difficulty
        && let (Some(base_wrap), Some(rewrap_b64)) = (
            item.gift_wrap_event.as_ref(),
            item.rewrap_material_b64.as_deref(),
        )
        && let Ok(MarmotWorkerResponse::RewrappedWelcome { gift_wrap_event }) =
            call_marmot_engine(MarmotWorkerRequest::RewrapWelcomeWithPow {
                recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
                base_gift_wrap_json: base_wrap.as_json(),
                rewrap_material_b64: rewrap_b64.to_string(),
                pow_difficulty: precheck_pow,
                now_secs: timestamp::now_secs(),
            })
            .await
    {
        item.gift_wrap_event = Some(gift_wrap_event);
        item.last_pow_difficulty = precheck_pow;
    }

    let mut pending_targets = remaining_urls;
    let mut any_accepted = false;
    let mut last_err: Option<String> = None;

    for escalation_step in 0..=WELCOME_POW_LADDER.len() {
        if !auth_store::session_current(session_gen) || pending_targets.is_empty() {
            break;
        }
        let Some(wrap_ev) = item.gift_wrap_event.clone() else {
            break;
        };
        let wave = match nostr_client::send_presigned_event_until_acks(
            wrap_ev,
            pending_targets.clone(),
            1,
            Duration::from_secs(10),
            Duration::from_secs(10),
            false,
        )
        .await
        {
            Ok(w) => w,
            Err(e) => {
                last_err = Some(e);
                break;
            }
        };
        let classified = wave.initial;
        if let Some(tail_rx) = wave.tail_rx {
            let pk_tail = pubkey_hex.to_string();
            let item_id_tail = item.id.clone();
            platform_spawn::spawn_forever_catch_unwind("marmot_welcome_wave_tail", async move {
                if let Ok(tail_res) = tail_rx.await {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    let newly_accepted = tail_res.accepted_relays();
                    if newly_accepted.is_empty() {
                        return;
                    }
                    let _guard = outbound_welcomes_mutex().lock().await;
                    let mut list = load_pending_outbound_welcomes(&pk_tail).await;
                    let mut changed = false;
                    list.retain_mut(|w| {
                        if w.id != item_id_tail {
                            return true;
                        }
                        for url in &newly_accepted {
                            if !w.accepted_relays.contains(url) {
                                w.accepted_relays.push(url.clone());
                                changed = true;
                            }
                        }
                        let all_done = w
                            .inbox_urls
                            .iter()
                            .all(|u| w.accepted_relays.contains(u));
                        if all_done {
                            changed = true;
                            false
                        } else {
                            true
                        }
                    });
                    if changed {
                        save_pending_outbound_welcomes(&pk_tail, &list).await;
                    }
                }
            });
        }

        let mut pow_rejected_relays: Vec<String> = Vec::new();
        let mut max_requested_pow: Option<u8> = None;
        for (url, outcome) in &classified.per_relay {
            match outcome {
                nostr_client::RelayDeliveryOutcome::Accepted => {
                    any_accepted = true;
                    if !item.accepted_relays.contains(url) {
                        item.accepted_relays.push(url.clone());
                    }
                }
                nostr_client::RelayDeliveryOutcome::Rejected {
                    reason,
                    required_pow,
                } => {
                    if required_pow.is_some()
                        || relay::refusal::is_pow_rejection_message(reason)
                    {
                        pow_rejected_relays.push(url.clone());
                        if let Some(bits) = required_pow {
                            max_requested_pow =
                                Some(max_requested_pow.map_or(*bits, |prev| prev.max(*bits)));
                        }
                    } else {
                        last_err = Some(format!("{url}: rejected ({reason})"));
                    }
                }
                nostr_client::RelayDeliveryOutcome::UnexposedFailed { reason }
                | nostr_client::RelayDeliveryOutcome::PossiblyExposed { reason } => {
                    last_err = Some(format!("{url}: {reason}"));
                }
            }
        }

        if pow_rejected_relays.is_empty() || escalation_step == WELCOME_POW_LADDER.len() {
            if !pow_rejected_relays.is_empty() {
                last_err = Some(format!(
                    "Inbox relay requires NIP-13 PoW above cap ({MAX_WELCOME_POW_DIFFICULTY} bits)"
                ));
            }
            break;
        }

        let Some(next_pow) = next_welcome_pow_target(item.last_pow_difficulty, max_requested_pow)
        else {
            last_err = Some(format!(
                "Inbox relay requires NIP-13 PoW above cap ({MAX_WELCOME_POW_DIFFICULTY} bits)"
            ));
            break;
        };
        let (Some(base_wrap), Some(rewrap_b64)) = (
            item.gift_wrap_event.as_ref(),
            item.rewrap_material_b64.as_deref(),
        ) else {
            last_err = Some("Welcome cannot be re-wrapped for PoW (missing seal material)".into());
            break;
        };
        match call_marmot_engine(MarmotWorkerRequest::RewrapWelcomeWithPow {
            recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
            base_gift_wrap_json: base_wrap.as_json(),
            rewrap_material_b64: rewrap_b64.to_string(),
            pow_difficulty: next_pow,
            now_secs: timestamp::now_secs(),
        })
        .await
        {
            Ok(MarmotWorkerResponse::RewrappedWelcome { gift_wrap_event }) => {
                item.gift_wrap_event = Some(gift_wrap_event);
                item.last_pow_difficulty = next_pow;
                pending_targets = pow_rejected_relays;
            }
            Ok(_) => {
                last_err = Some("Unexpected response from Marmot RewrapWelcomeWithPow".into());
                break;
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }

    let fully_delivered = item
        .inbox_urls
        .iter()
        .all(|u| item.accepted_relays.contains(u));
    let any_accepted_ever = any_accepted || !item.accepted_relays.is_empty();
    if any_accepted_ever
        && !item.bound_welcome_delivered
        && auth_store::session_current(session_gen)
        && let Some(welcome_id_hex) = item.bound_welcome_id_hex.clone()
    {
        match call_marmot_engine(MarmotWorkerRequest::MarkOutboundWelcomeDelivered {
            welcome_id_hex,
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting MarkOutboundWelcomeDelivered for {}: {e}",
                        item.id
                    );
                } else {
                    item.bound_welcome_delivered = true;
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot MarkOutboundWelcomeDelivered");
            }
            Err(e) => {
                log::warn!(
                    "Marmot MarkOutboundWelcomeDelivered failed for {}: {e}",
                    item.id
                );
            }
        }
    }
    (fully_delivered, any_accepted_ever, last_err)
}

pub(super) async fn flush_pending_outbound_welcomes(session_gen: u64) {
    let _flush_guard = flush_outbound_welcomes_mutex().lock().await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    let now = timestamp::now_secs();

    // Recover any MDK-owed sealed Welcomes AND stranded classical (`kind 444`)
    // unsealed Welcomes (from cold restarts or prior crashes after commit
    // confirmation) before draining the retry queue.
    if let Ok(MarmotWorkerResponse::OutstandingSentWelcomes {
        welcomes: mdk_owed,
        unsealed_classical,
        partition_ops,
    }) = call_marmot_engine(MarmotWorkerRequest::ListOutstandingSentWelcomes { now_secs: now }).await
    {
        if !partition_ops.is_empty()
            && let Err(e) = commit_partition_ops(&pubkey_hex, &partition_ops).await
        {
            log::error!("Failed persisting ListOutstandingSentWelcomes partitions: {e}");
        }
        let (existing_bound_ids, existing_local_ids): (HashSet<String>, HashSet<String>) = {
            let _guard = outbound_welcomes_mutex().lock().await;
            let loaded = load_pending_outbound_welcomes(&pubkey_hex).await;
            let mut bound = HashSet::new();
            let mut local = HashSet::new();
            for w in loaded {
                if let Some(bid) = w.bound_welcome_id_hex {
                    bound.insert(bid);
                }
                if let Some(ev) = w.gift_wrap_event {
                    bound.insert(ev.id.to_hex());
                }
                if let Some(lid) = w.local_id_hex {
                    local.insert(lid);
                }
            }
            (bound, local)
        };
        if !mdk_owed.is_empty()
            && auth_store::session_current(session_gen)
            && let Some(client) = nostr_client::get_client()
        {
            for ow in mdk_owed {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if existing_bound_ids.contains(&ow.welcome_id_hex) {
                    continue;
                }
                let Ok(peer_pk) = PublicKey::parse(&ow.recipient_pubkey_hex) else {
                    continue;
                };
                let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
                    .await
                    .into_iter()
                    .map(|u| u.to_string())
                    .collect();
                if inbox_urls.is_empty() {
                    continue;
                }
                let item = PendingOutboundWelcome {
                    id: format!("mdk:{}", ow.welcome_id_hex),
                    mls_group_id_hex: ow.mls_group_id_hex,
                    invited_pubkey_hex: ow.recipient_pubkey_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: None,
                    gift_wrap_event: Some(ow.gift_wrap_event),
                    rewrap_material_b64: ow.rewrap_material_b64,
                    local_id_hex: None,
                    bound_welcome_id_hex: Some(ow.welcome_id_hex),
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
                };
                upsert_pending_outbound_welcome(&pubkey_hex, item).await;
            }
        }
        if !unsealed_classical.is_empty() && auth_store::session_current(session_gen) {
            let mut by_group: HashMap<String, Vec<MarmotOutboundWelcome>> = HashMap::new();
            for (gid, w) in unsealed_classical {
                if existing_local_ids.contains(w.local_id_hex()) {
                    continue;
                }
                by_group.entry(gid).or_default().push(w);
            }
            for (gid, group_welcomes) in by_group {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if let Err(e) =
                    deliver_outbound_welcomes(&gid, group_welcomes, &HashMap::new(), session_gen)
                        .await
                {
                    log::debug!(
                        "Stranded classical Welcome recovery for {gid} deferred: {e}"
                    );
                }
            }
        }
    }

    let pending = {
        let _guard = outbound_welcomes_mutex().lock().await;
        load_pending_outbound_welcomes(&pubkey_hex).await
    };
    if pending.is_empty() {
        return;
    }

    let mut removed_ids: HashSet<String> = HashSet::new();
    let mut updated_by_id: HashMap<String, PendingOutboundWelcome> = HashMap::new();

    for mut item in pending {
        if !auth_store::session_current(session_gen) {
            break;
        }
        if now.saturating_sub(item.created_at) > 7 * 24 * 60 * 60 {
            removed_ids.insert(item.id);
            continue;
        }
        if item.next_retry_at > now {
            continue;
        }
        let (fully_delivered, _, _) =
            publish_pending_welcome_with_pow(&pubkey_hex, &mut item, session_gen).await;
        if fully_delivered {
            removed_ids.insert(item.id);
        } else {
            item.attempts = item.attempts.saturating_add(1);
            item.next_retry_at = now.saturating_add(welcome_retry_backoff_secs(item.attempts));
            updated_by_id.insert(item.id.clone(), item);
        }
    }

    if (!removed_ids.is_empty() || !updated_by_id.is_empty())
        && auth_store::session_current(session_gen)
    {
        // Re-read under `outbound_welcomes_mutex()` and merge deltas so any
        // Welcomes concurrently queued by `deliver_outbound_welcomes` during
        // network delivery are never clobbered.
        let _guard = outbound_welcomes_mutex().lock().await;
        let mut current = load_pending_outbound_welcomes(&pubkey_hex).await;
        current.retain(|w| !removed_ids.contains(&w.id));
        for existing in &mut current {
            if let Some(updated) = updated_by_id.remove(&existing.id) {
                for relay in updated.accepted_relays {
                    if !existing.accepted_relays.contains(&relay) {
                        existing.accepted_relays.push(relay);
                    }
                }
                if updated.gift_wrap_event.is_some() {
                    existing.gift_wrap_event = updated.gift_wrap_event;
                }
                if updated.rewrap_material_b64.is_some() {
                    existing.rewrap_material_b64 = updated.rewrap_material_b64;
                }
                if updated.bound_welcome_id_hex.is_some() {
                    existing.bound_welcome_id_hex = updated.bound_welcome_id_hex;
                }
                existing.bound_welcome_delivered |= updated.bound_welcome_delivered;
                existing.last_pow_difficulty =
                    existing.last_pow_difficulty.max(updated.last_pow_difficulty);
                existing.attempts = existing.attempts.max(updated.attempts);
                existing.next_retry_at = existing.next_retry_at.max(updated.next_retry_at);
            }
        }
        save_pending_outbound_welcomes(&pubkey_hex, &current).await;
    }
}

/// Deliver a batch of MDK [`MarmotOutboundWelcome`] entries (`PreWrapped` PQ
/// `kind 442` and `ClassicalRumor` `kind 444`) with unified durable per-relay
/// tracking, confirmed relay delivery, exponential backoff, and off-UI-thread
/// reactive NIP-13 PoW escalation.
pub(super) async fn deliver_outbound_welcomes(
    mls_group_id_hex: &str,
    welcomes: Vec<MarmotOutboundWelcome>,
    inbox_overrides: &HashMap<String, Vec<String>>,
    session_gen: u64,
) -> Result<usize, String> {
    if welcomes.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let owner_pk_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();
    let mut delivered = 0usize;
    let mut last_err: Option<String> = None;

    for welcome in welcomes {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed during Welcome delivery".to_string());
        }
        let recipient_hex = welcome.recipient_pubkey_hex().to_string();
        let Ok(peer_pk) = PublicKey::parse(&recipient_hex) else {
            continue;
        };
        let inbox_urls = if let Some(cached) = inbox_overrides.get(&recipient_hex) {
            cached.clone()
        } else {
            dms::inbox_relay_urls_for(&client, peer_pk)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect()
        };
        if inbox_urls.is_empty() {
            last_err = Some(format!(
                "Recipient {recipient_hex} has no kind-10050 inbox relays"
            ));
            continue;
        }

        let mut pending_item = match welcome {
            MarmotOutboundWelcome::PreWrapped {
                gift_wrap_event,
                local_id_hex,
                rewrap_material_b64,
                ..
            } => {
                let bound_id = gift_wrap_event.id.to_hex();
                PendingOutboundWelcome {
                    id: format!("pq:{mls_group_id_hex}:{local_id_hex}"),
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    invited_pubkey_hex: recipient_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: None,
                    gift_wrap_event: Some(gift_wrap_event),
                    rewrap_material_b64,
                    local_id_hex: Some(local_id_hex),
                    bound_welcome_id_hex: Some(bound_id),
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
                }
            }
            MarmotOutboundWelcome::ClassicalRumor {
                rumor_444,
                local_id_hex,
                ..
            } => {
                let pending_id = rumor_444
                    .id
                    .map(|id| id.to_hex())
                    .unwrap_or_else(|| format!("{mls_group_id_hex}:{local_id_hex}:{now}"));
                PendingOutboundWelcome {
                    id: pending_id,
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    invited_pubkey_hex: recipient_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: Some(rumor_444),
                    gift_wrap_event: None,
                    rewrap_material_b64: None,
                    local_id_hex: Some(local_id_hex),
                    bound_welcome_id_hex: None,
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
                }
            }
        };

        // Persist durably BEFORE network publish so crashes or partial relay
        // outages never lose either PQ `442` or Classical `444` Welcomes.
        upsert_pending_outbound_welcome(&owner_pk_hex, pending_item.clone()).await;

        let (fully_delivered, any_accepted, err_opt) =
            publish_pending_welcome_with_pow(&owner_pk_hex, &mut pending_item, session_gen).await;
        if any_accepted {
            delivered += 1;
        }
        if let Some(e) = err_opt {
            log::warn!(
                "Outbound Welcome {} delivery note: {e}",
                pending_item.id
            );
            last_err = Some(e);
        }
        if fully_delivered {
            remove_pending_outbound_welcome(&owner_pk_hex, &pending_item.id).await;
        } else {
            pending_item.attempts = pending_item.attempts.saturating_add(1);
            pending_item.next_retry_at =
                now.saturating_add(welcome_retry_backoff_secs(pending_item.attempts));
            upsert_pending_outbound_welcome(&owner_pk_hex, pending_item).await;
        }
    }

    if delivered == 0
        && let Some(err) = last_err
    {
        return Err(err);
    }
    Ok(delivered)
}

// ---------------------------------------------------------------------------
// Drained MDK side-effect applier + convergence timers
// ---------------------------------------------------------------------------

/// Apply the refreshed `MarmotInitResult` returned by cross-tab `ReloadPartitions`
/// on Web WASM so updated groups, pending Welcomes, handled IDs, KeyPackage refs,
/// and drained effects are never discarded.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn apply_reloaded_init_result(
    pubkey_hex: &str,
    init_res: nostrblue_protocol::marmot_types::MarmotInitResult,
) {
    let session_gen = auth_store::session_generation();
    if !active_pubkey_hex()
        .is_ok_and(|active| active.eq_ignore_ascii_case(pubkey_hex))
    {
        return;
    }
    refresh_group_signal(init_res.groups);
    refresh_pending_welcomes_signal(init_res.pending_welcomes).await;
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        for id in init_res.handled_welcome_ids {
            handled.insert(id);
        }
    }
    if let Some(kp_ref) = init_res.active_kp_ref_hex {
        *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref);
    }
    Box::pin(apply_drained_effects(
        pubkey_hex,
        init_res.effects,
        false,
        session_gen,
    ))
    .await;
}

// ---------------------------------------------------------------------------
// Inbound NIP-59 account inbox (`442`, `444`, `461`, `1159`) & Welcomes
// ---------------------------------------------------------------------------

/// Dismiss / decline a pending Welcome invite.
pub fn dismiss_welcome(wrap_event_id: &str) {
    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(wrap_event_id.to_string());
    }
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.insert(wrap_event_id.to_string());
    }
    let wrap_id = wrap_event_id.to_string();
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_dismiss_welcome", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(pubkey_hex) = active_pubkey_hex() else {
            return;
        };
        if let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::MarkWelcomeHandled {
                welcome_id_hex: wrap_id.clone(),
                now_secs: timestamp::now_secs(),
            })
            .await
        {
            if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await {
                log::error!("Failed persisting MarkWelcomeHandled for {wrap_id}: {e}");
            } else if let Some(welcomes) = m.pending_welcomes {
                refresh_pending_welcomes_signal(welcomes).await;
            }
        }
    });
}

fn normalized_origin_key(raw_url: &str) -> Option<(String, String, u16)> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default().unwrap_or(443);
    Some((scheme, host, port))
}

/// Return ONLY the user's configured Blossom servers plus the default fallback
/// server (never including claimed group Blossom endpoints from unverified
/// invitations or Rejoin Welcomes — `W2-P1-12`).
pub(super) fn user_blossom_servers_only() -> Vec<String> {
    use crate::stores::blossom_store::BlossomServersStoreStoreExt;

    let mut servers: Vec<String> = if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::blossom_store::BLOSSOM_SERVERS
            .resolve()
            .data()
            .peek()
            .clone()
    } else {
        Vec::new()
    };
    if !servers
        .iter()
        .any(|s| s.eq_ignore_ascii_case(crate::stores::blossom_store::DEFAULT_SERVER))
    {
        servers.push(crate::stores::blossom_store::DEFAULT_SERVER.to_string());
    }
    servers
}

/// Return trusted Blossom servers for automatic sibling `0xF2E1` ratchet-tree
/// fetches: the user's configured Blossom servers (plus default fallback) and,
/// when `mls_group_id_hex` names an existing accepted group (or `None` for
/// accepted groups in sibling flows), that group's authenticated
/// `blossom_endpoints`.
pub(super) fn trusted_blossom_servers_for_group(mls_group_id_hex: Option<&str>) -> Vec<String> {
    let mut servers = user_blossom_servers_only();
    if dioxus::core::Runtime::try_current().is_some() {
        let groups = MARMOT_GROUPS.peek();
        for g in groups.iter() {
            if g.pending_confirmation || g.lifecycle == GroupLifecycle::Disbanded {
                continue;
            }
            let matches = mls_group_id_hex
                .is_none_or(|gid| g.mls_group_id_hex.eq_ignore_ascii_case(gid));
            if matches {
                for ep in &g.blossom_endpoints {
                    if !ep.trim().is_empty() && !servers.iter().any(|s| s.eq_ignore_ascii_case(ep))
                    {
                        servers.push(ep.clone());
                    }
                }
            }
        }
    }
    servers
}

/// Partition public HTTPS `0xF2E1` ratchet-tree locator URLs into
/// `(trusted_urls, untrusted_urls, untrusted_host_labels)`.
/// Untrusted host labels display both Unicode and ASCII punycode when they
/// differ (`W2-P1-12`).
pub(super) fn classify_ratchet_tree_urls(
    urls: &[String],
    trusted_servers: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let trusted_origins: HashSet<(String, String, u16)> = trusted_servers
        .iter()
        .filter_map(|s| normalized_origin_key(s))
        .collect();
    let mut trusted_urls = Vec::new();
    let mut untrusted_urls = Vec::new();
    let mut untrusted_hosts = Vec::new();
    for raw in urls {
        let trimmed = raw.trim();
        if !nostrblue_protocol::validation::is_public_media_url(trimmed) {
            continue;
        }
        let Some(origin) = normalized_origin_key(trimmed) else {
            continue;
        };
        if trusted_origins.contains(&origin) {
            trusted_urls.push(trimmed.to_string());
        } else {
            untrusted_urls.push(trimmed.to_string());
            if let Some(label) =
                nostrblue_protocol::marmot_types::format_untrusted_host_display(trimmed)
                && !untrusted_hosts.contains(&label)
            {
                untrusted_hosts.push(label);
            }
        }
    }
    (trusted_urls, untrusted_urls, untrusted_hosts)
}

/// Download an external `0xF2E1` ratchet-tree ciphertext blob from public
/// Blossom locator URLs strictly WITHOUT BUD-11 `Authorization: Nostr` headers
/// or HTTP 402 payment prompts, always prioritizing trusted Blossom servers
/// first, enforcing the 16 MiB blob cap, and refusing untrusted hosts unless
/// `allow_untrusted_hosts` is true (`W2-P1-12`).
pub(super) async fn download_ratchet_tree_blob_with_policy(
    urls: &[String],
    expected_sha256: Option<&str>,
    trusted_servers: &[String],
    allow_untrusted_hosts: bool,
) -> Result<String, String> {
    let (trusted_urls, untrusted_urls, untrusted_hosts) =
        classify_ratchet_tree_urls(urls, trusted_servers);
    if trusted_urls.is_empty() && untrusted_urls.is_empty() {
        return Err("Refusing non-public or invalid external ratchet-tree URLs".to_string());
    }
    let mut last_err = "Failed to download external ratchet tree blob".to_string();
    for url in &trusted_urls {
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            url,
            expected_sha256,
        )
        .await
        {
            Ok(bytes) => {
                if bytes.len() > MAX_RATCHET_TREE_BLOB_SIZE_BYTES as usize {
                    last_err = format!(
                        "External ratchet-tree blob exceeds 16 MiB cap ({} bytes)",
                        bytes.len()
                    );
                    continue;
                }
                return Ok(BASE64_STD.encode(&bytes));
            }
            Err(e) => last_err = e,
        }
    }
    if !untrusted_urls.is_empty() {
        if !allow_untrusted_hosts {
            return Err(format!(
                "External ratchet tree is hosted on untrusted server(s) ({}) — explicit user consent required before downloading",
                untrusted_hosts.join(", ")
            ));
        }
        for url in &untrusted_urls {
            match crate::stores::blossom_store::download_public_blob_unauthenticated(
                url,
                expected_sha256,
            )
            .await
            {
                Ok(bytes) => {
                    if bytes.len() > MAX_RATCHET_TREE_BLOB_SIZE_BYTES as usize {
                        last_err = format!(
                            "External ratchet-tree blob exceeds 16 MiB cap ({} bytes)",
                            bytes.len()
                        );
                        continue;
                    }
                    return Ok(BASE64_STD.encode(&bytes));
                }
                Err(e) => last_err = e,
            }
        }
    }
    Err(last_err)
}

async fn check_inviter_blocked_fail_closed(inviter_hex: &str) -> Result<(), String> {
    if inviter_hex.trim().is_empty() {
        return Ok(());
    }
    let has_cache = dioxus::core::Runtime::try_current().is_some()
        && nostr_client::MUTE_LIST_CACHE.peek().is_some();
    let blocked = if has_cache {
        is_pubkey_blocked_in_cache(inviter_hex, true)
    } else {
        nostr_client::is_user_blocked(inviter_hex.to_string())
            .await
            .unwrap_or(true)
    };
    if blocked {
        return Err("Unblock the inviter before accepting this group invitation".to_string());
    }
    Ok(())
}

/// Accept a pending Welcome with explicit untrusted Blossom host consent control,
/// enforcing host blocked-inviter checks and 16 MiB blob caps before dialing
/// any external Blossom URL or invoking MDK (`W2-P1-12`).
///
/// Auto-trusts ONLY user/deployment Blossom servers PLUS predecessor-authenticated
/// `ReInit` endpoints (when the local predecessor is already accepted). Never
/// trusts claimed group endpoints for unverified Rejoin Welcomes, and never
/// silently auto-rejoins an already-active group (returns `RejoinOfferCreated`).
pub async fn accept_welcome_with_consent(
    wrap_event_id: &str,
    allow_untrusted_hosts: bool,
) -> Result<nostrblue_core::lifecycle::MarmotAcceptWelcomeOutcome, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let pending = MARMOT_PENDING_WELCOMES
        .peek()
        .iter()
        .find(|w| w.wrap_event_id == wrap_event_id)
        .cloned();

    // Enforce host blocked-inviter check BEFORE any external ratchet-tree fetch
    // or MLS join (`P1-33`).
    if let Some(ref pw) = pending {
        let inviter = pw
            .info
            .welcomer_pubkey_hex
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(pw.sender_pubkey_hex.as_str());
        check_inviter_blocked_fail_closed(inviter).await?;
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // W2-P1-12: Trust ONLY user/deployment Blossom servers PLUS verified
    // `ReInit` predecessor endpoints (never claimed group endpoints for Rejoin).
    let mut trusted_servers = user_blossom_servers_only();
    if let Ok(MarmotWorkerResponse::WelcomeTrustedBlossomEndpoints { endpoints }) =
        call_marmot_engine(MarmotWorkerRequest::GetWelcomeTrustedBlossomEndpoints {
            welcome_id_hex: wrap_event_id.to_string(),
        })
        .await
    {
        for ep in endpoints {
            if !ep.trim().is_empty() && !trusted_servers.iter().any(|s| s.eq_ignore_ascii_case(&ep))
            {
                trusted_servers.push(ep);
            }
        }
    }

    let mut ratchet_tree_blob_b64: Option<String> = None;
    if let Some(ref pw) = pending
        && pw.requires_ratchet_tree_fetch
        && !pw.info.ratchet_tree_urls.is_empty()
    {
        if let Some(sz) = pw.info.ratchet_tree_size
            && sz > MAX_RATCHET_TREE_BLOB_SIZE_BYTES
        {
            return Err(format!(
                "External ratchet-tree blob size ({sz} bytes) exceeds 16 MiB cap"
            ));
        }
        ratchet_tree_blob_b64 = Some(
            download_ratchet_tree_blob_with_policy(
                &pw.info.ratchet_tree_urls,
                pw.info.ratchet_tree_sha256_hex.as_deref(),
                &trusted_servers,
                allow_untrusted_hosts,
            )
            .await?,
        );
    }

    let mut rejoin_unwrapped: Option<MarmotRejoinUnwrapped> = None;
    if pending.as_ref().is_none_or(|pw| pw.info.is_rejoin)
        && let Ok(MarmotWorkerResponse::StoredRejoinWelcome {
            gift_wrap_json,
            local_state_token_b64,
            ..
        }) = call_marmot_engine(MarmotWorkerRequest::LoadStoredRejoinWelcome {
            welcome_id_hex: wrap_event_id.to_string(),
        })
        .await
    {
        let active_signer = signer::get_signer()
            .ok_or_else(|| "No active signer to confirm rejoin Welcome".to_string())?
            .as_nostr_signer();
        let wrap_ev = Event::from_json(&gift_wrap_json)
            .map_err(|e| format!("Invalid stored rejoin gift wrap: {e}"))?;
        let raw = dms::unwrap_gift_wrap_cached_with_raw(&*active_signer, &wrap_ev)
            .await
            .map_err(|e| format!("Failed unwrapping rejoin Welcome: {e}"))?;
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        // Also enforce blocked-inviter check against the authenticated NIP-59
        // sender of a stored rejoin Welcome.
        check_inviter_blocked_fail_closed(&raw.unwrapped.sender.to_hex()).await?;
        let unwrapped = MarmotRejoinUnwrapped {
            gift_wrap_json,
            seal_json: raw.seal_json,
            rumor_json: raw.rumor_json,
            local_state_token_b64,
        };
        // Inspect the unwrapped Rejoin Welcome via MDK's
        // `inspect_rejoin_welcome_for_ratchet_tree_fetch` whenever we haven't
        // already downloaded its external `0xF2E1` ratchet-tree blob.
        if ratchet_tree_blob_b64.is_none()
            && let MarmotWorkerResponse::RejoinRatchetTreeFetch {
                requires_fetch: true,
                ratchet_tree_urls,
                ratchet_tree_sha256_hex,
            } = call_marmot_engine(MarmotWorkerRequest::InspectRejoinWelcomeRatchetTree {
                welcome_id_hex: wrap_event_id.to_string(),
                rejoin_unwrapped: unwrapped.clone(),
            })
            .await?
        {
            match download_ratchet_tree_blob_with_policy(
                &ratchet_tree_urls,
                ratchet_tree_sha256_hex.as_deref(),
                &trusted_servers,
                allow_untrusted_hosts,
            )
            .await
            {
                Ok(b64) => {
                    ratchet_tree_blob_b64 = Some(b64);
                }
                Err(e) => {
                    // W2-P1-12: Surface discovered Rejoin `0xF2E1` locator URLs
                    // onto `MARMOT_PENDING_WELCOMES` so the UI immediately
                    // renders the untrusted-host consent checkbox before retry.
                    if !allow_untrusted_hosts && dioxus::core::Runtime::try_current().is_some() {
                        let mut list = MARMOT_PENDING_WELCOMES.write();
                        if let Some(entry) = list
                            .iter_mut()
                            .find(|w| w.wrap_event_id.eq_ignore_ascii_case(wrap_event_id))
                        {
                            entry.requires_ratchet_tree_fetch = true;
                            entry.info.requires_ratchet_tree_fetch = true;
                            entry.info.ratchet_tree_urls = ratchet_tree_urls;
                            entry.info.ratchet_tree_sha256_hex = ratchet_tree_sha256_hex;
                        }
                    }
                    return Err(e);
                }
            }
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
        }
        rejoin_unwrapped = Some(unwrapped);
    }

    match call_marmot_engine(MarmotWorkerRequest::AcceptPendingWelcome {
        welcome_id_hex: wrap_event_id.to_string(),
        ratchet_tree_blob_b64,
        rejoin_unwrapped,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::GroupMutation(r) => {
            let join_res = *r;
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            commit_partition_ops(&pubkey_hex, &join_res.partition_ops).await?;
            if let Ok(mut handled) = handled_welcomes_lock().lock() {
                handled.insert(wrap_event_id.to_string());
            }
            refresh_group_signal(join_res.groups);
            MARMOT_PENDING_WELCOMES
                .write()
                .retain(|w| w.wrap_event_id != wrap_event_id);
            apply_drained_effects(&pubkey_hex, join_res.effects, false, session_gen).await;
            Ok(nostrblue_core::lifecycle::MarmotAcceptWelcomeOutcome::Joined(
                Box::new(join_res.summary),
            ))
        }
        MarmotWorkerResponse::RejoinOfferCreated {
            group_id_hex,
            welcome_id_hex,
            pending_welcomes,
            partition_ops,
            effects,
        } => {
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            refresh_pending_welcomes_signal(pending_welcomes).await;
            apply_drained_effects(&pubkey_hex, *effects, false, session_gen).await;
            Ok(
                nostrblue_core::lifecycle::MarmotAcceptWelcomeOutcome::RejoinOfferCreated {
                    group_id_hex,
                    welcome_id_hex,
                },
            )
        }
        _ => Err("Unexpected response from Marmot AcceptPendingWelcome".to_string()),
    }
}

/// Accept a pending unsolicited MLS group invitation (`pending_confirmation == true`),
/// refusing acceptance while its inviter is blocked, preserving explicit archive
/// standing, and moving the group from Requests to Known chats.
pub async fn accept_pending_group_invitation(
    mls_group_id_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let welcomer_opt = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(mls_group_id_hex))
        .and_then(|g| g.welcomer_pubkey_hex.clone());
    if let Some(welcomer) = welcomer_opt {
        check_inviter_blocked_fail_closed(&welcomer).await?;
    }
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let res = match call_marmot_engine(MarmotWorkerRequest::AcceptPendingGroupInvitation {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::GroupMutation(r) => *r,
        _ => {
            return Err(
                "Unexpected response from Marmot AcceptPendingGroupInvitation".to_string(),
            );
        }
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;
    // Now that the user explicitly accepted this invitation, catch up on its
    // relays (skipped while `pending_confirmation == true` under `P2-40`).
    let accepted_gid = res.summary.mls_group_id_hex.clone();
    platform_spawn::spawn_forever_catch_unwind("marmot_sync_after_accept", async move {
        if auth_store::session_current(session_gen) {
            let _ = sync_group_messages_subset(Some(&[accepted_gid]), false).await;
        }
    });
    Ok(res.summary)
}

/// Decline a pending unsolicited MLS group invitation (`W2-P1-11`):
/// - Checks live MLS tree admins before deciding `StepDownAndLeave` vs `AdminDepletion`.
/// - Persists durable `Declined { leave_pending: true }` (NEVER `Accepted`) before
///   publishing Leave, awaits confirmed relay delivery (even for standalone
///   `SelfRemove` proposals), and finalizes to `Declined { leave_pending: false }`
///   ONLY after Leave is confirmed on relays.
pub async fn decline_pending_group_invitation_with_options(
    mls_group_id_hex: &str,
    confirm_admin_step_down: bool,
) -> Result<nostrblue_core::lifecycle::MarmotDeclineInviteOutcome, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let outcome = match call_marmot_engine(MarmotWorkerRequest::DeclinePendingGroupInvitation {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        confirm_admin_step_down,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::DeclinePendingInvite(res) => *res,
        _ => {
            return Err(
                "Unexpected response from Marmot DeclinePendingGroupInvitation".to_string(),
            );
        }
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let (resolved_gid, staged) = match outcome {
        MarmotDeclinePendingResult::AdminStepDownRequired {
            active_admin_count, ..
        } => {
            return Ok(
                nostrblue_core::lifecycle::MarmotDeclineInviteOutcome::AdminStepDownRequired {
                    active_admin_count,
                },
            );
        }
        MarmotDeclinePendingResult::AdminDepletion { .. } => {
            return Ok(nostrblue_core::lifecycle::MarmotDeclineInviteOutcome::AdminDepletion);
        }
        MarmotDeclinePendingResult::StagedLeave {
            resolved_group_id_hex,
            staged,
        } => (resolved_group_id_hex, *staged),
    };

    if staged.commit_event.is_some() {
        finish_staged_commit_delivery_confirmed(&pubkey_hex, &resolved_gid, staged, session_gen)
            .await?;
    } else {
        commit_partition_ops(&pubkey_hex, &staged.partition_ops).await?;
        apply_drained_effects(&pubkey_hex, staged.effects, false, session_gen).await;
    }

    // Phase 2: Leave confirmed on relays -> finalize durable `Declined` state.
    let fin = match call_marmot_engine(MarmotWorkerRequest::FinalizeDeclinedGroupInvitation {
        mls_group_id_hex: resolved_gid.clone(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => {
            return Err(
                "Unexpected response from Marmot FinalizeDeclinedGroupInvitation".to_string(),
            );
        }
    };
    commit_partition_ops(&pubkey_hex, &fin.partition_ops).await?;
    if let Some(groups) = fin.groups {
        refresh_group_signal(groups);
    }
    apply_drained_effects(&pubkey_hex, fin.effects, false, session_gen).await;

    let room_key = dms::mls_read_key(&resolved_gid);
    dms::set_room_archived(&room_key, true);
    if !resolved_gid.eq_ignore_ascii_case(mls_group_id_hex) {
        dms::set_room_archived(&dms::mls_read_key(mls_group_id_hex), true);
    }
    if ACTIVE_MLS_GROUP.peek().as_deref().is_some_and(|a| {
        a.eq_ignore_ascii_case(&resolved_gid) || a.eq_ignore_ascii_case(mls_group_id_hex)
    }) {
        *ACTIVE_MLS_GROUP.write() = None;
    }
    Ok(nostrblue_core::lifecycle::MarmotDeclineInviteOutcome::Declined)
}

/// Zero-contact local decline ("Ignore & Forget", `W2-P1-11`): drops local MLS
/// state via `Engine::forget_group_local`, records `set_invitation_generation_decision(gen, false)`,
/// deletes cached group messages, and archives locally WITHOUT contacting any
/// untrusted relay.
pub async fn decline_pending_group_invitation_local(
    mls_group_id_hex: &str,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let mutation = match call_marmot_engine(MarmotWorkerRequest::DeclinePendingGroupInvitationLocal {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => {
            return Err(
                "Unexpected response from Marmot DeclinePendingGroupInvitationLocal".to_string(),
            );
        }
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &mutation.partition_ops).await?;
    if let Some(groups) = mutation.groups {
        refresh_group_signal(groups);
    }
    if let Some(welcomes) = mutation.pending_welcomes {
        refresh_pending_welcomes_signal(welcomes).await;
    }
    if let Some(existing_msgs) = MARMOT_MESSAGES.resolve().peek_entry(mls_group_id_hex) {
        evict_decrypted_media_for_messages(mls_group_id_hex, &existing_msgs);
    }
    MARMOT_MESSAGES.resolve().remove_entry(mls_group_id_hex);
    dms::set_room_archived(&dms::mls_read_key(mls_group_id_hex), true);
    if ACTIVE_MLS_GROUP
        .peek()
        .as_deref()
        .is_some_and(|a| a.eq_ignore_ascii_case(mls_group_id_hex))
    {
        *ACTIVE_MLS_GROUP.write() = None;
    }
    let _ = persist_messages_change(
        &pubkey_hex,
        Vec::new(),
        None,
        Some(mls_group_id_hex.to_string()),
        None,
    )
    .await;
    apply_drained_effects(&pubkey_hex, mutation.effects, false, session_gen).await;
    Ok(())
}

/// Entry point called by `dms/sync.rs` for EVERY unwrapped `kind 1059` gift wrap
/// whose inner rumor is a Marmot inbox kind (`442`, `444`, `461`, `1159`).
pub fn ingest_unwrapped_inbox_gift_wrap(
    gift_wrap_json: String,
    seal_json: String,
    rumor_json: String,
    wrap_event_id: String,
) {
    let already_handled = handled_welcomes_lock()
        .lock()
        .map(|h| h.contains(&wrap_event_id))
        .unwrap_or(false);
    if already_handled {
        return;
    }
    let already_seen = seen_events_lock()
        .lock()
        .map(|s| s.contains(&wrap_event_id))
        .unwrap_or(false);
    if already_seen {
        return;
    }
    if let Ok(mut in_flight) = in_flight_welcomes_lock().lock()
        && !in_flight.insert(wrap_event_id.clone())
    {
        return;
    }
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_ingest_inbox", async move {
        let wid = wrap_event_id.clone();
        let res = if auth_store::session_current(session_gen) {
            ingest_unwrapped_inbox_gift_wrap_async(
                gift_wrap_json,
                seal_json,
                rumor_json,
                wrap_event_id,
                true,
                session_gen,
            )
            .await
        } else {
            Ok(false)
        };
        if let Ok(mut in_flight) = in_flight_welcomes_lock().lock() {
            in_flight.remove(&wid);
        }
        if res.is_ok()
            && auth_store::session_current(session_gen)
            && let Ok(mut seen) = seen_events_lock().lock()
        {
            seen.insert(wid);
        }
    });
}

pub(super) async fn ingest_unwrapped_inbox_gift_wrap_async(
    gift_wrap_json: String,
    seal_json: String,
    rumor_json: String,
    wrap_event_id: String,
    notify_live: bool,
    session_gen: u64,
) -> Result<bool, String> {
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    let pubkey_hex = active_pubkey_hex()?;
    let res = match call_marmot_engine(MarmotWorkerRequest::IngestInboxGiftWrap {
        gift_wrap_json,
        seal_json,
        rumor_json,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::InboxIngest(r) => *r,
        _ => return Err("Unexpected response from Marmot IngestInboxGiftWrap".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    if res.outcome == "reinit_deferred" {
        return Err("reinit_deferred: waiting for predecessor group to settle".to_string());
    }
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    if let Some(groups) = res.groups {
        refresh_group_signal(groups);
    }
    refresh_pending_welcomes_signal(res.pending_welcomes).await;
    apply_drained_effects(&pubkey_hex, res.effects, notify_live, session_gen).await;

    if notify_live {
        if let Some(ref w) = res.welcome {
            let author_opt = w.welcomer_pubkey_hex.as_deref().filter(|s| !s.is_empty());
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                os_notify::NotifyKind::DirectMessage,
                &format!("mls-welcome-{}", w.welcome_id_hex),
                author_opt,
                Some(&w.mls_group_id_hex),
                w.created_at.max(1),
                None,
                "New encrypted group invitation",
                "You received an invitation to join an encrypted group",
                Some("/marmot"),
                false,
                true,
                false,
            );
        } else if let Some(ref joined) = res.auto_joined_group
            && joined.pending_confirmation
        {
            let author_opt = joined
                .welcomer_pubkey_hex
                .as_deref()
                .filter(|s| !s.is_empty());
            let route = format!("/marmot/{}", joined.mls_group_id_hex);
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                os_notify::NotifyKind::DirectMessage,
                &format!("mls-invite-{wrap_event_id}"),
                author_opt,
                Some(&joined.mls_group_id_hex),
                timestamp::now_secs().max(1),
                None,
                "New encrypted group invitation",
                "You received an invitation to join an encrypted group",
                Some(&route),
                false,
                true,
                false,
            );
        }
    }

    // External ratchet-tree (`0xF2E1`) Welcomes are parked durably in
    // `AccountPartition` and `MARMOT_PENDING_WELCOMES` until the user
    // explicitly accepts — never auto-fetch untrusted Blossom URLs on receipt.
    Ok(res.auto_joined_group.is_some() || res.welcome.is_some())
}


/// Compute the next persisted `marmot_inbox_watermark` value (`P1-30`):
/// clamps both stored and newly verified wrap timestamps to
/// `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS`, heals any pre-existing
/// future-skewed stored watermark, and advances strictly from unwrapped wraps
/// only when pagination and ingest succeeded.
pub(super) fn compute_inbox_watermark_update(
    raw_prev: u64,
    verified_wrap_timestamps: &[u64],
    now_secs: u64,
    pagination_ok: bool,
    any_ingest_failed: bool,
) -> Option<u64> {
    if !pagination_ok || any_ingest_failed {
        return None;
    }
    let ceiling = now_secs.saturating_add(MAX_SYNC_CURSOR_FUTURE_SKEW_SECS);
    let clamped_prev = raw_prev.min(ceiling);
    let mut next = clamped_prev;
    for &ts in verified_wrap_timestamps {
        next = next.max(ts.min(ceiling));
    }
    if next > clamped_prev || raw_prev > ceiling {
        Some(next)
    } else {
        None
    }
}

pub(super) async fn sync_pending_welcomes() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer to unwrap Welcomes".to_string())?
        .as_nostr_signer();

    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    if dm_relays.is_empty() && !relay::nip65::get_dm_relays_10050_only().is_empty() {
        log::warn!(
            "Skipping Welcome sync fallback: explicit kind-10050 DM relays configured but unreachable"
        );
        return Ok(0);
    }

    // Paginate backward across NIP-59 gift wraps (100/page, up to 10 pages)
    // down to our durable inbox watermark (clamped to `now + skew` on read)
    // minus a 48h NIP-59 timestamp-jitter margin (`P1-30`).
    const WELCOME_PAGE_LIMIT: usize = 100;
    const WELCOME_MAX_PAGES: usize = 10;
    const NIP59_JITTER_MARGIN_SECS: u64 = 2 * 24 * 60 * 60;
    let sync_now = timestamp::now_secs();
    let watermark_ceiling = sync_now.saturating_add(MAX_SYNC_CURSOR_FUTURE_SKEW_SECS);
    let watermark_key = format!("marmot_inbox_watermark_{}", pubkey_hex.to_ascii_lowercase());
    let raw_prev_watermark = secure_storage::get_secret(&watermark_key)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let prev_watermark = raw_prev_watermark.min(watermark_ceiling);
    let since_ts = (prev_watermark > 0)
        .then(|| Timestamp::from(prev_watermark.saturating_sub(NIP59_JITTER_MARGIN_SECS)));

    let mut wraps: Vec<Event> = Vec::new();
    let mut seen_wrap_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut until_ts: Option<Timestamp> = None;
    let mut pagination_ok = true;

    for _page in 0..WELCOME_MAX_PAGES {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let mut filter = Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(our_pk)
            .limit(WELCOME_PAGE_LIMIT);
        if let Some(s) = since_ts {
            filter = filter.since(s);
        }
        if let Some(u) = until_ts {
            filter = filter.until(u);
        }

        let page_events: Vec<Event> = if !dm_relays.is_empty() {
            match relay::connection::fetch_events_from_relays(
                &client,
                filter,
                dm_relays.clone(),
                Duration::from_secs(10),
            )
            .await
            {
                Ok(evs) => evs,
                Err(e) => {
                    if wraps.is_empty() {
                        return Err(format!("Fetch Welcome gift wraps failed: {e}"));
                    }
                    pagination_ok = false;
                    break;
                }
            }
        } else {
            match nostr_client::fetch(filter, nostr_client::FetchProfile::Std).await {
                Ok(evs) => evs.into_iter().collect(),
                Err(e) => {
                    if wraps.is_empty() {
                        return Err(format!("Fetch Welcome gift wraps failed: {e}"));
                    }
                    pagination_ok = false;
                    break;
                }
            }
        };
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }

        let page_len = page_events.len();
        let mut min_ts: Option<Timestamp> = None;
        let mut new_in_page = 0usize;
        for ev in page_events {
            min_ts = Some(match min_ts {
                Some(cur) if cur < ev.created_at => cur,
                _ => ev.created_at,
            });
            if seen_wrap_ids.insert(ev.id) {
                new_in_page += 1;
                wraps.push(ev);
            }
        }
        if page_len < WELCOME_PAGE_LIMIT || new_in_page == 0 {
            break;
        }
        let Some(oldest) = min_ts else {
            break;
        };
        if since_ts.is_some_and(|s| oldest <= s) {
            break;
        }
        let next_until = Timestamp::from(oldest.as_secs().saturating_sub(1));
        if until_ts.is_some_and(|prev| next_until >= prev) {
            break;
        }
        until_ts = Some(next_until);
    }
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }

    struct InFlightWelcomeGuard {
        wrap_id: String,
    }
    impl Drop for InFlightWelcomeGuard {
        fn drop(&mut self) {
            if let Ok(mut in_flight) = in_flight_welcomes_lock().lock() {
                in_flight.remove(&self.wrap_id);
            }
        }
    }

    let mut added = 0usize;
    let mut verified_wrap_timestamps: Vec<u64> = Vec::new();
    let mut any_ingest_failed = false;
    let mut pending_pairing: Vec<(u64, u16, String, InFlightWelcomeGuard)> = Vec::new();
    for wrap in wraps {
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let wrap_id = wrap.id.to_hex();
        let already_handled = handled_welcomes_lock()
            .lock()
            .map(|h| h.contains(&wrap_id))
            .unwrap_or(false);
        if already_handled {
            continue;
        }
        let already_seen = seen_events_lock()
            .lock()
            .map(|s| s.contains(&wrap_id))
            .unwrap_or(false);
        if already_seen {
            continue;
        }
        if let Ok(mut in_flight) = in_flight_welcomes_lock().lock()
            && !in_flight.insert(wrap_id.clone())
        {
            continue;
        }
        let guard = InFlightWelcomeGuard {
            wrap_id: wrap_id.clone(),
        };
        let Ok(raw) = dms::unwrap_gift_wrap_cached_with_raw(&*active_signer, &wrap).await else {
            continue;
        };
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let wrap_ts = wrap.created_at.as_secs();
        let rumor_kind = raw.unwrapped.rumor.kind.as_u16();
        if matches!(
            rumor_kind,
            KIND_PQ_WELCOME_RUMOR | KIND_WELCOME_RUMOR | KIND_GROUP_RECOVERY_RUMOR
        ) {
            match ingest_unwrapped_inbox_gift_wrap_async(
                wrap.as_json(),
                raw.seal_json,
                raw.rumor_json,
                wrap_id.clone(),
                false,
                session_gen,
            )
            .await
            {
                Ok(changed) => {
                    verified_wrap_timestamps.push(wrap_ts);
                    if auth_store::session_current(session_gen)
                        && let Ok(mut seen) = seen_events_lock().lock()
                    {
                        seen.insert(wrap_id);
                    }
                    if changed {
                        added += 1;
                    }
                }
                Err(e) => {
                    any_ingest_failed = true;
                    log::debug!("Pending Marmot Welcome ingest failed (will retry): {e}");
                }
            }
            drop(guard);
        } else if (452..=456).contains(&rumor_kind)
            && raw.unwrapped.sender.to_hex().eq_ignore_ascii_case(&pubkey_hex)
        {
            // Replay self-authored device-pairing SAS rumors (452..=456) instead of
            // dropping them during batch sync; sort chronologically before feeding MDK.
            verified_wrap_timestamps.push(wrap_ts);
            pending_pairing.push((
                raw.unwrapped.rumor.created_at.as_secs(),
                rumor_kind,
                raw.unwrapped.rumor.content,
                guard,
            ));
        } else {
            // Valid NIP-59 wrap authenticated for our account (e.g. non-Marmot DM).
            verified_wrap_timestamps.push(wrap_ts);
        }
    }

    pending_pairing.sort_compact_by_key(|(created_at, kind, _, _)| (*created_at, *kind));
    for (created_at, rumor_kind, content, guard) in pending_pairing {
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let wrap_id = guard.wrap_id.clone();
        match pairing_handle_message(rumor_kind, content, created_at).await {
            Ok(_) => {
                if auth_store::session_current(session_gen)
                    && let Ok(mut seen) = seen_events_lock().lock()
                {
                    seen.insert(wrap_id);
                }
                added += 1;
            }
            Err(e) => {
                any_ingest_failed = true;
                log::debug!(
                    "Pending Marmot pairing message (kind {rumor_kind}) handling failed: {e}"
                );
            }
        }
        drop(guard);
    }

    if let Some(next_watermark) = compute_inbox_watermark_update(
        raw_prev_watermark,
        &verified_wrap_timestamps,
        timestamp::now_secs(),
        pagination_ok,
        any_ingest_failed,
    ) && auth_store::session_current(session_gen)
    {
        let _ = secure_storage::set_secret(&watermark_key, &next_watermark.to_string());
    }

    Ok(added)
}

/// Seal and deliver outbound NIP-59 `kind 1159` group-recovery rumors
/// (`Request` / `Challenge` / `Grant`) to each target peer's `kind 10050`
/// inbox relays using wave delivery (`send_presigned_event_until_acks`).
pub(super) async fn dispatch_outbound_recovery_rumors(
    rumors: Vec<MarmotOutboundRecoveryRumor>,
    session_gen: u64,
) {
    if rumors.is_empty() || !auth_store::session_current(session_gen) {
        return;
    }
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let Some(active_signer) = signer::get_signer().map(|s| s.as_nostr_signer()) else {
        return;
    };
    for outbound in rumors {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(peer_pk) = PublicKey::parse(&outbound.recipient_pubkey_hex) else {
            continue;
        };
        let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
            .await
            .into_iter()
            .map(|u| u.to_string())
            .collect();
        if inbox_urls.is_empty() || !auth_store::session_current(session_gen) {
            continue;
        }
        let Ok((wrap, _seal)) =
            signer::gift_wrap_with_seal(&*active_signer, peer_pk, outbound.rumor).await
        else {
            log::debug!(
                "Failed NIP-59 gift-wrapping kind-1159 recovery rumor for {}",
                outbound.mls_group_id_hex
            );
            continue;
        };
        if !auth_store::session_current(session_gen) {
            return;
        }
        let _ = nostr_client::send_presigned_event_until_acks(
            wrap,
            inbox_urls,
            1,
            Duration::from_secs(10),
            Duration::from_secs(10),
            false,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_watermark_clamps_heals_and_refuses_advance_on_failed_ingest() {
        let now = 1_700_000_000u64;
        let ceiling = now + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS;

        // Future-skewed stored watermark heals down to ceiling even with empty wraps.
        assert_eq!(
            compute_inbox_watermark_update(now + 100_000, &[], now, true, false),
            Some(ceiling)
        );
        // Verified wrap with future-skewed timestamp is clamped to ceiling.
        assert_eq!(
            compute_inbox_watermark_update(now - 50, &[now + 50_000], now, true, false),
            Some(ceiling)
        );
        // Normal advancement on verified wrap.
        assert_eq!(
            compute_inbox_watermark_update(now - 50, &[now - 10], now, true, false),
            Some(now - 10)
        );
        // Must NOT advance if pagination or ingest failed.
        assert_eq!(
            compute_inbox_watermark_update(now - 50, &[now - 10], now, true, true),
            None
        );
        assert_eq!(
            compute_inbox_watermark_update(now - 50, &[now - 10], now, false, false),
            None
        );
    }

    #[test]
    fn classify_ratchet_tree_urls_separates_trusted_and_untrusted_hosts() {
        let trusted = vec!["https://blossom.primal.net".to_string()];
        let urls = vec![
            "https://blossom.primal.net/aaaa".to_string(),
            "https://evil-tracker.example/aaaa".to_string(),
            "https://xn--pple-43d.example/aaaa".to_string(),
            "http://insecure.example/aaaa".to_string(),
            "https://127.0.0.1/aaaa".to_string(),
        ];
        let (ok_trusted, ok_untrusted, untrusted_hosts) =
            classify_ratchet_tree_urls(&urls, &trusted);
        assert_eq!(ok_trusted, vec!["https://blossom.primal.net/aaaa"]);
        assert_eq!(
            ok_untrusted,
            vec![
                "https://evil-tracker.example/aaaa",
                "https://xn--pple-43d.example/aaaa"
            ]
        );
        assert_eq!(
            untrusted_hosts,
            vec![
                "\u{2066}evil-tracker.example\u{2069}",
                "\u{2066}\u{0430}pple.example (xn--pple-43d.example)\u{2069}",
            ]
        );
    }
}

