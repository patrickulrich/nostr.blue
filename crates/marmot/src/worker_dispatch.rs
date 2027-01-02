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
        MarmotWorkerRequest::CheckOwnKeyPackageHealth {
            now_secs,
            current_relays,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let health = session.check_own_key_package_health_for_relays(now_secs, &current_relays);
            Ok(MarmotWorkerResponse::KeyPackageHealth(Box::new(health)))
        }
        MarmotWorkerRequest::RecordKeyPackagePublished {
            ciphersuite,
            event_id_hex,
            kp_ref_hex,
            published_at,
            published_relays,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops = session.record_key_package_published_to_relays(
                ciphersuite,
                &event_id_hex,
                &kp_ref_hex,
                published_at,
                &published_relays,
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
            acked_relays,
            target_relays,
            commit_event,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            session.refresh_now(now_secs);
            let res = session.confirm_published_with_relays(
                &mls_group_id_hex,
                pending_ref,
                &acked_relays,
                &target_relays,
                commit_event.as_ref(),
            )?;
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
            failed_relays,
            post_confirmation_welcomes,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.record_commit_unknown_with_welcomes(
                &mls_group_id_hex,
                pending_ref,
                &commit_event,
                &target_relays,
                &failed_relays,
                post_confirmation_welcomes,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::ListPendingOutboundFanouts { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (items, partition_ops) = session.list_pending_outbound_fanouts(now_secs)?;
            Ok(MarmotWorkerResponse::PendingOutboundFanouts {
                items,
                partition_ops,
            })
        }
        MarmotWorkerRequest::RecordOutboundFanoutAttempt {
            message_id_hex,
            acked_relays,
            rejected_relays,
            ambiguous_relays,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.record_outbound_fanout_attempt(
                &message_id_hex,
                &acked_relays,
                &rejected_relays,
                &ambiguous_relays,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::FanoutAttemptResult(Box::new(res)))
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
            blossom_endpoints,
            disband,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.stage_update_group_metadata_with_blossom(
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
                blossom_endpoints,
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
        MarmotWorkerRequest::MarkWelcomeHandled {
            welcome_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.mark_welcome_handled(&welcome_id_hex, now_secs)?;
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
            match session.accept_pending_welcome_with_outcome(
                &welcome_id_hex,
                ratchet_tree_blob_b64,
                rejoin_unwrapped,
            )? {
                crate::facade::AcceptPendingWelcomeOutcome::Joined(res) => {
                    Ok(MarmotWorkerResponse::GroupMutation(res))
                }
                crate::facade::AcceptPendingWelcomeOutcome::RejoinOfferCreated {
                    group_id_hex,
                    welcome_id_hex,
                    pending_welcomes,
                    partition_ops,
                    effects,
                } => Ok(MarmotWorkerResponse::RejoinOfferCreated {
                    group_id_hex,
                    welcome_id_hex,
                    pending_welcomes,
                    partition_ops,
                    effects,
                }),
            }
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
        MarmotWorkerRequest::RetryGroupHydration {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.retry_group_hydration(&mls_group_id_hex, now_secs)?;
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
        MarmotWorkerRequest::MarkRatchetTreeBlobDeleted {
            blob_sha256_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.mark_ratchet_tree_blob_deleted(&blob_sha256_hex, now_secs)?;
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
            own_label,
            own_platform,
            peer_label,
            peer_platform,
            add_to_all_chats,
            bring_history,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.pairing_link_device_commit_with_options(
                &device_group_id_hex,
                peer_kp_event,
                &peer_slot_hex,
                relays,
                now_secs,
                own_label,
                own_platform,
                peer_label,
                peer_platform,
                add_to_all_chats.unwrap_or(true),
                bring_history.unwrap_or(true),
            )?;
            Ok(MarmotWorkerResponse::DeviceLink(Box::new(res)))
        }
        MarmotWorkerRequest::PairingReportSasMismatch { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, outbound_kind, outbound_content, partition_ops) =
                session.pairing_report_sas_mismatch(now_secs)?;
            Ok(MarmotWorkerResponse::PairingStep {
                status,
                outbound_kind,
                outbound_content,
                partition_ops,
            })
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
        MarmotWorkerRequest::MeasureReinitPhase2NeedsExternalTree {
            old_group_id_hex,
            inline_threshold_bytes,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (needs_external_tree, max_sealed_welcome_bytes, predecessor_blossom_endpoints) =
                session.measure_reinit_phase2_external_tree_details(
                    &old_group_id_hex,
                    inline_threshold_bytes,
                )?;
            Ok(MarmotWorkerResponse::ReinitPhase2ExternalTreeMeasure {
                needs_external_tree,
                max_sealed_welcome_bytes,
                predecessor_blossom_endpoints,
            })
        }
        MarmotWorkerRequest::PrepareReinitPhase2ExternalTree {
            old_group_id_hex,
            blossom_endpoints,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (blob, partition_ops) = session.prepare_reinit_phase2_external_tree(
                &old_group_id_hex,
                blossom_endpoints,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::PreparedReinitPhase2ExternalTree {
                blob: Box::new(blob),
                partition_ops,
            })
        }
        MarmotWorkerRequest::CommitReinitPhase2ExternalTree {
            blob_sha256_hex,
            uploaded_locators,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (res, partition_ops) = session.commit_reinit_phase2_external_tree_with_ops(
                &blob_sha256_hex,
                uploaded_locators,
                now_secs,
            );
            Ok(MarmotWorkerResponse::ReinitPhase2CommitOutcome {
                result: res.map(Box::new),
                partition_ops,
            })
        }
        MarmotWorkerRequest::AbortReinitPhase2ExternalTree {
            blob_sha256_hex,
            reason,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let partition_ops =
                session.abort_reinit_phase2_external_tree(&blob_sha256_hex, &reason)?;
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
        MarmotWorkerRequest::GetWelcomeTrustedBlossomEndpoints { welcome_id_hex } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let endpoints = session.get_welcome_trusted_blossom_endpoints(&welcome_id_hex);
            Ok(MarmotWorkerResponse::WelcomeTrustedBlossomEndpoints { endpoints })
        }
        MarmotWorkerRequest::ValidateMip05ServerConfig {
            server_pubkey_hex,
            server_kem_pk_hex,
            server_key_id_hex,
            relay_hint,
        } => {
            let cfg = crate::push_v2::PushServerKemConfig {
                server_pubkey_hex,
                server_kem_pk_hex,
                server_key_id_hex,
                relay_hint,
            };
            let validated = cfg.validate()?;
            Ok(MarmotWorkerResponse::Mip05ServerConfigValidated {
                server_pubkey_hex: validated.server_pubkey.to_hex(),
                server_key_id_hex: hex::encode(validated.server_key_id),
                relay_hint: validated.relay_hint,
            })
        }
        MarmotWorkerRequest::PushV2CheckGroupPolicy { mls_group_id_hex } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let ctx = session.group_push_v2_context(&mls_group_id_hex)?;
            let summary = session.group_summary(&mls_group_id_hex)?;
            let v1_allowed = crate::push_v2::is_v1_token_allowed_for_group(
                summary.ciphersuite,
                ctx.requires_account_identity_proof_v3,
            );
            let gossip_res = session.can_gossip_push_tokens_for_group(&mls_group_id_hex);
            let (gossip_allowed, gossip_reason) = match gossip_res {
                Ok(true) => (true, None),
                Ok(false) => (
                    false,
                    Some("MIP-05 token gossip is disallowed for unaccepted, disbanded, or removed groups".to_string()),
                ),
                Err(e) => (false, Some(e)),
            };
            Ok(MarmotWorkerResponse::PushV2GroupPolicy {
                v1_allowed,
                gossip_allowed,
                gossip_reason,
                is_pq_ciphersuite: ctx.is_pq_ciphersuite,
                all_leaves_advertise_push_v2: ctx.all_leaves_advertise_push_v2,
            })
        }
        MarmotWorkerRequest::PushV2EncryptToken {
            platform,
            token_utf8,
            server_pubkey_hex,
            server_kem_pk_hex,
            server_key_id_hex,
            relay_hint,
        } => {
            let plat = crate::push_v2::PushPlatformV2::parse_strict(&platform)?;
            let cfg = crate::push_v2::PushServerKemConfig {
                server_pubkey_hex,
                server_kem_pk_hex,
                server_key_id_hex,
                relay_hint,
            };
            let validated = cfg.validate()?;
            let chunk = crate::push_v2::encrypt_token_v2(plat, token_utf8.as_bytes(), &cfg)?;
            let encrypted_token_b64 = crate::push_v2::encode_trigger_rumor_content_v2(&[chunk])?;
            Ok(MarmotWorkerResponse::PushV2EncryptedToken {
                encrypted_token_b64,
                server_key_id_hex: hex::encode(validated.server_key_id),
                chunk_bytes: crate::push_v2::MIP05_V2_CHUNK_BYTES,
            })
        }
        MarmotWorkerRequest::PushV2BuildTriggerGiftWraps {
            server_pubkey_hex,
            chunks_b64,
            now_secs,
        } => {
            let mut chunks = Vec::with_capacity(chunks_b64.len());
            for item in &chunks_b64 {
                let decoded = crate::push_v2::decode_trigger_rumor_content_v2(item)?;
                if decoded.len() != 1 {
                    return Err(
                        "Each chunk entry must decode to exactly one 2170-byte EncryptedTokenV2"
                            .to_string(),
                    );
                }
                chunks.push(decoded[0]);
            }
            let gift_wrap_events = crate::push_v2::build_padded_trigger_gift_wraps_v2(
                &server_pubkey_hex,
                &chunks,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::PushV2TriggerGiftWraps { gift_wrap_events })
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
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.complete_sibling_ratchet_tree_join(
                &message_id_hex,
                &ratchet_tree_blob_b64,
                now_secs,
            )?;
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
            confirm_admin_step_down,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.stage_decline_pending_group_invitation(
                &mls_group_id_hex,
                confirm_admin_step_down,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::DeclinePendingInvite(Box::new(res)))
        }
        MarmotWorkerRequest::FinalizeDeclinedGroupInvitation {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.finalize_declined_group_invitation(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::DeclinePendingGroupInvitationLocal {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.decline_pending_group_invitation_local(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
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
        MarmotWorkerRequest::StageAnnounceKeyPackage {
            kp_ref_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.stage_announce_key_package(&kp_ref_hex, now_secs)?;
            Ok(MarmotWorkerResponse::OptionalStagedCommit(
                res.map(Box::new),
            ))
        }
        MarmotWorkerRequest::RetryGroupRejoin {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (status, partition_ops, effects) =
                session.retry_group_rejoin(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::RejoinStatus {
                status,
                partition_ops,
                effects: Box::new(effects),
            })
        }
        MarmotWorkerRequest::ApplyPqSeedProofs {
            signed_events,
            proof_created_at,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.apply_pq_seed_proofs(signed_events, proof_created_at)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::RecordSmallStateChange { change, now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.record_local_small_state_change(change, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::InspectOwnKeyPackageSlots {
            observed_events,
            complete,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (snapshot, partition_ops, effects) =
                session.inspect_own_key_package_slots(&observed_events, complete, now_secs)?;
            Ok(MarmotWorkerResponse::SignInAlerts {
                snapshot,
                partition_ops,
                effects: Box::new(effects),
            })
        }
        MarmotWorkerRequest::RespondToUnrecognizedSignIn {
            slot_id_hex,
            action,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let (snapshot, staged_commit, partition_ops, effects) =
                session.respond_to_unrecognized_sign_in(&slot_id_hex, &action, now_secs)?;
            Ok(MarmotWorkerResponse::SignInActionResult {
                snapshot,
                staged_commit: staged_commit.map(Box::new),
                partition_ops,
                effects: Box::new(effects),
            })
        }
        MarmotWorkerRequest::DismissCompromiseWarning { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.dismiss_compromise_warning(now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::GetSignInAlerts { now_secs } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let snapshot = session.get_sign_in_alerts(now_secs)?;
            Ok(MarmotWorkerResponse::SignInAlerts {
                snapshot,
                partition_ops: Vec::new(),
                effects: Box::new(MarmotDrainedEffects::default()),
            })
        }
        MarmotWorkerRequest::GetDeviceSecuritySummary { now_secs } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let summary = session.device_security_summary(now_secs)?;
            Ok(MarmotWorkerResponse::DeviceSecuritySummary(Box::new(summary)))
        }
        MarmotWorkerRequest::ResetDeviceGroupForRepair { now_secs } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.reset_device_group_for_repair(now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::PushV2SetLocalDeviceConfig {
            enabled,
            platform,
            token_utf8,
            server_pubkey_hex,
            server_kem_pk_hex,
            relay_hint,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.push_v2_set_local_device_config(
                enabled,
                platform,
                token_utf8,
                server_pubkey_hex,
                server_kem_pk_hex,
                relay_hint,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::PushV2AnnounceForGroup {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session.push_v2_announce_for_group(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::PushV2PrepareDepartureRemovals {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_mut()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let res = session
                .push_v2_prepare_departure_removals(mls_group_id_hex.as_deref(), now_secs)?;
            Ok(MarmotWorkerResponse::Mutation(Box::new(res)))
        }
        MarmotWorkerRequest::PushV2BuildGroupTriggers {
            mls_group_id_hex,
            now_secs,
        } => {
            let session = slot
                .as_ref()
                .ok_or_else(|| "Marmot session not initialized".to_string())?;
            let batches = session.push_v2_build_group_triggers(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::PushV2GroupTriggerBatches { batches })
        }
    }
}
