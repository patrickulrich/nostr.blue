use super::*;

/// Pending pairing sessions expire automatically after 1 hour (`P1-5`).
const PENDING_PAIRING_TIMEOUT_SECS: u64 = 3_600;

fn end_reason_to_failure_code(reason: &EndReason) -> String {
    match reason {
        EndReason::MismatchedCode | EndReason::Cancelled(CancelReason::MismatchedCode) => {
            "codes_differ".to_string()
        }
        EndReason::Timeout | EndReason::Cancelled(CancelReason::Timeout) => {
            "timed_out".to_string()
        }
        EndReason::UserCancelled => "user_cancelled".to_string(),
        EndReason::Cancelled(_) | EndReason::AnsweredElsewhere => {
            "cancelled_elsewhere".to_string()
        }
        EndReason::MismatchedCommitment
        | EndReason::MismatchedConfirm
        | EndReason::InvalidKey => "security_mismatch".to_string(),
    }
}

impl MdkAccountSession {
    // -----------------------------------------------------------------------
    // Device pairing (`marmot-pairing` SAS verification)
    // -----------------------------------------------------------------------

    pub(super) fn sas_to_dtos(code: &marmot_pairing::SasCode) -> Vec<MarmotSasEmoji> {
        code.emoji()
            .iter()
            .map(|e| MarmotSasEmoji {
                symbol: e.emoji.to_string(),
                description: e.description.to_string(),
            })
            .collect()
    }

    pub fn pairing_start_new_device(
        &mut self,
        kp_event_id_hex: &str,
        kp_ref_hex: &str,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let account = AccountKey::new(self.pubkey.to_bytes());
        let event_id = KeyPackageEventId::new(parse_hex_32("kp_event_id_hex", kp_event_id_hex)?);
        let kp_ref_bytes = hex::decode(kp_ref_hex.trim())
            .map_err(|e| format!("invalid kp_ref_hex: {e}"))?;
        let kp_ref = KeyPackageRef::new(kp_ref_bytes)
            .ok_or_else(|| "invalid KeyPackageRef length".to_string())?;

        let (pairing, req) = NewDevicePairing::start(account, event_id, kp_ref, now_secs);
        let session_id_hex = hex::encode(pairing.session_id().as_bytes());
        let msg = PairingMessage::Request(req);
        let kind = msg.kind();
        let content = msg.to_content();
        self.pairing_new = Some(pairing);
        self.pairing_started_at = Some(now_secs);

        let status = MarmotPairingStatus {
            session_id_hex,
            role: "new_device".to_string(),
            phase: "awaiting_answer".to_string(),
            sas_emojis: Vec::new(),
            peer_key_package_event_id_hex: None,
            peer_key_package_ref_hex: None,
            peer_slot_hex: None,
            device_group_id_hex: None,
            competing_requests: false,
            ready_to_link_group: false,
            failure_reason: None,
            started_at: Some(now_secs),
        };
        Ok((Some(status), Some(kind), Some(content), Vec::new()))
    }

    pub(super) fn persist_device_group_welcome_expectation(
        &mut self,
        link: &marmot_pairing::ConfirmedLink,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let expectation = DeviceGroupWelcomeExpectation {
            group_id: link.device_group_id.clone(),
            sender_signature_key: link.welcome_sender_key.as_slice().to_vec(),
            key_package_ref: link.key_package_ref.as_slice().to_vec(),
            expires_at: now_secs.saturating_add(DEVICE_LINK_WELCOME_WINDOW_SECS),
        };
        self.engine_mut()?
            .expect_device_group_welcome(&expectation)
            .map_err(|e| format!("expect_device_group_welcome failed: {e}"))?;
        self.pending_pairing_device_group_id = Some(link.device_group_id.clone());
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting pairing expectation partition ops: {e}"))
    }

    pub(super) fn withdraw_pending_device_group_expectation(&mut self) -> Vec<StoragePartitionOp> {
        if let Some(gid) = self.pending_pairing_device_group_id.take() {
            if let Ok(engine) = self.engine_mut() {
                let _ = engine.withdraw_device_group_welcome(&gid);
            }
            return self
                .storage
                .take_dirty_partition_ops()
                .unwrap_or_default();
        }
        Vec::new()
    }

