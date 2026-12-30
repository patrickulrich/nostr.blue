//! MDK storage conformance test suite for [`MarmotEngineStorage`].
//!
//! Mirrors the core invariants enforced by MDK's `storage-sqlite` backend:
//! 1. Full-snapshot restore preserves live outbox acknowledgements (never
//!    resurrects acked rows, prunes rows whose source message rolled back).
//! 2. Pending application outbox follows global monotonic `insert_order`
//!    across distinct groups.
//! 3. `release_group_state_checkpoint` returns `StorageError::SnapshotMissing`
//!    for unknown or already-released checkpoints.
//! 4. Reentrant transactions + group savepoints isolate rollbacks, dirty
//!    partition tracking, and `after_commit` callbacks.
//! 5. `pending_ref_high_water` advances monotonically across `OutboundFanout`
//!    writes and survives dirty-partition reload.
//! 6. `OutboundFanout` refuses any state regression (such as rolling back
//!    `possible_exposure` or downgrading accepted endpoints).
//! 7. `0x8011` peer PQ key pins persist across reload, detect conflicts &
//!    missing proofs, confirm cleanly, and retire superseded pins once no live
//!    group leaf holds the superseded hash.
//! 8. `staged_external_invite_welcomes` survive dirty-partition export/reload
//!    and clear atomically on take/remove.

#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cgka_traits::capabilities::GroupCapabilities;
use cgka_traits::engine::{GroupEvent, OutboundWelcome};
use cgka_traits::engine_state::PendingStateRef;
use cgka_traits::group::{Group, ProtocolProfile};
use cgka_traits::message::{MessageRecord, MessageState};
use cgka_traits::storage::{
    GroupStateCheckpointRef, GroupStorage, MessageStorage, OutboundFanoutStorage, StorageError,
    StorageProvider,
};
use cgka_traits::transport::{
    EncryptedPayload, Timestamp as MdkTimestamp, TransportEnvelope, TransportMessage,
    TransportSource,
};
use cgka_traits::transport_adapter::{
    FanoutPendingKind, OutboundFanout, TransportEndpoint, TransportEndpointFailure,
    TransportEndpointFailureKind, TransportPublishRequest, TransportPublishTarget,
};
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use nostrblue_marmot::mdk_storage::MarmotEngineStorage;
use nostrblue_marmot::mdk_storage::partitions::StoredGroupLeafPqKey;
use nostrblue_protocol::marmot_types::{LoadedMarmotPartitions, StoragePartitionOp};

fn sample_group(gid: &[u8], name: &str, epoch: u64) -> Group {
    Group {
        id: GroupId::new(gid.to_vec()),
        name: name.to_string(),
        description: String::new(),
        epoch: EpochId(epoch),
        members: Vec::new(),
        required_capabilities: GroupCapabilities::default(),
        protocol_profile: ProtocolProfile::Current,
        removed: false,
        unrecoverable: false,
        disbanded: None,
        join_epoch: EpochId(0),
        local_copy_install_epoch: EpochId(0),
        self_removed_sibling_slots: Default::default(),
        local_copy_welcome_created_at: None,
        local_copy_welcome_created_at_is_lower_bound: false,
        device_roster_departures: Vec::new(),
        leaf_incarnations: Default::default(),
        reinit_offers: Vec::new(),
        reinitialized: None,
        reinit_origin: None,
    }
}

fn sample_message(gid: &GroupId, id_byte: u8, epoch: u64) -> MessageRecord {
    MessageRecord {
        id: MessageId::new(vec![id_byte; 32]),
        group_id: gid.clone(),
        epoch: EpochId(epoch),
        state: MessageState::Processed,
        payload: vec![id_byte; 4],
        deferred_peel: None,
    }
}

fn sample_app_event(gid: &GroupId, id_byte: u8, epoch: u64) -> GroupEvent {
    GroupEvent::MessageReceived {
        group_id: gid.clone(),
        message_id: MessageId::new(vec![id_byte; 32]),
        sender: MemberId::new(vec![0xAA; 32]),
        sender_leaf_index: Some(0),
        epoch: EpochId(epoch),
        payload: vec![id_byte; 4],
        retention: None,
        authority: None,
        encrypted_media_secret: None,
    }
}

fn leaf_pq_key(
    leaf_index: u32,
    account_id_hex: &str,
    pq_key_hash: Option<[u8; 32]>,
) -> StoredGroupLeafPqKey {
    StoredGroupLeafPqKey {
        leaf_index,
        account_id_hex: account_id_hex.to_string(),
        pq_key_hash,
        downgraded: false,
        incarnation_epoch: 1,
        held: true,
        signature_key_hash: [0x55; 32],
    }
}

