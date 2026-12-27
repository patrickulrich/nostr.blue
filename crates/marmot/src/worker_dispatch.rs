//! Shared request/response RPC dispatcher for [`MarmotEngine`].
//!
//! Invoked directly in-process on native platforms and via `nostrblue-marmot-wasm`
//! inside `/marmot-worker.js` on Web WASM, guaranteeing identical OpenMLS state
//! transitions across all platforms.

use crate::marmot::{GroupLifecycle, MarmotEngine};
use nostrblue_protocol::marmot_types::{
    MarmotEncryptedAppResult, MarmotGroupMutationResult, MarmotInitResult, MarmotMutationResult,
    MarmotProcessEventOutcome, MarmotProcessedEvent, MarmotStagedCommitResult,
    MarmotWorkerRequest, MarmotWorkerResponse,
};

fn export_if_no_pending(engine: &MarmotEngine) -> Result<(Option<String>, bool), String> {
    if engine.has_any_pending_commit() {
        Ok((None, true))
    } else {
        Ok((Some(engine.export_snapshot()?), false))
    }
}

/// Dispatch one [`MarmotWorkerRequest`] against an in-memory `Option<MarmotEngine>`.
pub fn dispatch_worker_request(
    slot: &mut Option<MarmotEngine>,
    req: MarmotWorkerRequest,
) -> Result<MarmotWorkerResponse, String> {
    match req {
        MarmotWorkerRequest::Init {
            pubkey_hex,
            saved_snapshot,
            now_secs,
        } => {
            if let Some(existing) = slot.as_ref()
                && existing.identity_pubkey_hex().eq_ignore_ascii_case(&pubkey_hex)
            {
                return Ok(MarmotWorkerResponse::Init(MarmotInitResult {
                    identity_pubkey_hex: existing.identity_pubkey_hex().to_string(),
                    groups: existing.list_groups(),
                    handled_welcome_ids: existing.handled_welcome_ids().to_vec(),
                    snapshot: None,
                }));
            }

            let (mut engine, mut should_persist) = match saved_snapshot.as_deref() {
                Some(saved) if !saved.is_empty() => {
                    let restored = MarmotEngine::import_snapshot(saved).map_err(|e| {
                        format!(
                            "Failed to restore persisted MLS keystore (refusing to wipe groups): {e}"
                        )
                    })?;
                    (restored, false)
                }
                _ => (MarmotEngine::new(&pubkey_hex)?, true),
            };
            if engine.prune_retired_key_packages(now_secs) > 0 {
                should_persist = true;
            }
            let snapshot = if should_persist {
                engine.export_snapshot().ok()
            } else {
                None
            };
            let init_res = MarmotInitResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: engine.list_groups(),
                handled_welcome_ids: engine.handled_welcome_ids().to_vec(),
                snapshot,
            };
            *slot = Some(engine);
            Ok(MarmotWorkerResponse::Init(init_res))
        }
        MarmotWorkerRequest::Reset => {
            *slot = None;
            Ok(MarmotWorkerResponse::Ok)
        }
        MarmotWorkerRequest::EnsureIdentityProofRequest { now_secs } => {
            let engine = slot
                .as_ref()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            if engine.has_account_identity_proof() {
                Ok(MarmotWorkerResponse::IdentityProofRequest {
                    unsigned_event: None,
                })
            } else {
                let unsigned = engine.account_identity_proof_request(now_secs)?;
                Ok(MarmotWorkerResponse::IdentityProofRequest {
                    unsigned_event: Some(unsigned),
                })
            }
        }
        MarmotWorkerRequest::SetSignedAccountIdentityProof { signed_event } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            engine.set_signed_account_identity_proof(&signed_event)?;
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: None,
                snapshot,
                snapshot_deferred_pending_commit: deferred,
            }))
        }
        MarmotWorkerRequest::StageKeyPackageEvent { now_secs } => {
            let engine = slot
                .as_ref()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let staged = engine.stage_key_package_data(now_secs)?;
            Ok(MarmotWorkerResponse::StagedKeyPackage(staged))
        }
        MarmotWorkerRequest::DiscardStagedKeyPackage { kp_ref_hex } => {
            if let Some(engine) = slot.as_mut() {
                engine.discard_staged_key_package(&kp_ref_hex);
            }
            Ok(MarmotWorkerResponse::Ok)
        }
        MarmotWorkerRequest::CommitKeyPackageRotation {
            kp_ref_hex,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            engine.commit_key_package_rotation(kp_ref_hex, now_secs);
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: None,
                snapshot,
                snapshot_deferred_pending_commit: deferred,
            }))
        }
        MarmotWorkerRequest::CreateGroup {
            name,
            description,
            relays,
            extra_admins,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let summary = engine.create_group(name, description, relays, extra_admins)?;
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::GroupMutation(
                MarmotGroupMutationResult {
                    summary,
                    identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                    groups: engine.list_groups(),
                    snapshot,
                    snapshot_deferred_pending_commit: deferred,
                },
            ))
        }
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex,
            candidates,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let mut last_err = String::from("No compatible peer KeyPackage found");
            let mut staged = None;
            for candidate in &candidates {
                match engine.stage_add_member(&mls_group_id_hex, candidate, now_secs) {
                    Ok(b) => {
                        staged = Some(b);
                        break;
                    }
                    Err(e) => {
                        last_err = e;
                    }
                }
            }
            let bundle = staged.ok_or(last_err)?;
            Ok(MarmotWorkerResponse::StagedAddMember {
                bundle,
                group_relays,
            })
        }
        MarmotWorkerRequest::CommitPending { mls_group_id_hex } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let summary = engine.commit_pending(&mls_group_id_hex)?;
            let snapshot = Some(engine.export_snapshot()?);
            Ok(MarmotWorkerResponse::GroupMutation(
                MarmotGroupMutationResult {
                    summary,
                    identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                    groups: engine.list_groups(),
                    snapshot,
                    snapshot_deferred_pending_commit: false,
                },
            ))
        }
        MarmotWorkerRequest::AbortPendingCommit {
            mls_group_id_hex,
            export_if_clean,
        } => {
            let Some(engine) = slot.as_mut() else {
                return Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                    identity_pubkey_hex: String::new(),
                    groups: None,
                    snapshot: None,
                    snapshot_deferred_pending_commit: false,
                }));
            };
            let _ = engine.abort_pending_commit(&mls_group_id_hex);
            let snapshot = if export_if_clean && !engine.has_any_pending_commit() {
                engine.export_snapshot().ok()
            } else {
                None
            };
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: None,
                snapshot,
                snapshot_deferred_pending_commit: false,
            }))
        }
        MarmotWorkerRequest::NeedsReplayRotation { mls_group_id_hex } => {
            let value = slot
                .as_ref()
                .is_some_and(|e| e.needs_replay_rotation(&mls_group_id_hex));
            Ok(MarmotWorkerResponse::Bool { value })
        }
        MarmotWorkerRequest::EncryptGroupAppEventAtEpoch {
            mls_group_id_hex,
            inner_kind,
            content,
            tags,
            now_secs,
            expected_epoch,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let (outer_event, local_msg) = engine.encrypt_group_app_event_at_epoch(
                &mls_group_id_hex,
                inner_kind,
                &content,
                tags,
                now_secs,
                expected_epoch,
            )?;
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::EncryptedApp(
                MarmotEncryptedAppResult {
                    outer_event,
                    local_msg,
                    group_relays,
                    identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                    snapshot,
                    snapshot_deferred_pending_commit: deferred,
                },
            ))
        }
        MarmotWorkerRequest::ExportMediaSecret { mls_group_id_hex } => {
            let engine = slot
                .as_ref()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let summary = engine.group_summary(&mls_group_id_hex)?;
            if summary.lifecycle == GroupLifecycle::Disbanded {
                return Err("Cannot send attachments to a disbanded MLS group".to_string());
            }
            let (epoch, secret) = engine.export_media_secret(&mls_group_id_hex)?;
            Ok(MarmotWorkerResponse::MediaSecret {
                epoch,
                secret_hex: hex::encode(*secret),
            })
        }
        MarmotWorkerRequest::CandidateMediaSecrets { mls_group_id_hex } => {
            let engine = slot
                .as_ref()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let candidates = engine.candidate_media_secrets(&mls_group_id_hex)?;
            let secrets = candidates
                .into_iter()
                .map(|(ep, s)| (ep, hex::encode(*s)))
                .collect();
            Ok(MarmotWorkerResponse::CandidateMediaSecrets { secrets })
        }
        MarmotWorkerRequest::HasCommittablePendingProposals { mls_group_id_hex } => {
            let value = slot
                .as_ref()
                .is_some_and(|e| e.has_committable_pending_proposals(&mls_group_id_hex));
            Ok(MarmotWorkerResponse::Bool { value })
        }
        MarmotWorkerRequest::StageCommitPendingProposals {
            mls_group_id_hex,
            now_secs,
        } => {
            let Some(engine) = slot.as_mut() else {
                return Ok(MarmotWorkerResponse::StagedCommitOpt { staged: None });
            };
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let staged = engine
                .stage_commit_pending_proposals(&mls_group_id_hex, now_secs)?
                .map(|(commit_event, target_epoch)| MarmotStagedCommitResult {
                    commit_event,
                    target_epoch,
                    group_relays,
                });
            Ok(MarmotWorkerResponse::StagedCommitOpt { staged })
        }
        MarmotWorkerRequest::StageSelfUpdate {
            mls_group_id_hex,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let (commit_event, target_epoch) =
                engine.stage_self_update(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(
                MarmotStagedCommitResult {
                    commit_event,
                    target_epoch,
                    group_relays,
                },
            ))
        }
        MarmotWorkerRequest::StageRemoveMember {
            mls_group_id_hex,
            target_pubkey_hex,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let (commit_event, target_epoch) =
                engine.stage_remove_member(&mls_group_id_hex, &target_pubkey_hex, now_secs)?;
            Ok(MarmotWorkerResponse::StagedCommit(
                MarmotStagedCommitResult {
                    commit_event,
                    target_epoch,
                    group_relays,
                },
            ))
        }
        MarmotWorkerRequest::StageUpdateGroupMetadata {
            mls_group_id_hex,
            name,
            description,
            relays,
            admin_pubkeys,
            disband,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let (commit_event, target_epoch) = engine.stage_update_group_metadata(
                &mls_group_id_hex,
                name,
                description,
                relays,
                admin_pubkeys,
                disband,
                now_secs,
            )?;
            Ok(MarmotWorkerResponse::StagedCommit(
                MarmotStagedCommitResult {
                    commit_event,
                    target_epoch,
                    group_relays,
                },
            ))
        }
        MarmotWorkerRequest::CreateSelfRemove {
            mls_group_id_hex,
            now_secs,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let group_relays = engine
                .group_summary(&mls_group_id_hex)
                .map(|g| g.relays)
                .unwrap_or_default();
            let event = engine.create_self_remove(&mls_group_id_hex, now_secs)?;
            Ok(MarmotWorkerResponse::SelfRemove {
                event,
                group_relays,
            })
        }
        MarmotWorkerRequest::ForgetLocalGroup { mls_group_id_hex } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            engine.forget_local_group(&mls_group_id_hex);
            let snapshot = Some(engine.export_snapshot()?);
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: Some(engine.list_groups()),
                snapshot,
                snapshot_deferred_pending_commit: false,
            }))
        }
        MarmotWorkerRequest::MarkWelcomeHandled { wrap_event_id } => {
            let Some(engine) = slot.as_mut() else {
                return Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                    identity_pubkey_hex: String::new(),
                    groups: None,
                    snapshot: None,
                    snapshot_deferred_pending_commit: false,
                }));
            };
            engine.mark_welcome_handled(wrap_event_id);
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: None,
                snapshot,
                snapshot_deferred_pending_commit: deferred,
            }))
        }
        MarmotWorkerRequest::JoinFromWelcome {
            rumor,
            wrap_event_id,
        } => {
            let engine = slot
                .as_mut()
                .ok_or_else(|| "MLS engine not initialized".to_string())?;
            let summary = engine.join_from_welcome(&rumor)?;
            engine.mark_welcome_handled(wrap_event_id);
            let snapshot = Some(engine.export_snapshot()?);
            Ok(MarmotWorkerResponse::GroupMutation(
                MarmotGroupMutationResult {
                    summary,
                    identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                    groups: engine.list_groups(),
                    snapshot,
                    snapshot_deferred_pending_commit: false,
                },
            ))
        }
        MarmotWorkerRequest::ProcessGroupEvent { event } => {
            let Some(engine) = slot.as_mut() else {
                return Ok(MarmotWorkerResponse::ProcessedEvent(
                    MarmotProcessEventOutcome {
                        outcome: Ok(MarmotProcessedEvent::Ignored),
                        is_joined_nostr_group: false,
                    },
                ));
            };
            let outcome = engine.process_group_event(&event);
            let is_joined_nostr_group = match &outcome {
                Ok(MarmotProcessedEvent::PeelDeferred {
                    nostr_group_id_hex, ..
                }) => engine.has_nostr_group_id(nostr_group_id_hex),
                _ => false,
            };
            Ok(MarmotWorkerResponse::ProcessedEvent(
                MarmotProcessEventOutcome {
                    outcome,
                    is_joined_nostr_group,
                },
            ))
        }
        MarmotWorkerRequest::FinishIncomingBatch { state_changed } => {
            let Some(engine) = slot.as_ref() else {
                return Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                    identity_pubkey_hex: String::new(),
                    groups: None,
                    snapshot: None,
                    snapshot_deferred_pending_commit: false,
                }));
            };
            if !state_changed {
                return Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                    identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                    groups: None,
                    snapshot: None,
                    snapshot_deferred_pending_commit: false,
                }));
            }
            let (snapshot, deferred) = export_if_no_pending(engine)?;
            Ok(MarmotWorkerResponse::Mutation(MarmotMutationResult {
                identity_pubkey_hex: engine.identity_pubkey_hex().to_string(),
                groups: Some(engine.list_groups()),
                snapshot,
                snapshot_deferred_pending_commit: deferred,
            }))
        }
    }
}
