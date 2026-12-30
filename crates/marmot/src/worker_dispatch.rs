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
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let init_res = session.reload_partitions(&loaded, now_secs)?;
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
        MarmotWorkerRequest::CheckOwnKeyPackageHealth { now_secs } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let health = session.check_own_key_package_health(now_secs);
            Ok(MarmotWorkerResponse::KeyPackageHealth(Box::new(health)))
        }
        MarmotWorkerRequest::RecordKeyPackagePublished {
            ciphersuite,
            event_id_hex,
            kp_ref_hex,
            published_at,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.record_key_package_published(
                ciphersuite,
                &event_id_hex,
                &kp_ref_hex,
                published_at,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::DeleteKeyPackage { kp_ref_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.delete_key_package(&kp_ref_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::InspectPeerKeyPackages {
            candidates,
            deletion_events,
            now_secs,
        } => {
            let summary = MdkAccountSession::inspect_peer_key_packages(
                &candidates,
                &deletion_events,
                now_secs,
            );
            Ok(MarmotWorkerResponse::InspectedPeerKeyPackages(summary))
        }
        MarmotWorkerRequest::RewrapWelcomeWithPow {
            recipient_pubkey_hex,
            base_gift_wrap_json,
            rewrap_material_b64,
            pow_difficulty,
            now_secs,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let gift_wrap_event = session.rewrap_welcome_with_pow(
                &recipient_pubkey_hex,
                &base_gift_wrap_json,
                &rewrap_material_b64,
                pow_difficulty,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::RewrappedWelcome { gift_wrap_event })
        }
        MarmotWorkerRequest::CreateGroup {
            name,
            description,
            relays,
            extra_admins,
            founding_member_kps,
            deletion_events,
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
                deletion_events,
                ciphersuite,
                retention_secs,
                blossom_endpoints,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::PrepareCreateGroupExternalTree {
            name,
            description,
            relays,
            extra_admins,
            founding_member_kps,
            deletion_events,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (blob, partition_ops) = session.prepare_create_group_external_tree(
                name,
                description,
                relays,
                extra_admins,
                founding_member_kps,
                deletion_events,
                ciphersuite,
                retention_secs,
                blossom_endpoints,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::PreparedCreateGroupExternalTree {
                blob: Box::new(blob),
                partition_ops,
            })
        }
        MarmotWorkerRequest::CommitCreateGroupExternalTree {
            blob_sha256_hex,
            uploaded_locators,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.commit_create_group_external_tree(
                &blob_sha256_hex,
                uploaded_locators,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::AbortCreateGroupExternalTree {
            blob_sha256_hex,
            reason,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.abort_create_group_external_tree(&blob_sha256_hex, &reason)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex,
            candidates,
            deletion_events,
            initial_admins,
            use_external_ratchet_tree,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (bundle, group_relays, partition_ops, effects) = session.stage_add_member(
                &mls_group_id_hex,
                &candidates,
                &deletion_events,
                &initial_admins,
                use_external_ratchet_tree,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedAddMember {
                bundle: Box::new(bundle),
                group_relays,
                partition_ops,
                effects: Box::new(effects),
            })
        }
        MarmotWorkerRequest::AttachRatchetTreeLocatorsAndFinalizeInvite {
            mls_group_id_hex,
            blob_sha256_hex,
            uploaded_locators,
            pending_ref,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (welcomes, partition_ops) = session
                .attach_ratchet_tree_locators_and_finalize_invite(
                    &mls_group_id_hex,
                    &blob_sha256_hex,
                    uploaded_locators,
                    pending_ref,
                    now_secs,
                )?;
            Ok(MarmotWorkerResponse::FinalizedExternalInvite {
                welcomes,
                partition_ops,
            })
        }
        MarmotWorkerRequest::ConfirmPublished {
            mls_group_id_hex,
            pending_ref,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
            let res = session.confirm_published(&mls_group_id_hex, pending_ref)?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::PublishFailed {
            mls_group_id_hex,
            pending_ref,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
            let res = session.publish_failed(&mls_group_id_hex, pending_ref)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::RecordCommitUnknown {
            mls_group_id_hex,
            pending_ref,
            commit_event,
            target_relays,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.record_commit_unknown(
                &mls_group_id_hex,
                pending_ref,
                &commit_event,
                &target_relays,
                now_secs,
            )?;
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
            rejoin_unwrapped,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
            let res = session.accept_pending_welcome(
                &welcome_id_hex,
                ratchet_tree_blob_b64,
                rejoin_unwrapped,
            )?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::LoadStoredRejoinWelcome { welcome_id_hex } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (welcome_id_hex, gift_wrap_json, local_state_token_b64) =
                session.load_stored_rejoin_welcome(&welcome_id_hex)?;
            Ok(MarmotWorkerResponse::StoredRejoinWelcome {
                welcome_id_hex,
                gift_wrap_json,
                local_state_token_b64,
            })
        }
        MarmotWorkerRequest::ListOwnedKeyPackageSlots => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            Ok(MarmotWorkerResponse::OwnedKeyPackageSlots {
                slot_ids: session.list_owned_key_package_slots(),
            })
        }
        MarmotWorkerRequest::ProcessGroupEvent { event, now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
            let res = session.process_group_event(&event)?;
            Ok(MarmotWorkerResponse::ProcessedEvent(Box::new(res)))
        }
        MarmotWorkerRequest::AdvanceConvergence {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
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
        MarmotWorkerRequest::RetryGroupHydration { mls_group_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.retry_group_hydration(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::RunMaintenancePass { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let plan = session.run_maintenance_pass(now_secs)?;
            Ok(MarmotWorkerResponse::MaintenancePlan(Box::new(plan)))
        }
        MarmotWorkerRequest::MarkGroupMaintenanceRotated {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.mark_group_maintenance_rotated(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::MarkRatchetTreeBlobDeleted { blob_sha256_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.mark_ratchet_tree_blob_deleted(&blob_sha256_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::GetGroupSyncCursors => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let cursors = session.get_group_sync_cursors()?;
            Ok(MarmotWorkerResponse::GroupSyncCursors { cursors })
        }
        MarmotWorkerRequest::UpdateGroupSyncCursors { updates } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.update_group_sync_cursors(&updates)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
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
        MarmotWorkerRequest::UpgradeGroupCapabilities {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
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
            let (status, outbound_kind, outbound_content, partition_ops) =
                session.pairing_start_new_device(&kp_event_id_hex, &kp_ref_hex, now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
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
            let (status, outbound_kind, outbound_content, partition_ops) =
                session.pairing_handle_message(kind, &content, created_at, now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            })
        }
        MarmotWorkerRequest::PairingAnswerExistingDevice {
            kp_event_id_hex,
            kp_ref_hex,
            peer_kp_event,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content, partition_ops) = session
                .pairing_answer_existing_device(
                    &kp_event_id_hex,
                    &kp_ref_hex,
                    peer_kp_event,
                    now_secs,
                )?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            })
        }
        MarmotWorkerRequest::PairingConfirmSas {
            device_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content, partition_ops) =
                session.pairing_confirm_sas(device_group_id_hex.as_deref(), now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            })
        }
        MarmotWorkerRequest::PairingCancel => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content, partition_ops) =
                session.pairing_cancel()?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            })
        }
        MarmotWorkerRequest::PairingLinkDeviceCommit {
            device_group_id_hex,
            peer_kp_event,
            peer_slot_hex,
            relays,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.pairing_link_device_commit(
                &device_group_id_hex,
                peer_kp_event,
                &peer_slot_hex,
                relays,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::DeviceLink(Box::new(res)))
        }
        MarmotWorkerRequest::DeviceGroupRequestPrivateKeyPackages {
            device_group_id_hex,
            target_slot_hex,
            ciphersuite,
            want,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.device_group_request_private_key_packages(
                &device_group_id_hex,
                &target_slot_hex,
                ciphersuite,
                want,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::EncryptedApp(Box::new(res)))
        }
        MarmotWorkerRequest::DeviceGroupAddOwnDevicesToChat {
            chat_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.device_group_add_own_devices_to_chat(&chat_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::GetReinitReadiness {
            mls_group_id_hex,
            target_ciphersuite,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let readiness = session.get_reinit_readiness(&mls_group_id_hex, target_ciphersuite)?;
            Ok(MarmotWorkerResponse::ReinitReadiness(readiness))
        }
        MarmotWorkerRequest::RequestReinitKeyPackages {
            mls_group_id_hex,
            target_ciphersuite,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.request_reinit_key_packages(
                &mls_group_id_hex,
                target_ciphersuite,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::EncryptedApp(Box::new(res)))
        }
        MarmotWorkerRequest::StageReinitCommit {
            mls_group_id_hex,
            target_ciphersuite,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res =
                session.stage_reinit_commit(&mls_group_id_hex, target_ciphersuite, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::CompleteReinitPhase2 {
            old_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.complete_reinit_phase2(&old_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::ReinitPhase2(Box::new(res)))
        }
        MarmotWorkerRequest::RestoreDirtyPartitionOps { ops } => {
            if let Some(session) = slot.as_ref() {
                session
                    .storage()
                    .restore_dirty_from_ops(&ops)
                    .map_err(|e| format!("restore_dirty_from_ops failed: {e}"))?;
            }
            Ok(MarmotWorkerResponse::Ok)
        }
        MarmotWorkerRequest::AcknowledgePendingApplicationEvents { ids } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.acknowledge_pending_application_events(&ids)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::MarkSiblingWelcomeDelivered {
            owed_id_hex,
            carrier_hex,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.mark_sibling_welcome_delivered(&owed_id_hex, &carrier_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::MarkSiblingWelcomeSendFailed {
            owed_id_hex,
            carrier_hex,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.mark_sibling_welcome_send_failed(&owed_id_hex, &carrier_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::CompleteSiblingRatchetTreeJoin {
            message_id_hex,
            ratchet_tree_blob_b64,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res =
                session.complete_sibling_ratchet_tree_join(&message_id_hex, &ratchet_tree_blob_b64)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::BindSealedWelcome {
            local_id_hex,
            recipient_pubkey_hex,
            gift_wrap_event,
            rewrap_material_b64,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.bind_sealed_welcome(
                &local_id_hex,
                &recipient_pubkey_hex,
                &gift_wrap_event,
                rewrap_material_b64.as_deref(),
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::MarkOutboundWelcomeDelivered { welcome_id_hex } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.mark_outbound_welcome_delivered(&welcome_id_hex)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(
                nostrblue_protocol::marmot_types::MarmotMutationResult {
                    identity_pubkey_hex: session.identity_pubkey_hex().to_string(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                },
            )))
        }
        MarmotWorkerRequest::ListOutstandingSentWelcomes { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (welcomes, unsealed_classical, partition_ops) =
                session.list_outstanding_sent_welcomes(now_secs)?;
            Ok(MarmotWorkerResponse::OutstandingSentWelcomes {
                welcomes,
                unsealed_classical,
                partition_ops,
            })
        }
        MarmotWorkerRequest::InspectRejoinWelcomeRatchetTree {
            welcome_id_hex,
            rejoin_unwrapped,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (requires_fetch, ratchet_tree_urls, ratchet_tree_sha256_hex) =
                session.inspect_rejoin_welcome_ratchet_tree(&welcome_id_hex, rejoin_unwrapped)?;
            Ok(MarmotWorkerResponse::RejoinRatchetTreeFetch {
                requires_fetch,
                ratchet_tree_urls,
                ratchet_tree_sha256_hex,
            })
        }
        MarmotWorkerRequest::AcceptPendingGroupInvitation {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.accept_pending_group_invitation(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::GroupMutation(Box::new(res)))
        }
        MarmotWorkerRequest::DeclinePendingGroupInvitation {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.decline_pending_group_invitation(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::ListPeerPqKeyAlerts => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let alerts = session.list_peer_pq_key_alerts()?;
            Ok(MarmotWorkerResponse::PeerPqKeyAlerts { alerts })
        }
        MarmotWorkerRequest::ConfirmPeerPqKey {
            account_id_hex,
            observed_pq_key_hash_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.confirm_peer_pq_key(
                &account_id_hex,
                observed_pq_key_hash_hex.as_deref(),
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::DismissPeerPqKeyAlert {
            account_id_hex,
            observed_pq_key_hash_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.dismiss_peer_pq_key_alert(
                &account_id_hex,
                observed_pq_key_hash_hex.as_deref(),
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::ListLinkedDevices => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let devices = session.list_linked_devices()?;
            Ok(MarmotWorkerResponse::LinkedDevices { devices })
        }
        MarmotWorkerRequest::UpdateLinkedDeviceEntry {
            device_group_id_hex,
            slot_id_hex,
            label,
            add_to_all_chats,
            bring_history,
            keep_while_inactive,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.update_linked_device_entry(
                &device_group_id_hex,
                &slot_id_hex,
                label,
                add_to_all_chats,
                bring_history,
                keep_while_inactive,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::UnlinkDevice {
            device_group_id_hex,
            slot_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.unlink_device(&device_group_id_hex, &slot_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
        MarmotWorkerRequest::RemoveOwnAccountDevices {
            chat_group_id_hex,
            leaf_signature_keys_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.remove_own_account_devices(
                &chat_group_id_hex,
                leaf_signature_keys_hex,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedCommit(Box::new(res)))
        }
    }
}