fn reload_from_ops(ops: &[StoragePartitionOp]) -> MarmotEngineStorage {
    let mut loaded = LoadedMarmotPartitions::default();
    for op in ops {
        match op {
            StoragePartitionOp::PutAccount { bytes_b64, .. } => {
                loaded.account_b64 = Some(bytes_b64.clone());
            }
            StoragePartitionOp::PutGroup {
                group_id_hex,
                bytes_b64,
                ..
            } => {
                loaded.groups.push((group_id_hex.clone(), bytes_b64.clone()));
            }
            StoragePartitionOp::PutGroupAnchors {
                group_id_hex,
                bytes_b64,
                ..
            } => {
                loaded
                    .group_anchors
                    .push((group_id_hex.clone(), bytes_b64.clone()));
            }
            StoragePartitionOp::DeleteGroup { .. }
            | StoragePartitionOp::DeleteGroupAnchors { .. } => {}
        }
    }
    MarmotEngineStorage::from_loaded_partitions(&loaded)
        .expect("reload storage from partition ops")
}

#[test]
fn conformance_snapshot_full_restore_preserves_acknowledged_outbox_and_prunes_rolled_back_rows() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x01; 32]);
    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "g1", 1))
        .unwrap();

    // Insert m1 & m2 with pending outbox events, then snapshot full state.
    let m1 = sample_message(&g1, 1, 1);
    let m2 = sample_message(&g1, 2, 1);
    let ev1 = sample_app_event(&g1, 1, 1);
    let ev2 = sample_app_event(&g1, 2, 1);
    storage.put_message(&m1).unwrap();
    storage.put_pending_application_event(&ev1).unwrap();
    storage.put_message(&m2).unwrap();
    storage.put_pending_application_event(&ev2).unwrap();

    storage.create_group_snapshot(&g1, "pre-spec").unwrap();

    // Acknowledge m1 after snapshot, and insert m3 after snapshot.
    storage
        .delete_pending_application_events(std::slice::from_ref(&m1.id))
        .unwrap();
    let m3 = sample_message(&g1, 3, 2);
    let ev3 = sample_app_event(&g1, 3, 2);
    storage.put_message(&m3).unwrap();
    storage.put_pending_application_event(&ev3).unwrap();

    // Rollback to full snapshot "pre-spec":
    // - m1 was ALREADY acknowledged -> must NOT resurrect into outbox
    // - m2 survived and was never acknowledged -> MUST stay in outbox
    // - m3 was discarded by rollback -> MUST be pruned from outbox
    storage.rollback_group_to_snapshot(&g1, "pre-spec").unwrap();

    let remaining = storage.list_pending_application_events().unwrap();
    assert_eq!(remaining.len(), 1, "only m2 must remain pending");
    match &remaining[0] {
        GroupEvent::MessageReceived { message_id, .. } => assert_eq!(message_id, &m2.id),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn conformance_pending_application_events_follow_global_insert_order_across_groups() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x11; 32]);
    let g2 = GroupId::new(vec![0x22; 32]);
    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "g1", 1))
        .unwrap();
    storage
        .put_group_keeping_roster(&sample_group(g2.as_slice(), "g2", 1))
        .unwrap();

    // Interleave inserts across g1 -> g2 -> g1 -> g2.
    for (gid, byte) in [(&g1, 10u8), (&g2, 20u8), (&g1, 30u8), (&g2, 40u8)] {
        let m = sample_message(gid, byte, 1);
        let ev = sample_app_event(gid, byte, 1);
        storage.put_message(&m).unwrap();
        storage.put_pending_application_event(&ev).unwrap();
    }

    let ordered: Vec<u8> = storage
        .list_pending_application_events()
        .unwrap()
        .into_iter()
        .map(|ev| match ev {
            GroupEvent::MessageReceived { message_id, .. } => message_id.as_slice()[0],
            _ => 0,
        })
        .collect();
    assert_eq!(
        ordered,
        vec![10, 20, 30, 40],
        "outbox must drain in exact global insert_order across groups"
    );
}

