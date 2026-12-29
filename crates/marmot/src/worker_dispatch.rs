//! Shared request/response RPC dispatcher for [`MdkAccountSession`].
//!
//! Invoked directly in-process (on a blocking thread) on native platforms and
//! via `nostrblue-marmot-wasm` inside `/marmot-worker.js` on Web WASM,
//! guaranteeing identical MDK / OpenMLS state transitions across all targets.

use crate::mdk_facade::MdkAccountSession;
use nostrblue_protocol::marmot_types::{
    MarmotDrainedEffects, MarmotInitResult, MarmotWorkerRequest, MarmotWorkerResponse,
};

/// Dispatch one [`MarmotWorkerRequest`] against an in-memory `Option<MdkAccountSession>`.
pub fn dispatch_worker_request(
    slot: &mut Option<MdkAccountSession>,
    req: MarmotWorkerRequest,
) -> Result<MarmotWorkerResponse, String> {
    match req {
        MarmotWorkerRequest::Init {
            pubkey_hex,
            loaded,
            now_secs,
        } => {
            if let Some(existing) = slot.as_ref()
                && existing.identity_pubkey_hex().eq_ignore_ascii_case(&pubkey_hex)
                && existing.is_ready()
            {
                let owned_key_packages = existing.list_owned_key_packages(now_secs);
                let active_kp_ref_hex = owned_key_packages.first().map(|kp| kp.kp_ref_hex.clone());
                return Ok(MarmotWorkerResponse::Init(Box::new(MarmotInitResult {
                    identity_pubkey_hex: existing.identity_pubkey_hex().to_string(),
                    ready: true,
                    needs_proofs: Vec::new(),
                    proof_created_at: now_secs,
                    groups: existing.list_groups(),
                    handled_welcome_ids: existing
                        .storage()
                        .handled_welcome_ids()
                        .unwrap_or_default(),
                    active_kp_ref_hex,
                    owned_key_packages,
                    pending_welcomes: existing.list_pending_welcomes(),
                    partition_ops: Vec::new(),
                    effects: MarmotDrainedEffects::default(),
                })));
            }

            let (session, init_res) = MdkAccountSession::init(&pubkey_hex, &loaded, now_secs)?;
            *slot = Some(session);
            Ok(MarmotWorkerResponse::Init(Box::new(init_res)))
        }
        MarmotWorkerRequest::SupplySignedProofs {
            signed_events,
            proof_created_at,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.supply_signed_proofs(signed_events, proof_created_at)?;
            Ok(MarmotWorkerResponse::Init(Box::new(res)))
        }
        MarmotWorkerRequest::ReloadPartitions { loaded, now_secs } => {
            let pubkey_hex = slot
                .as_ref()
                .map(|s| s.identity_pubkey_hex().to_string())
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (session, init_res) = MdkAccountSession::init(&pubkey_hex, &loaded, now_secs)?;
            *slot = Some(session);
            Ok(MarmotWorkerResponse::Init(Box::new(init_res)))
        }
        MarmotWorkerRequest::Reset => {
            *slot = None;
            Ok(MarmotWorkerResponse::Ok)
        }
        MarmotWorkerRequest::GenerateKeyPackages {
            ciphersuite,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (packages, partition_ops) =
                session.generate_key_packages(ciphersuite, now_secs)?;
            Ok(MarmotWorkerResponse::KeyPackages {
                packages,
                partition_ops,
            })
        }
        MarmotWorkerRequest::CreateGroup {
            name,
            description,
            relays,
            extra_admins,
            founding_member_kps,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.create_group(
                name,
                description,
                relays,
                extra_admins,
                founding_member_kps,
                ciphersuite,
                retention_secs,
                blossom_endpoints,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex,
            candidates,
            initial_admins,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (bundle, group_relays, partition_ops, effects) = session.stage_add_member(
                &mls_group_id_hex,
                &candidates,
                &initial_admins,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedAddMember {
                bundle: Box::new(bundle),
                group_relays,
                partition_ops,
                effects,
            })
        }
        MarmotWorkerRequest::ConfirmPublished {
            mls_group_id_hex,
            pending_ref,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.confirm_published(&mls_group_id_hex, pending_ref)?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::PublishFailed {
            mls_group_id_hex,
            pending_ref,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.publish_failed(&mls_group_id_hex, pending_ref)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::ConfirmQueuedOutboundIntent { intent_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.confirm_queued_outbound_intent(&intent_id_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::RetryQueuedOutboundIntent {
            mls_group_id_hex,
            intent_id_hex,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.retry_queued_outbound_intent(&mls_group_id_hex, &intent_id_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::GetEpochPin { mls_group_id_hex } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let pin = session.get_epoch_pin(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::EpochPin(pin))
        }
        MarmotWorkerRequest::EncryptGroupAppEvent {
            mls_group_id_hex,
            inner_kind,
            content,
            tags,
            now_secs,
            expected_epoch,
            expected_epoch_identity_hex,
            only_to_members,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.encrypt_group_app_event(
                &mls_group_id_hex,
                inner_kind,
                content,
                tags,
                now_secs,
                expected_epoch,
                expected_epoch_identity_hex,
                only_to_members,
            )?;
            Ok(MarmotWorkerResponse::EncryptedApp(Box::new(res)))
        }
        MarmotWorkerRequest::CandidateMediaSecrets { mls_group_id_hex } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let secrets = session.candidate_media_secrets(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::CandidateMediaSecrets { secrets })
        }
        MarmotWorkerRequest::StageSelfUpdate {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.stage_self_update(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::StageRemoveMember {
            mls_group_id_hex,
            target_pubkey_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res =
                session.stage_remove_member(&mls_group_id_hex, &target_pubkey_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::StageUpdateGroupMetadata {
            mls_group_id_hex,
            name,
            description,
            relays,
            admin_pubkeys,
            retention_secs,
            avatar_url,
            avatar_dim,
            avatar_thumbhash,
            encrypted_avatar,
            disband,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.stage_update_group_metadata(
                &mls_group_id_hex,
                name,
                description,
                relays,
                admin_pubkeys,
                retention_secs,
                avatar_url,
                avatar_dim,
                avatar_thumbhash,
                encrypted_avatar,
                disband,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::LeaveGroup {
            mls_group_id_hex,
            step_down_if_admin,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.leave_group(&mls_group_id_hex, step_down_if_admin, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::ForgetLocalGroup {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.forget_local_group(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::MarkWelcomeHandled { welcome_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.mark_welcome_handled(&welcome_id_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::IngestInboxGiftWrap {
            gift_wrap_json,
            seal_json,
            rumor_json,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res =
                session.ingest_inbox_gift_wrap(&gift_wrap_json, &seal_json, &rumor_json, now_secs)?;
            Ok(MarmotWorkerResponse::InboxIngest(Box::new(res)))
        }
        MarmotWorkerRequest::AcceptPendingWelcome {
            welcome_id_hex,
            ratchet_tree_blob_b64,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.accept_pending_welcome(&welcome_id_hex, ratchet_tree_blob_b64)?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::ProcessGroupEvent { event } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.process_group_event(&event)?;
            Ok(MarmotWorkerResponse::ProcessedEvent(Box::new(res)))
        }
        MarmotWorkerRequest::AdvanceConvergence { mls_group_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.advance_convergence(mls_group_id_hex.as_deref())?;
            Ok(MarmotWorkerResponse::Convergence(Box::new(res)))
        }
        MarmotWorkerRequest::PrepareConvergenceDelay { mls_group_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (delay_ms, partition_ops) =
                session.prepare_convergence_delay(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::ConvergenceDelay {
                delay_ms,
                partition_ops,
            })
        }
        MarmotWorkerRequest::PrepareGroupAvatar {
            plaintext_b64,
            media_type,
        } => {
            let prep = MdkAccountSession::prepare_group_avatar(&plaintext_b64, &media_type)?;
            Ok(MarmotWorkerResponse::PreparedGroupAvatar(prep))
        }
        MarmotWorkerRequest::DecryptGroupAvatar {
            mls_group_id_hex,
            ciphertext_b64,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (plaintext_b64, media_type) =
                session.decrypt_group_avatar(&mls_group_id_hex, &ciphertext_b64)?;
            Ok(MarmotWorkerResponse::DecryptedGroupAvatar {
                plaintext_b64,
                media_type,
            })
        }
        MarmotWorkerRequest::GetGroupDiagnostics { mls_group_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let diag = session.get_group_diagnostics(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::Diagnostics(Box::new(diag)))
        }
        MarmotWorkerRequest::UpgradeGroupCapabilities { mls_group_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.upgrade_group_capabilities(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::PairingStartNewDevice {
            kp_event_id_hex,
            kp_ref_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content) =
                session.pairing_start_new_device(&kp_event_id_hex, &kp_ref_hex, now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
            })
        }
        MarmotWorkerRequest::PairingHandleMessage {
            kind,
            content,
            created_at,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content) =
                session.pairing_handle_message(kind, &content, created_at, now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
            })
        }
        MarmotWorkerRequest::PairingAnswerExistingDevice {
            kp_event_id_hex,
            kp_ref_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content) =
                session.pairing_answer_existing_device(&kp_event_id_hex, &kp_ref_hex, now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
            })
        }
        MarmotWorkerRequest::PairingConfirmSas {
            device_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content) =
                session.pairing_confirm_sas(device_group_id_hex.as_deref(), now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
            })
        }
        MarmotWorkerRequest::PairingCancel => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content) = session.pairing_cancel()?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
            })
        }
    }
}