    pub fn pairing_handle_message(
        &mut self,
        kind: u16,
        content: &str,
        created_at: u64,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let msg = PairingMessage::from_content(kind, content)
            .map_err(|e| format!("invalid pairing message: {e}"))?;

        if let Some(new_dev) = self.pairing_new.as_mut() {
            let ev = new_dev.receive(&msg, now_secs);
            let session_id_hex = hex::encode(new_dev.session_id().as_bytes());
            let sas_emojis = new_dev
                .code(now_secs)
                .map(Self::sas_to_dtos)
                .unwrap_or_default();
            let peer_slot_hex = new_dev
                .existing_device_slot()
                .map(|s| hex::encode(s.as_bytes()));
            let device_group_id_hex = new_dev
                .linked()
                .map(|l| hex::encode(l.device_group_id.as_slice()));

            let (phase, outbound, linked_for_expect, is_ended, failure_reason) = match ev {
                NewDeviceEvent::Reveal(reveal) => (
                    "comparing".to_string(),
                    Some(PairingMessage::Reveal(reveal)),
                    None,
                    false,
                    None,
                ),
                NewDeviceEvent::PeerConfirmed => {
                    ("peer_confirmed".to_string(), None, None, false, None)
                }
                NewDeviceEvent::Linked { confirm, link } => (
                    "linked".to_string(),
                    Some(PairingMessage::Confirm(confirm)),
                    Some(link),
                    false,
                    None,
                ),
                NewDeviceEvent::Ended { reason, cancel } => (
                    "ended".to_string(),
                    cancel.map(PairingMessage::Cancel),
                    None,
                    true,
                    Some(end_reason_to_failure_code(&reason)),
                ),
                NewDeviceEvent::Ignored(_) => return Ok((None, None, None, Vec::new())),
            };
            let started_at = self.pairing_started_at;
            let partition_ops = if let Some(ref link) = linked_for_expect {
                // Persist `DeviceGroupWelcomeExpectation` BEFORE returning `Confirm (455)`.
                let ops = self.persist_device_group_welcome_expectation(link, now_secs)?;
                self.pairing_new = None;
                self.pairing_started_at = None;
                ops
            } else if is_ended {
                self.pairing_new = None;
                self.pairing_started_at = None;
                self.withdraw_pending_device_group_expectation()
            } else {
                Vec::new()
            };
            let (out_kind, out_content) = match outbound {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((
                Some(MarmotPairingStatus {
                    session_id_hex,
                    role: "new_device".to_string(),
                    phase,
                    sas_emojis,
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex,
                    device_group_id_hex: linked_for_expect
                        .as_ref()
                        .map(|l| hex::encode(l.device_group_id.as_slice()))
                        .or(device_group_id_hex),
                    competing_requests: false,
                    ready_to_link_group: false,
                    failure_reason,
                    started_at,
                }),
                out_kind,
                out_content,
                partition_ops,
            ));
        }

        let account = AccountKey::new(self.pubkey.to_bytes());
        let own_slot = SlotId::new(self.primary_kp_slot);
        let existing = self
            .pairing_existing
            .get_or_insert_with(|| ExistingDevicePairing::new(account, own_slot));
        let ev = existing.receive(&msg, created_at, now_secs);

        match ev {
            ExistingDeviceEvent::Requested {
                session_id,
                competing,
            } => {
                self.active_existing_session_id = Some(session_id);
                self.pairing_started_at = Some(now_secs);
                let live = existing
                    .live_requests(now_secs)
                    .into_iter()
                    .find(|r| r.session_id == session_id);
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "requested".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: live
                        .as_ref()
                        .map(|l| hex::encode(l.key_package_event_id.as_bytes())),
                    peer_key_package_ref_hex: live
                        .map(|l| hex::encode(l.key_package_ref.as_slice())),
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: competing,
                    ready_to_link_group: false,
                    failure_reason: None,
                    started_at: Some(now_secs),
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::CodeReady { session_id } => {
                self.active_existing_session_id = Some(session_id);
                let sas_emojis = existing
                    .code(&session_id, now_secs)
                    .map(Self::sas_to_dtos)
                    .unwrap_or_default();
                let competing = existing.competing_requests(now_secs);
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "comparing".to_string(),
                    sas_emojis,
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: competing,
                    ready_to_link_group: false,
                    failure_reason: None,
                    started_at: self.pairing_started_at,
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::Linked(link) => {
                let own_slot_hex = hex::encode(self.primary_kp_slot);
                let peer_slot_hex = self
                    .pairing_peer_slot
                    .take()
                    .filter(|(sid, _)| *sid == link.session_id)
                    .map(|(_, slot)| slot)
                    .filter(|slot| !slot.eq_ignore_ascii_case(&own_slot_hex));
                let started_at = self.pairing_started_at.take();
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(link.session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "linked".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: Some(hex::encode(
                        link.key_package_event_id.as_bytes(),
                    )),
                    peer_key_package_ref_hex: Some(hex::encode(link.key_package_ref.as_slice())),
                    peer_slot_hex,
                    device_group_id_hex: Some(hex::encode(link.device_group_id.as_slice())),
                    competing_requests: false,
                    ready_to_link_group: true,
                    failure_reason: None,
                    started_at,
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::Ended {
                session_id,
                reason,
                cancel,
            } => {
                if self
                    .pairing_peer_slot
                    .as_ref()
                    .is_some_and(|(sid, _)| *sid == session_id)
                {
                    self.pairing_peer_slot = None;
                }
                let started_at = self.pairing_started_at.take();
                let (out_kind, out_content) = match cancel.map(PairingMessage::Cancel) {
                    Some(m) => (Some(m.kind()), Some(m.to_content())),
                    None => (None, None),
                };
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "ended".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: false,
                    ready_to_link_group: false,
                    failure_reason: Some(end_reason_to_failure_code(&reason)),
                    started_at,
                };
                Ok((Some(status), out_kind, out_content, Vec::new()))
            }
            ExistingDeviceEvent::Ignored(_) => Ok((None, None, None, Vec::new())),
        }
    }

    pub fn pairing_answer_existing_device(
        &mut self,
        kp_event_id_hex: &str,
        kp_ref_hex: &str,
        peer_kp_event: Option<Event>,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let session_id = self
            .active_existing_session_id
            .ok_or_else(|| "no active pairing request to answer".to_string())?;

        // When the caller supplies the fetched kind-30443 event from relays,
        // verify its BIP-340 signature, account ownership, TLS KeyPackage, and
        // exact KeyPackageRef before answering the pairing request.
        let (verified_eid_hex, verified_ref_hex, peer_slot_hex) = if let Some(ev) = peer_kp_event {
            if ev.verify().is_err() {
                return Err("new device KeyPackage event failed BIP-340 signature check".to_string());
            }
            if !ev.pubkey.to_hex().eq_ignore_ascii_case(&self.pubkey_hex) {
                return Err("new device KeyPackage event belongs to a different account".to_string());
            }
            let (parsed, _, _) =
                Self::parse_valid_peer_candidates(std::slice::from_ref(&ev), &[], now_secs);
            let Some((_, meta, slot_id, _)) = parsed.into_iter().next() else {
                return Err("new device KeyPackage is invalid or expired".to_string());
            };
            if !meta.credential_identity_hex.eq_ignore_ascii_case(&self.pubkey_hex) {
                return Err("new device KeyPackage credential does not match account".to_string());
            }
            let suite = Ciphersuite::try_from(meta.ciphersuite)
                .map_err(|_| format!("unsupported KeyPackage ciphersuite 0x{:04x}", meta.ciphersuite))?;
            let parsed_peer_slot = parse_hex_32("peer_slot_hex", &slot_id)?;
            if parsed_peer_slot == self.primary_kp_slot {
                return Err(
                    "cannot pair a device with its own primary slot (peer_slot matches primary_kp_slot)"
                        .to_string(),
                );
            }
            self.pairing_peer_ciphersuite = Some(suite);
            (ev.id.to_hex(), meta.key_package_ref_hex, Some(slot_id.to_ascii_lowercase()))
        } else {
            self.pairing_peer_ciphersuite = None;
            (
                kp_event_id_hex.trim().to_ascii_lowercase(),
                kp_ref_hex.trim().to_ascii_lowercase(),
                None,
            )
        };

        let event_id = KeyPackageEventId::new(parse_hex_32("kp_event_id_hex", &verified_eid_hex)?);
        let kp_ref_bytes = hex::decode(&verified_ref_hex)
            .map_err(|e| format!("invalid kp_ref_hex: {e}"))?;
        let kp_ref = KeyPackageRef::new(kp_ref_bytes)
            .ok_or_else(|| "invalid KeyPackageRef length".to_string())?;
        let existing = self
            .pairing_existing
            .as_mut()
            .ok_or_else(|| "existing-device pairing state missing".to_string())?;
        let published = PublishedKeyPackage {
            event_id,
            key_package_ref: kp_ref,
        };
        let answer = existing
            .answer(&session_id, &published, now_secs)
            .map_err(|e| format!("pairing answer failed: {e}"))?;
        self.pairing_peer_slot = peer_slot_hex
            .as_ref()
            .map(|slot| (session_id, slot.clone()));
        let msg = PairingMessage::Answer(answer);
        Ok((
            Some(MarmotPairingStatus {
                session_id_hex: hex::encode(session_id.as_bytes()),
                role: "existing_device".to_string(),
                phase: "answered".to_string(),
                sas_emojis: Vec::new(),
                peer_key_package_event_id_hex: Some(verified_eid_hex),
                peer_key_package_ref_hex: Some(verified_ref_hex),
                peer_slot_hex,
                device_group_id_hex: None,
                competing_requests: false,
                ready_to_link_group: false,
                failure_reason: None,
                started_at: self.pairing_started_at,
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
            Vec::new(),
        ))
    }

    pub fn pairing_confirm_sas(
        &mut self,
        device_group_id_hex: Option<&str>,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        if let Some(new_dev) = self.pairing_new.as_mut() {
            let res = new_dev
                .confirm_match(now_secs)
                .map_err(|e| format!("pairing confirm_match failed: {e}"))?;
            let session_id_hex = hex::encode(new_dev.session_id().as_bytes());
            let peer_slot_hex = new_dev
                .existing_device_slot()
                .map(|s| hex::encode(s.as_bytes()));
            match res {
                NewDeviceConfirmation::Waiting => {
                    return Ok((
                        Some(MarmotPairingStatus {
                            session_id_hex,
                            role: "new_device".to_string(),
                            phase: "waiting_for_peer_confirm".to_string(),
                            sas_emojis: Vec::new(),
                            peer_key_package_event_id_hex: None,
                            peer_key_package_ref_hex: None,
                            peer_slot_hex,
                            device_group_id_hex: None,
                            competing_requests: false,
                            ready_to_link_group: false,
                            failure_reason: None,
                            started_at: self.pairing_started_at,
                        }),
                        None,
                        None,
                        Vec::new(),
                    ));
                }
                NewDeviceConfirmation::Linked { confirm, link } => {
                    // Persist `DeviceGroupWelcomeExpectation` BEFORE publishing `Confirm (455)`.
                    let partition_ops =
                        self.persist_device_group_welcome_expectation(&link, now_secs)?;
                    self.pairing_new = None;
                    let started_at = self.pairing_started_at.take();
                    let msg = PairingMessage::Confirm(confirm);
                    return Ok((
                        Some(MarmotPairingStatus {
                            session_id_hex,
                            role: "new_device".to_string(),
                            phase: "linked".to_string(),
                            sas_emojis: Vec::new(),
                            peer_key_package_event_id_hex: None,
                            peer_key_package_ref_hex: None,
                            peer_slot_hex: Some(hex::encode(link.existing_device_slot.as_bytes())),
                            device_group_id_hex: Some(hex::encode(link.device_group_id.as_slice())),
                            competing_requests: false,
                            ready_to_link_group: false,
                            failure_reason: None,
                            started_at,
                        }),
                        Some(msg.kind()),
                        Some(msg.to_content()),
                        partition_ops,
                    ));
                }
            }
        }

        let session_id = self
            .active_existing_session_id
            .ok_or_else(|| "no active pairing session to confirm".to_string())?;
        let gid = match device_group_id_hex {
            Some(h) if !h.trim().is_empty() => parse_group_id(h)?,
            _ => {
                if let Ok(Some(existing_dg)) = self.storage.trusted_device_group_id() {
                    existing_dg
                } else {
                    let mut random_gid = [0u8; 32];
                    getrandom::getrandom(&mut random_gid)
                        .map_err(|e| format!("entropy error creating device group id: {e}"))?;
                    GroupId::new(random_gid.to_vec())
                }
            }
        };
        // Resolve exact MLS signature key for the target device group's ciphersuite
        // (existing device group's suite or the verified peer KeyPackage's suite).
        let target_suite = self
            .engine()?
            .group_ciphersuite(&gid)
            .ok()
            .or(self.pairing_peer_ciphersuite)
            .unwrap_or(Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519);
        let own_sig_bytes = self
            .engine()?
            .own_signature_key_for_ciphersuite(target_suite)
            .map_err(|e| format!("failed resolving own signature key for {target_suite:?}: {e}"))?;
        let sig_key = SignatureKey::new(own_sig_bytes)
            .ok_or_else(|| "own MLS signature key length invalid".to_string())?;
        let existing = self
            .pairing_existing
            .as_mut()
            .ok_or_else(|| "existing-device pairing state missing".to_string())?;
        let confirm = existing
            .confirm_link(&session_id, gid.clone(), sig_key, now_secs)
            .map_err(|e| format!("pairing confirm_link failed: {e}"))?;
        let msg = PairingMessage::Confirm(confirm);
        Ok((
            Some(MarmotPairingStatus {
                session_id_hex: hex::encode(session_id.as_bytes()),
                role: "existing_device".to_string(),
                phase: "awaiting_new_device_confirm".to_string(),
                sas_emojis: Vec::new(),
                peer_key_package_event_id_hex: None,
                peer_key_package_ref_hex: None,
                peer_slot_hex: None,
                device_group_id_hex: Some(hex::encode(gid.as_slice())),
                competing_requests: false,
                ready_to_link_group: false,
                failure_reason: None,
                started_at: self.pairing_started_at,
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
            Vec::new(),
        ))
    }

    /// Report that the 7-emoji SAS verification codes differ (`CodesDiffer`),
    /// sending a `Cancel(MismatchedCode)` wire event so the peer distinguishes
    /// an active MITM/mismatch warning from an ordinary cancel.
    pub fn pairing_report_sas_mismatch(&mut self, now_secs: u64) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let partition_ops = self.withdraw_pending_device_group_expectation();
        self.pairing_peer_ciphersuite = None;
        self.pairing_peer_slot = None;
        let started_at = self.pairing_started_at.take();

        if let Some(mut new_dev) = self.pairing_new.take() {
            let sid_hex = hex::encode(new_dev.session_id().as_bytes());
            let cancel = new_dev
                .reject_match(now_secs)
                .ok()
                .or_else(|| new_dev.cancel())
                .map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((
                Some(MarmotPairingStatus {
                    session_id_hex: sid_hex,
                    role: "new_device".to_string(),
                    phase: "ended".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: false,
                    ready_to_link_group: false,
                    failure_reason: Some("codes_differ".to_string()),
                    started_at,
                }),
                k,
                c,
                partition_ops,
            ));
        }

        if let Some(session_id) = self.active_existing_session_id.take()
            && let Some(existing) = self.pairing_existing.as_mut()
        {
            let sid_hex = hex::encode(session_id.as_bytes());
            let cancel = existing
                .reject_link(&session_id, now_secs)
                .ok()
                .or_else(|| existing.cancel(&session_id))
                .map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((
                Some(MarmotPairingStatus {
                    session_id_hex: sid_hex,
                    role: "existing_device".to_string(),
                    phase: "ended".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: false,
                    ready_to_link_group: false,
                    failure_reason: Some("codes_differ".to_string()),
                    started_at,
                }),
                k,
                c,
                partition_ops,
            ));
        }

        Ok((None, None, None, partition_ops))
    }

    /// Expire any in-flight SAS pairing session older than 1 hour (`LinkFailed`).
    pub(super) fn expire_stale_pairing_sessions(&mut self, now_secs: u64) {
        if let Some(ref mut new_dev) = self.pairing_new
            && (new_dev.expire(now_secs).is_some()
                || self
                    .pairing_started_at
                    .is_some_and(|s| now_secs >= s.saturating_add(PENDING_PAIRING_TIMEOUT_SECS)))
        {
            self.pairing_new = None;
            self.pairing_started_at = None;
            let _ = self.withdraw_pending_device_group_expectation();
        }
        if let Some(ref mut existing) = self.pairing_existing {
            let _ = existing.expire(now_secs);
            if self
                .pairing_started_at
                .is_some_and(|s| now_secs >= s.saturating_add(PENDING_PAIRING_TIMEOUT_SECS))
            {
                self.active_existing_session_id = None;
                self.pairing_peer_slot = None;
                self.pairing_peer_ciphersuite = None;
                self.pairing_started_at = None;
            }
        }
    }

    pub fn pairing_cancel(&mut self) -> Result<PairingStepOutcome, String> {
        let partition_ops = self.withdraw_pending_device_group_expectation();
        self.pairing_peer_ciphersuite = None;
        self.pairing_peer_slot = None;
        self.pairing_started_at = None;
        if let Some(mut new_dev) = self.pairing_new.take() {
            let cancel = new_dev.cancel().map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c, partition_ops));
        }
        if let Some(session_id) = self.active_existing_session_id.take()
            && let Some(existing) = self.pairing_existing.as_mut()
        {
            let cancel = existing.cancel(&session_id).map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c, partition_ops));
        }
        Ok((None, None, None, partition_ops))
    }

    /// Found the account's `0x800e` device group (with `CreateGroupOptions::chosen`
    /// and `FoundingLink`) or commit `SendIntent::LinkDevice` into an existing
    /// device group once SAS pairing reaches `Linked`.
    pub fn pairing_link_device_commit(
        &mut self,
        device_group_id_hex: &str,
        peer_kp_event: Event,
        peer_slot_hex: &str,
        relays: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotDeviceLinkResult, String> {
        self.pairing_link_device_commit_with_options(
            device_group_id_hex,
            peer_kp_event,
            peer_slot_hex,
            relays,
            now_secs,
            None,
            None,
            None,
            None,
            true,
            true,
        )
    }

    /// Full options variant of [`Self::pairing_link_device_commit`] carrying
    /// real platform names, user-editable labels, and `add_to_all_chats` /
    /// `bring_history` settings.
    #[allow(clippy::too_many_arguments)]
    pub fn pairing_link_device_commit_with_options(
        &mut self,
        device_group_id_hex: &str,
        peer_kp_event: Event,
        peer_slot_hex: &str,
        relays: Vec<String>,
        now_secs: u64,
        own_label: Option<String>,
        own_platform: Option<String>,
        peer_label: Option<String>,
        peer_platform: Option<String>,
        add_to_all_chats: bool,
        bring_history: bool,
    ) -> Result<MarmotDeviceLinkResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(device_group_id_hex)?;
        if peer_kp_event.verify().is_err() {
            return Err("peer KeyPackage event failed BIP-340 signature verification".to_string());
        }
        if !peer_kp_event
            .pubkey
            .to_hex()
            .eq_ignore_ascii_case(&self.pubkey_hex)
        {
            return Err("peer KeyPackage event does not belong to this account".to_string());
        }
        let peer_client_tag = peer_kp_event.tags.iter().find_map(|t| {
            let s = t.as_slice();
            if s.first().map(String::as_str) == Some("client") {
                s.get(1).cloned().filter(|v| !v.trim().is_empty())
            } else {
                None
            }
        });
        let (parsed, _, _) = Self::parse_valid_peer_candidates(&[peer_kp_event], &[], now_secs);
        let Some((peer_kp, peer_meta, parsed_slot_id, _)) = parsed.into_iter().next() else {
            return Err("peer KeyPackage is invalid or expired".to_string());
        };
        let slot_hex = if peer_slot_hex.trim().is_empty() {
            parsed_slot_id
        } else {
            peer_slot_hex.trim().to_ascii_lowercase()
        };
        let peer_slot: DeviceSlotId = parse_hex_32("peer_slot_hex", &slot_hex)?;
        if peer_slot == self.primary_kp_slot {
            return Err(
                "cannot link device to its own primary slot (peer_slot matches primary_kp_slot)"
                    .to_string(),
            );
        }
        let peer_kp_ref_bytes = hex::decode(&peer_meta.key_package_ref_hex)
            .map_err(|e| format!("invalid peer key_package_ref_hex: {e}"))?;
        let mut peer_rename_id = [0u8; 16];
        getrandom::getrandom(&mut peer_rename_id)
            .map_err(|e| format!("entropy error: {e}"))?;
        let resolved_peer_label = peer_label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Linked Device".to_string());
        let resolved_peer_platform = peer_platform
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "linked".to_string());
        let peer_entry = DeviceEntryV1 {
            label: resolved_peer_label,
            rename_id: Some(peer_rename_id),
            client: peer_client_tag.unwrap_or_else(|| KEY_PACKAGE_CLIENT_NAME.to_string()),
            platform: resolved_peer_platform,
            linked_at: now_secs,
            linked_by: Some(self.primary_kp_slot),
            settings: DeviceSettingsV1 {
                add_to_all_chats,
                bring_history,
                keep_while_inactive: true,
            },
            status: DeviceStatusV1::Active,
            announced_key_package: Some(peer_kp_ref_bytes),
            tag_signature_key: Some(peer_meta.leaf_signature_key.clone()),
            history_key: None,
        };
        let roster_update = encode_device_roster_update_v1(
            &DeviceRosterUpdateV1::new(vec![DeviceRosterOperationV1::SetDevice(
                peer_slot,
                peer_entry,
            )])
            .map_err(|e| format!("invalid device roster update: {e}"))?,
        )
        .map_err(|e| format!("failed encoding device roster update: {e}"))?;

        let deliver_until = MdkTimestamp(now_secs.saturating_add(DEVICE_LINK_WELCOME_WINDOW_SECS));

        // Existing device group -> stage `SendIntent::LinkDevice` commit.
        if self.storage.get_group(&gid).is_ok() {
            let send_res = self
                .engine_mut()?
                .send(SendIntent::LinkDevice {
                    group_id: gid.clone(),
                    key_package: peer_kp,
                    roster_update,
                    deliver_until,
                })
                .map_err(|e| format!("SendIntent::LinkDevice failed: {e}"))?;
            let (commit_event_445, pending_ref, raw_welcomes) = match send_res {
                SendResult::GroupEvolution {
                    msg,
                    welcomes,
                    pending,
                } => (
                    Some(transport_message_to_nostr_event(&msg)?),
                    Some(pending.as_u64()),
                    welcomes,
                ),
                other => {
                    return Err(format!("unexpected SendResult for LinkDevice: {other:?}"));
                }
            };
            let welcomes = self.convert_outbound_welcomes(raw_welcomes, now_secs)?;
            let _ = self.storage.set_trusted_device_group_id(Some(&gid));
            let _ = self.engine_mut()?.set_device_tag_group(Some(gid.clone()));
            let group_relays = self
                .extract_group_summary(&gid)
                .map(|g| g.relays)
                .unwrap_or_default();
            let effects = self.drain_effects(now_secs)?;
            let groups = self.list_groups();
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok(MarmotDeviceLinkResult {
                is_founding: false,
                device_group_id_hex: hex::encode(gid.as_slice()),
                commit_event_445,
                pending_ref,
                welcomes,
                group_relays,
                groups,
                partition_ops,
                effects,
            });
        }

        // Founding a new `0x800e` device group with `CreateGroupOptions::chosen` + `FoundingLink`.
        let suite = Ciphersuite::try_from(peer_meta.ciphersuite).map_err(|_| {
            format!(
                "unsupported device group ciphersuite 0x{:04x}",
                peer_meta.ciphersuite
            )
        })?;
        let own_sig_key = self
            .engine()?
            .own_signature_key_for_ciphersuite(suite)
            .map_err(|e| format!("failed resolving founder signature key: {e}"))?;
        let mut leaf_tag_key = [0u8; 32];
        getrandom::getrandom(&mut leaf_tag_key).map_err(|e| format!("entropy error: {e}"))?;
        let mut founder_rename_id = [0u8; 16];
        getrandom::getrandom(&mut founder_rename_id).map_err(|e| format!("entropy error: {e}"))?;
        // Use the device group's actual ciphersuite for the founder's
        // `announced_key_package` (falling back to primary `0x0001` only if absent).
        let own_announced_kp = self
            .storage
            .key_package_lifecycle(u16::from(suite))
            .ok()
            .flatten()
            .and_then(|l| l.current_key_package_ref)
            .or_else(|| {
                self.storage
                    .key_package_lifecycle(CIPHERSUITE_CLASSICAL_0X0001)
                    .ok()
                    .flatten()
                    .and_then(|l| l.current_key_package_ref)
            });
        let own_history_key = self
            .engine()
            .ok()
            .and_then(|e| e.history_public_key_for_ciphersuite(suite).ok());
        let resolved_own_label = own_label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Primary Device".to_string());
        let resolved_own_platform = own_platform
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "primary".to_string());
        let mut devices = BTreeMap::new();
        devices.insert(
            self.primary_kp_slot,
            DeviceEntryV1 {
                label: resolved_own_label,
                rename_id: Some(founder_rename_id),
                client: KEY_PACKAGE_CLIENT_NAME.to_string(),
                platform: resolved_own_platform,
                linked_at: now_secs,
                linked_by: None,
                settings: DeviceSettingsV1 {
                    add_to_all_chats: true,
                    bring_history: false,
                    keep_while_inactive: true,
                },
                status: DeviceStatusV1::Active,
                announced_key_package: own_announced_kp,
                tag_signature_key: Some(own_sig_key),
                history_key: own_history_key,
            },
        );
        let initial_roster = DeviceRosterV1 {
            leaf_tag_key: Zeroizing::new(leaf_tag_key),
            devices,
            rejected_slots: BTreeMap::new(),
            account: AccountEntryV1::default(),
        };
        let roster_bytes = encode_device_roster_v1(&initial_roster)
            .map_err(|e| format!("failed encoding founding DeviceRosterV1: {e}"))?;
        leaf_tag_key.zeroize();

        let clean_relays: Vec<String> = relays
            .into_iter()
            .map(|r| r.trim().to_string())
            .filter(|r| validate_nostr_relay_url(r).is_ok())
            .collect();
        if clean_relays.is_empty() {
            return Err("at least one valid relay URL is required to found a device group".to_string());
        }
        let mut nostr_gid = [0u8; 32];
        getrandom::getrandom(&mut nostr_gid).map_err(|e| format!("entropy error: {e}"))?;
        let routing_bytes = encode_nostr_routing_v1(&NostrRoutingV1 {
            nostr_group_id: nostr_gid,
            relays: clean_relays.clone(),
        })
        .map_err(|e| format!("failed encoding NostrRoutingV1: {e}"))?;

        let req = CreateGroupRequest {
            name: "Linked Devices".to_string(),
            description: "Encrypted account device sync group".to_string(),
            members: vec![peer_kp],
            required_features: Vec::new(),
            app_components: vec![
                AppComponentData {
                    component_id: NOSTR_ROUTING_COMPONENT_ID,
                    data: routing_bytes,
                },
                AppComponentData {
                    component_id: DEVICE_ROSTER_COMPONENT_ID,
                    data: roster_bytes,
                },
            ],
            initial_admins: Vec::new(),
        };
        let options = CreateGroupOptions {
            ciphersuite: Some(u16::from(suite)),
            optional_app_components: Vec::new(),
            siblings: Vec::new(),
            chosen: Some(ChosenGroup {
                group_id: gid.clone(),
                link: Some(FoundingLink {
                    welcome_deliver_until: deliver_until,
                    roster_update: Some(roster_update),
                }),
            }),
        };

        let (created_gid, send_res) = self
            .engine_mut()?
            .create_group_with_options(req, options, None, None)
            .map_err(|e| format!("founding device group failed: {e}"))?;
        let raw_welcomes = match send_res {
            SendResult::FoundingGroupCreated { welcomes } => welcomes,
            other => {
                return Err(format!(
                    "unexpected SendResult founding device group: {other:?}"
                ));
            }
        };
        let welcomes = self.convert_outbound_welcomes(raw_welcomes, now_secs)?;
        self.storage
            .set_trusted_device_group_id(Some(&created_gid))
            .map_err(|e| format!("failed storing trusted_device_group_id: {e}"))?;
        let _ = self
            .engine_mut()?
            .set_device_tag_group(Some(created_gid.clone()));
        if is_post_quantum_ciphersuite_id(u16::from(suite)) {
            let _ = self.storage.update_pq_seed_state(|st| {
                st.holds_account_key = true;
                st.seed_hold_until = None;
            });
        }
        let _ = self.storage.with_small_state_mut(|_, _, schedule| {
            schedule.started = true;
        });
        let effects = self.drain_effects(now_secs)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotDeviceLinkResult {
            is_founding: true,
            device_group_id_hex: hex::encode(created_gid.as_slice()),
            commit_event_445: None,
            pending_ref: None,
            welcomes,
            group_relays: clean_relays,
            groups,
            partition_ops,
            effects,
        })
    }

}