#[test]
fn conformance_release_group_state_checkpoint_returns_snapshot_missing() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x33; 32]);
    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "g1", 1))
        .unwrap();

    assert!(matches!(
        storage.release_group_state_checkpoint(&g1, "does-not-exist"),
        Err(StorageError::SnapshotMissing(_))
    ));

    let cp = GroupStateCheckpointRef {
        id: "cp-1".to_string(),
        resulting_epoch: EpochId(1),
    };
    storage.create_group_state_checkpoint(&g1, &cp).unwrap();
    assert_eq!(storage.list_group_state_checkpoints(&g1).unwrap().len(), 1);

    storage.release_group_state_checkpoint(&g1, "cp-1").unwrap();
    assert!(matches!(
        storage.release_group_state_checkpoint(&g1, "cp-1"),
        Err(StorageError::SnapshotMissing(_))
    ));
}

#[test]
fn conformance_reentrant_transaction_and_savepoint_rollback_isolation() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x44; 32]);
    let g2 = GroupId::new(vec![0x55; 32]);
    let callbacks = Arc::new(AtomicUsize::new(0));

    let cb_outer = callbacks.clone();
    let cb_inner = callbacks.clone();
    storage
        .with_transaction(|s| -> Result<(), StorageError> {
            s.put_group_keeping_roster(&sample_group(g1.as_slice(), "outer", 1))?;
            let cb_o = cb_outer.clone();
            s.after_commit(Box::new(move || {
                cb_o.fetch_add(1, Ordering::SeqCst);
            }));

            let inner: Result<(), StorageError> = s.with_group_savepoint(&g2, "sp-1", |sp| {
                sp.put_group_keeping_roster(&sample_group(g2.as_slice(), "rolled-back", 1))?;
                let cb_i = cb_inner.clone();
                sp.after_commit(Box::new(move || {
                    cb_i.fetch_add(100, Ordering::SeqCst);
                }));
                Err(StorageError::Backend("abort savepoint".into()))
            });
            assert!(inner.is_err());
            assert!(s.get_group(&g2).is_err(), "rolled-back savepoint must revert g2");
            assert!(s.get_group(&g1).is_ok(), "outer g1 must remain visible");
            Ok(())
        })
        .unwrap();

    assert_eq!(callbacks.load(Ordering::SeqCst), 1, "only outer after_commit fires");
    assert!(storage.get_group(&g1).is_ok());
    assert!(storage.get_group(&g2).is_err());
}

#[test]
fn conformance_pending_ref_high_water_and_outbound_fanout_exposure_monotonicity() {
    let storage = MarmotEngineStorage::new_empty();
    assert_eq!(storage.pending_ref_high_water().unwrap(), 0);

    let g1 = GroupId::new(vec![0x66; 32]);
    let msg_id = MessageId::new(vec![0x88; 32]);
    let ep1 = TransportEndpoint::from("wss://r1.example");
    let ep2 = TransportEndpoint::from("wss://r2.example");
    let now_ms = 1_740_000_000_000u64;
    let transport_msg = TransportMessage {
        id: msg_id.clone(),
        payload: vec![0xDE, 0xAD],
        timestamp: MdkTimestamp(1_740_000_000),
        causal_deps: Vec::new(),
        source: TransportSource("local".to_string()),
        envelope: TransportEnvelope::GroupMessage {
            transport_group_id: vec![0x77; 32],
        },
    };
    let req = TransportPublishRequest {
        account_id: MemberId::new(vec![0xAA; 32]),
        message: transport_msg,
        target: TransportPublishTarget::Group {
            group_id: g1.clone(),
            transport_group_id: vec![0x77; 32],
            endpoints: vec![ep1.clone(), ep2.clone()],
        },
        required_acks: 1,
    };
    let mut fanout = OutboundFanout::stage_with_post_confirmation_welcomes(
        req,
        Some(PendingStateRef::new(42)),
        Some(g1),
        now_ms,
        Some(msg_id),
        Some(FanoutPendingKind::GroupEvolution),
        Vec::new(),
    )
    .unwrap();
    storage.put_outbound_fanout(&fanout).unwrap();
    assert_eq!(storage.pending_ref_high_water().unwrap(), 42);

    // Advance fanout to ambiguous/possible_exposure via indeterminate endpoint failure.
    let prior_snapshot = fanout.clone();
    fanout.mark_attempt_started_at(0, now_ms + 1).unwrap();
    fanout
        .record_target_failure_at(
            0,
            TransportEndpointFailure {
                endpoint: ep1,
                reason: "timed out".to_string(),
                kind: TransportEndpointFailureKind::PossiblyExposed,
                rejection_category: None,
                size_class: None,
                required_pow_difficulty: None,
                pre_send: false,
            },
            now_ms + 5_000,
        )
        .unwrap();
    assert!(
        fanout.possible_exposure(),
        "possibly-exposed failure must mark possible_exposure"
    );
    storage.put_outbound_fanout(&fanout).unwrap();

    // Attempting to overwrite with pre-exposure fanout must fail closed!
    assert!(
        storage.put_outbound_fanout(&prior_snapshot).is_err(),
        "rolling back possible_exposure on OutboundFanout must be refused"
    );

    // Advance target 1 via MDK's two-phase crash-safe durable WAL contract:
    // NotAttempted -> Attempting (persisted) -> Accepted (persisted).
    fanout.mark_attempt_started_at(1, now_ms + 5_001).unwrap();
    storage.put_outbound_fanout(&fanout).unwrap();
    fanout.mark_target_accepted(1).unwrap();
    storage.put_outbound_fanout(&fanout).unwrap();

    let ops = storage.export_all_partition_ops().unwrap();
    let reloaded = reload_from_ops(&ops);
    assert_eq!(
        reloaded.pending_ref_high_water().unwrap(),
        42,
        "pending_ref_high_water must persist monotonically across partition reload"
    );
}

#[test]
fn conformance_peer_pq_pins_persist_detect_conflict_and_retire_superseded_pins() {
    let storage = MarmotEngineStorage::new_empty();
    let alice = "aa".repeat(32);
    let h1 = [0x11u8; 32];
    let h2 = [0x22u8; 32];

    // First join pins h1.
    let changed = storage
        .record_group_pq_keys("group-a", &[leaf_pq_key(1, &alice, Some(h1))], true, 100)
        .unwrap();
    assert!(!changed);
    assert!(storage.list_peer_pq_key_alerts().unwrap().is_empty());

    // Second group observes h2 -> raises conflict alert and blocks pending-invite check.
    let group_b_leaves = vec![leaf_pq_key(0, &alice, Some(h2))];
    assert_eq!(
        storage.pq_key_conflicts_for_leaves(&group_b_leaves).unwrap().len(),
        1
    );
    let changed = storage
        .record_group_pq_keys("group-b", &group_b_leaves, true, 110)
        .unwrap();
    assert!(changed);
    assert_eq!(storage.list_peer_pq_key_alerts().unwrap().len(), 1);

    // Reload across partition export and verify alert + pin persisted.
    let ops = storage.export_all_partition_ops().unwrap();
    let reloaded = reload_from_ops(&ops);
    assert_eq!(reloaded.list_peer_pq_key_alerts().unwrap().len(), 1);

    // Confirm h2 (supersedes h1, keeping h1 alive only while group-a still holds it).
    reloaded
        .confirm_peer_pq_key(&alice, Some(h2), 120)
        .unwrap();
    assert!(reloaded.list_peer_pq_key_alerts().unwrap().is_empty());
    assert!(
        reloaded
            .pq_key_conflicts_for_leaves(&[leaf_pq_key(1, &alice, Some(h1))])
            .unwrap()
            .is_empty(),
        "h1 remains tolerated while group-a still holds a live leaf with h1"
    );

    // Once group-a becomes terminal and is forgotten, superseded h1 retires immediately!
    reloaded.forget_group_pq_keys("group-a").unwrap();
    assert_eq!(
        reloaded
            .pq_key_conflicts_for_leaves(&[leaf_pq_key(1, &alice, Some(h1))])
            .unwrap()
            .len(),
        1,
        "superseded pin h1 must retire once no live group holds it"
    );
}

#[test]
fn conformance_staged_external_invite_welcomes_survive_partition_reload() {
    let storage = MarmotEngineStorage::new_empty();
    let welcome = OutboundWelcome {
        local_id: MessageId::new(vec![0x99; 32]),
        recipient: MemberId::new(vec![0xBB; 32]),
        payload: EncryptedPayload {
            ciphertext: vec![1, 2, 3, 4],
            aad: vec![5, 6],
        },
        metadata: None,
    };

    storage
        .put_staged_external_invite_welcomes(77, vec![welcome])
        .unwrap();
    assert!(storage.has_staged_external_invite_welcomes());

    let ops = storage.export_all_partition_ops().unwrap();
    let reloaded = reload_from_ops(&ops);
    assert!(reloaded.has_staged_external_invite_welcomes());

    let taken = reloaded
        .take_staged_external_invite_welcomes(77)
        .unwrap()
        .expect("persisted staged invite welcomes must survive reload");
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].payload.ciphertext, vec![1, 2, 3, 4]);
    assert!(!reloaded.has_staged_external_invite_welcomes());
}
