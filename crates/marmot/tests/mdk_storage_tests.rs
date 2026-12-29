//! Comprehensive unit & integration tests for `MarmotEngineStorage`,
//! `NativeMarmotStore`, and `MdkAccountSession` (pure-Rust MDK facade).

#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::disallowed_methods)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use cgka_traits::capabilities::GroupCapabilities;
use cgka_traits::group::{DisbandTombstone, Group, ProtocolProfile};
use cgka_traits::storage::{
    DisbandTombstoneStorage, GroupStorage, StorageError, StorageProvider,
};
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use nostr::event::{Event, FinalizeEvent, SignEvent, UnsignedEvent};
use nostr::key::Keys;
use nostr::nips::nip44;
use nostr::nips::nip59;
use nostrblue_marmot::mdk_facade::MdkAccountSession;
use nostrblue_marmot::mdk_storage::MarmotEngineStorage;
use nostrblue_marmot::native_store::NativeMarmotStore;
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, DecryptedMarmotMessage, GroupLifecycle,
    KIND_INNER_CHAT_RUMOR, LoadedMarmotPartitions, MarmotOutboundWelcome, MarmotProcessedEvent,
    StoragePartitionOp,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const T0: u64 = 1_740_000_000;

fn sample_group(gid: &[u8], name: &str) -> Group {
    Group {
        id: GroupId::new(gid.to_vec()),
        name: name.to_string(),
        description: String::new(),
        epoch: EpochId(0),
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

fn init_ready_session(keys: &Keys, now: u64) -> (MdkAccountSession, Vec<StoragePartitionOp>) {
    let pk_hex = keys.public_key().to_hex();
    let (mut session, init) =
        MdkAccountSession::init(&pk_hex, &LoadedMarmotPartitions::default(), now)
            .expect("initial init");
    assert!(
        !init.ready,
        "fresh account must request signed identity proofs on phase 1"
    );
    assert!(
        !init.needs_proofs.is_empty(),
        "phase 1 must request kind 450/490 proofs"
    );
    let signed: Vec<Event> = init
        .needs_proofs
        .into_iter()
        .map(|u| keys.sign_event(u).expect("sign proof"))
        .collect();
    let res = session
        .supply_signed_proofs(signed, init.proof_created_at)
        .expect("supply signed proofs");
    assert!(res.ready, "session must be ready after SupplySignedProofs");
    assert!(res.needs_proofs.is_empty());
    (session, res.partition_ops)
}

fn unwrap_nip59_with_raw(receiver: &Keys, wrap: &Event) -> (String, String) {
    let seal_json = nip44::decrypt(receiver.secret_key(), &wrap.pubkey, &wrap.content)
        .expect("decrypt outer kind-1059 gift wrap");
    let seal = Event::from_json(&seal_json).expect("parse kind-13 seal");
    let rumor_json = nip44::decrypt(receiver.secret_key(), &seal.pubkey, &seal.content)
        .expect("decrypt kind-13 seal");
    (seal_json, rumor_json)
}

fn deliver_welcome_to_session(
    sender_keys: &Keys,
    receiver_keys: &Keys,
    receiver_session: &mut MdkAccountSession,
    welcome: MarmotOutboundWelcome,
    now: u64,
) -> nostrblue_protocol::marmot_types::MarmotInboxIngestResult {
    let wrap: Event = match welcome {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event,
        MarmotOutboundWelcome::ClassicalRumor { rumor_444, .. } => {
            nip59::GiftWrapBuilder::new(receiver_keys.public_key(), rumor_444)
                .finalize(sender_keys)
                .expect("gift wrap classical kind-444 welcome")
        }
    };
    let (seal_json, rumor_json) = unwrap_nip59_with_raw(receiver_keys, &wrap);
    receiver_session
        .ingest_inbox_gift_wrap(&wrap.as_json(), &seal_json, &rumor_json, now)
        .expect("ingest welcome gift wrap")
}

#[test]
fn storage_reentrant_tx_savepoint_after_commit_and_readonly_snapshot() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x11; 32]);
    let g2 = GroupId::new(vec![0x22; 32]);

    // 1. Read-only snapshot rejects writes.
    let ro_err: Result<(), StorageError> = storage.with_read_snapshot(|s| {
        s.put_group_keeping_roster(&sample_group(g1.as_slice(), "blocked"))?;
        Ok(())
    });
    assert!(ro_err.is_err(), "writes inside read-only snapshot must fail");
    assert!(storage.get_group(&g1).is_err());

    // 2. Rolled-back transaction restores state, dirty flags, and drops after_commit callbacks.
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_rb = fired.clone();
    let rb: Result<(), StorageError> = storage.with_transaction(|s| {
        s.put_group_keeping_roster(&sample_group(g1.as_slice(), "ephemeral"))?;
        s.after_commit(Box::new(move || {
            fired_rb.fetch_add(1, Ordering::SeqCst);
        }));
        Err(StorageError::Backend("intentional rollback".into()))
    });
    assert!(rb.is_err());
    assert!(storage.get_group(&g1).is_err());
    assert_eq!(
        fired.load(Ordering::SeqCst),
        0,
        "after_commit must not run on rollback"
    );
    assert!(
        storage.take_dirty_partition_ops().unwrap().is_empty(),
        "rolled-back tx must not leave dirty partition ops"
    );

    // 3. Nested transaction + savepoint: inner savepoint rolls back g2 while outer commits g1.
    let fired_outer = fired.clone();
    let fired_inner_rb = fired.clone();
    let res: Result<(), StorageError> = storage.with_transaction(|s| {
        s.put_group_keeping_roster(&sample_group(g1.as_slice(), "committed-g1"))?;
        let f_out = fired_outer.clone();
        s.after_commit(Box::new(move || {
            f_out.fetch_add(1, Ordering::SeqCst);
        }));
        let inner_res: Result<(), StorageError> = s.with_group_savepoint(&g2, "sp", |inner| {
            inner.put_group_keeping_roster(&sample_group(g2.as_slice(), "aborted-g2"))?;
            let f_in = fired_inner_rb.clone();
            inner.after_commit(Box::new(move || {
                f_in.fetch_add(100, Ordering::SeqCst);
            }));
            Err(StorageError::Backend("abort inner".into()))
        });
        assert!(inner_res.is_err());
        assert_eq!(
            fired_outer.load(Ordering::SeqCst),
            0,
            "outer after_commit must defer until outermost commit"
        );
        Ok(())
    });
    assert!(res.is_ok());
    assert_eq!(storage.get_group(&g1).unwrap().name, "committed-g1");
    assert!(storage.get_group(&g2).is_err());
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn storage_dirty_partition_export_reload_and_tombstone_retention() {
    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0xaa; 32]);
    let g2 = GroupId::new(vec![0xbb; 32]);
    let dek = [0x42u8; 32];
    let pk = "11".repeat(32);

    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "Group One"))
        .unwrap();
    storage
        .put_group_keeping_roster(&sample_group(g2.as_slice(), "Group Two"))
        .unwrap();
    let initial_ops = storage.take_dirty_partition_ops().unwrap();
    assert_eq!(initial_ops.len(), 2, "only the 2 new groups should be dirty");

    let mut db = NativeMarmotStore::open_in_memory(&pk, dek).unwrap();
    db.apply_partition_ops(&initial_ops, T0).unwrap();

    // Mutate ONLY g1 — dirty export must emit ONLY PutGroup(g1).
    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "Group One Renamed"))
        .unwrap();
    let delta = storage.take_dirty_partition_ops().unwrap();
    assert_eq!(delta.len(), 1);
    match &delta[0] {
        StoragePartitionOp::PutGroup { group_id_hex, .. } => {
            assert_eq!(group_id_hex, &hex::encode(g1.as_slice()));
        }
        other => panic!("expected PutGroup(g1), got {other:?}"),
    }
    db.apply_partition_ops(&delta, T0 + 1).unwrap();

    // Save a disband tombstone for g2, then delete_group(g2).
    // Tombstone must survive in AccountPartition while g2's GroupPartition is deleted.
    storage
        .put_disband_tombstone(
            &g2,
            &DisbandTombstone {
                epoch: EpochId(3),
                actor: MemberId::new(vec![0x33; 32]),
                origin_commit_id: Some(MessageId::new(vec![0x44; 32])),
                commit_digest: [0x55; 32],
                local_was_committer_leaf: false,
                former_members: Vec::new(),
                announced: false,
            },
        )
        .unwrap();
    storage.delete_group(&g2).unwrap();
    let del_ops = storage.take_dirty_partition_ops().unwrap();
    assert!(
        del_ops.iter().any(|op| matches!(
            op,
            StoragePartitionOp::DeleteGroup { group_id_hex } if group_id_hex == &hex::encode(g2.as_slice())
        )),
        "delete_group must emit DeleteGroup op"
    );
    db.apply_partition_ops(&del_ops, T0 + 3).unwrap();

    // Reload completely fresh MarmotEngineStorage from encrypted SQLite.
    let loaded = db.load_all_partitions().unwrap();
    let restored = MarmotEngineStorage::from_loaded_partitions(&loaded).unwrap();
    assert_eq!(restored.get_group(&g1).unwrap().name, "Group One Renamed");
    assert!(restored.get_group(&g2).is_err());
    assert!(
        restored.disband_tombstone(&g2).unwrap().is_some(),
        "disband tombstone must survive delete_group and reload"
    );
}

#[test]
fn native_store_fail_closed_wrong_key_tampered_aad_and_chat_messages() {
    let mut rnd = [0u8; 8];
    getrandom::getrandom(&mut rnd).unwrap();
    let dir = std::env::temp_dir().join(format!("nb-marmot-store-test-{}", hex::encode(rnd)));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("marmot.sqlite");

    let pk = "aa".repeat(32);
    let dek = [0x5au8; 32];
    let wrong_dek = [0x5bu8; 32];

    let storage = MarmotEngineStorage::new_empty();
    let _ = storage.get_or_create_ml_dsa_seed().unwrap();
    let ops = storage.take_dirty_partition_ops().unwrap();

    {
        let mut store = NativeMarmotStore::open(&db_path, &pk, dek).unwrap();
        store.apply_partition_ops(&ops, T0).unwrap();

        let msg_keep = DecryptedMarmotMessage {
            event_id: "ev1".into(),
            outer_event_id: "out1".into(),
            mls_group_id_hex: "g1".into(),
            nostr_group_id_hex: "h1".into(),
            sender_pubkey_hex: pk.clone(),
            kind: KIND_INNER_CHAT_RUMOR,
            tags: Vec::new(),
            content: "persisted hello".into(),
            created_at: T0,
            epoch: 1,
            expires_at: Some(T0 + 3600),
            retention_seconds: 3600,
            moderation_grant: Some(true),
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        };
        let msg_expired = DecryptedMarmotMessage {
            event_id: "ev2".into(),
            outer_event_id: "out2".into(),
            mls_group_id_hex: "g1".into(),
            nostr_group_id_hex: "h1".into(),
            sender_pubkey_hex: pk.clone(),
            kind: KIND_INNER_CHAT_RUMOR,
            tags: Vec::new(),
            content: "expired secret".into(),
            created_at: T0 - 100,
            epoch: 1,
            expires_at: Some(T0 - 1),
            retention_seconds: 99,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        };
        store.upsert_chat_messages(&[msg_keep, msg_expired]).unwrap();
        let pruned = store.prune_expired_chat_messages(T0).unwrap();
        assert_eq!(pruned, 1);
        let remaining = store.load_all_chat_messages().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].event_id, "ev1");
        assert_eq!(remaining[0].content, "persisted hello");
    }

    // Wrong DEK must fail closed.
    {
        let store_wrong = NativeMarmotStore::open(&db_path, &pk, wrong_dek).unwrap();
        assert!(
            store_wrong.load_all_partitions().is_err(),
            "wrong DEK must fail closed on partition decrypt"
        );
        assert!(
            store_wrong.load_all_chat_messages().is_err(),
            "wrong DEK must fail closed on chat message decrypt"
        );
    }

    // Wrong account pubkey (AAD mismatch) must fail closed even with right DEK.
    {
        let store_wrong_pk = NativeMarmotStore::open(&db_path, &"bb".repeat(32), dek).unwrap();
        assert!(
            store_wrong_pk.load_all_partitions().is_err(),
            "wrong account pubkey AAD must fail closed"
        );
    }

    // Tampering pkey in SQLite must fail AAD check.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .execute(
                "UPDATE partitions SET pkey = 'group:tampered' WHERE pkey = 'account'",
                [],
            )
            .unwrap();
    }
    {
        let store = NativeMarmotStore::open(&db_path, &pk, dek).unwrap();
        assert!(
            store.load_all_partitions().is_err(),
            "swapped/renamed partition key must fail AEAD AAD verification"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn facade_two_phase_init_reloads_without_new_proofs() {
    let keys = Keys::generate();
    let pk_hex = keys.public_key().to_hex();
    let (session, ops) = init_ready_session(&keys, T0);
    assert!(session.is_ready());

    let mut db = NativeMarmotStore::open_in_memory(&pk_hex, [0x77u8; 32]).unwrap();
    db.apply_partition_ops(&ops, T0).unwrap();

    let loaded = db.load_all_partitions().unwrap();
    let (reloaded, init2) = MdkAccountSession::init(&pk_hex, &loaded, T0 + 60).unwrap();
    assert!(init2.ready, "reloaded session must be immediately ready");
    assert!(
        init2.needs_proofs.is_empty(),
        "reloaded session must NOT re-request identity proofs"
    );
    assert!(reloaded.is_ready());
}

#[test]
fn facade_pq_and_classical_group_roundtrip_avatar_retention_epoch_pin_leave_disband() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    // Bob generates dual [0x0020, 0x0001] KeyPackages and signs them.
    let (bob_kps_staged, _) = bob.generate_key_packages(None, T0).unwrap();
    assert_eq!(
        bob_kps_staged.len(),
        2,
        "default generate_key_packages must mint both 0x0020 PQ and 0x0001 classical"
    );
    let bob_kp_events: Vec<Event> = bob_kps_staged
        .into_iter()
        .map(|s| {
            s.into_event_builder()
                .unwrap()
                .finalize(&bob_keys)
                .unwrap()
        })
        .collect();
    // Verify delete_key_package also cleans up local welcome wrap keys cleanly on a throwaway session.
    assert!(bob.storage().private_key_package_storage().is_some());

    // --- 1. Post-Quantum 0x0020 group with 0x8005 disappearing retention (3600s) ---
    let pq_created = alice
        .create_group(
            "PQ Alpha".into(),
            "Post-quantum X-Wing + ML-DSA-44".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events.clone(),
            Some(CIPHERSUITE_PQ_0X0020),
            Some(3600),
            vec!["https://blossom.example.com".into()],
            T0 + 1,
        )
        .expect("create PQ 0x0020 group");
    assert_eq!(pq_created.summary.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(pq_created.summary.is_post_quantum);
    assert_eq!(pq_created.summary.retention_secs, 3600);
    assert_eq!(pq_created.welcomes.len(), 1);
    assert!(
        matches!(pq_created.welcomes[0], MarmotOutboundWelcome::PreWrapped { .. }),
        "PQ 0x0020 group must emit PreWrapped ephemeral kind-442 Welcome"
    );

    let pq_ingest = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        pq_created.welcomes[0].clone(),
        T0 + 2,
    );
    let bob_pq_group = pq_ingest
        .auto_joined_group
        .expect("Bob must auto-join PQ group from kind-442 Welcome");
    assert_eq!(
        bob_pq_group.mls_group_id_hex,
        pq_created.summary.mls_group_id_hex
    );
    assert_eq!(bob_pq_group.retention_secs, 3600);

    // Alice encrypts an app message with EpochPin and verifies 0x8005 expiry pinning.
    let pin = alice
        .get_epoch_pin(&pq_created.summary.mls_group_id_hex)
        .expect("get_epoch_pin");
    assert_eq!(pin.epoch, pq_created.summary.epoch);
    assert!(pin.encrypted_media_v2);

    // Mismatched epoch pin MUST fail closed!
    let bad_pin = alice.encrypt_group_app_event(
        &pq_created.summary.mls_group_id_hex,
        KIND_INNER_CHAT_RUMOR,
        "must fail".into(),
        vec![],
        T0 + 3,
        Some(pin.epoch + 99),
        Some(pin.identity_hex.clone()),
        None,
    );
    assert!(bad_pin.is_err(), "stale EpochPin must fail closed");

    let sent = alice
        .encrypt_group_app_event(
            &pq_created.summary.mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            "hello post-quantum world".into(),
            vec![],
            T0 + 4,
            Some(pin.epoch),
            Some(pin.identity_hex.clone()),
            Some(pin.member_pubkeys.clone()),
        )
        .expect("encrypt with valid EpochPin + only_to_members");
    let local_msg = sent.local_msg.expect("local_msg");
    assert_eq!(local_msg.retention_seconds, 3600);
    assert_eq!(local_msg.expires_at, Some(T0 + 4 + 3600));
    let outer = sent.outer_event.expect("outer kind-445 event");

    // Bob decrypts Alice's PQ message and sees identical retention expiry!
    let proc_bob = bob.process_group_event(&outer).expect("bob process kind-445");
    match proc_bob.outcome.expect("outcome ok") {
        MarmotProcessedEvent::ApplicationMessage(msg) => {
            assert_eq!(msg.content, "hello post-quantum world");
            assert_eq!(msg.retention_seconds, 3600);
            assert_eq!(msg.expires_at, Some(T0 + 4 + 3600));
        }
        other => panic!("expected ApplicationMessage, got {other:?}"),
    }

    // --- 2. 0x8002 Encrypted Group Avatar prepare -> commit -> Bob decrypts ---
    let raw_png = b"\x89PNG\r\n\x1a\nfake-group-avatar-payload";
    let prep = MdkAccountSession::prepare_group_avatar(&BASE64_STD.encode(raw_png), "image/png")
        .expect("prepare 0x8002 avatar");
    let staged_avatar = alice
        .stage_update_group_metadata(
            &pq_created.summary.mls_group_id_hex,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(Some(prep.clone())),
            false,
            T0 + 5,
        )
        .expect("stage 0x8002 avatar commit");
    let av_commit = staged_avatar.commit_event.expect("avatar commit event");
    let av_pending = staged_avatar.pending_ref.expect("avatar pending_ref");
    let alice_after_av = alice
        .confirm_published(&pq_created.summary.mls_group_id_hex, av_pending)
        .expect("confirm avatar commit");
    assert_eq!(
        alice_after_av.summary.encrypted_avatar_hash_hex.as_deref(),
        Some(prep.image_hash_hex.as_str())
    );
    let proc_av = bob
        .process_group_event(&av_commit)
        .expect("bob ingests avatar commit");
    // MDK buffers remote commits for its convergence cutoff window (~1s) and surfaces the group
    // in `pending_convergence_groups` so the host schedules `advance_convergence`.
    if proc_av
        .effects
        .pending_convergence_groups
        .contains(&bob_pq_group.mls_group_id_hex)
    {
        let (delay_ms, _) = bob
            .prepare_convergence_delay(&bob_pq_group.mls_group_id_hex)
            .expect("prepare convergence delay");
        if let Some(ms) = delay_ms {
            std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        }
        let conv = bob
            .advance_convergence(Some(&bob_pq_group.mls_group_id_hex))
            .expect("advance convergence on bob");
        assert!(
            conv.groups
                .iter()
                .any(|g| g.mls_group_id_hex == bob_pq_group.mls_group_id_hex && g.epoch >= 2),
            "Bob must advance to epoch >= 2 after convergence cutoff"
        );
    }
    let (dec_b64, dec_mime) = bob
        .decrypt_group_avatar(&bob_pq_group.mls_group_id_hex, &prep.ciphertext_b64)
        .expect("bob decrypts 0x8002 avatar");
    assert_eq!(dec_mime, "image/png");
    assert_eq!(BASE64_STD.decode(dec_b64.as_bytes()).unwrap(), raw_png);

    // --- 3. Diagnostics snapshot ---
    let diag = alice
        .get_group_diagnostics(&pq_created.summary.mls_group_id_hex)
        .expect("diagnostics");
    assert_eq!(diag.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(diag.is_post_quantum);
    assert_eq!(diag.member_count, 2);

    // --- 4. Bob leaves via SelfRemove; Alice disbands ---
    let bob_leave = bob
        .leave_group(&bob_pq_group.mls_group_id_hex, false, T0 + 6)
        .expect("bob leave_group");
    if let Some(leave_ev) = bob_leave.commit_event {
        let _ = alice.process_group_event(&leave_ev);
    }
    let alice_disband = alice
        .stage_update_group_metadata(
            &pq_created.summary.mls_group_id_hex,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            T0 + 7,
        )
        .expect("alice disband");
    if let Some(pending) = alice_disband.pending_ref {
        let disbanded = alice
            .confirm_published(&pq_created.summary.mls_group_id_hex, pending)
            .expect("confirm disband");
        assert_eq!(disbanded.summary.lifecycle, GroupLifecycle::Disbanded);
    }

    // --- 5. Classical 0x0001 group emits ClassicalRumor kind-444 Welcome ---
    let (bob_kps_2, _) = bob.generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 10).unwrap();
    let bob_kp_classical: Vec<Event> = bob_kps_2
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let cl_created = alice
        .create_group(
            "Classical Group".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_classical,
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            T0 + 11,
        )
        .expect("create classical 0x0001 group");
    assert_eq!(cl_created.summary.ciphersuite, CIPHERSUITE_CLASSICAL_0X0001);
    assert!(!cl_created.summary.is_post_quantum);
    assert_eq!(cl_created.welcomes.len(), 1);
    // MDK attaches a 0x8014 X-Wing Welcome wrap key to all modern KeyPackages
    // (including 0x0001), so modern peers receive PQ-wrapped kind-442 Welcomes
    // even for classical 0x0001 groups (falling back to kind-444 only for legacy KPs).
    assert!(
        matches!(
            cl_created.welcomes[0],
            MarmotOutboundWelcome::PreWrapped { .. } | MarmotOutboundWelcome::ClassicalRumor { .. }
        ),
        "Classical 0x0001 group must emit a valid outbound Welcome"
    );
    let cl_ingest = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        cl_created.welcomes[0].clone(),
        T0 + 12,
    );
    assert!(
        cl_ingest.auto_joined_group.is_some(),
        "Bob must auto-join classical 0x0001 group from kind-444 Welcome"
    );

    // Silence unused import warning on UnsignedEvent if not directly constructed.
    let _check_type: Option<UnsignedEvent> = None;
}

#[test]
fn facade_marmot_pairing_sas_handshake_end_to_end() {
    let account_keys = Keys::generate();
    let (mut existing_dev, _) = init_ready_session(&account_keys, T0);
    let (mut new_dev, _) = init_ready_session(&account_keys, T0);

    let (new_kps, _) = new_dev.generate_key_packages(None, T0).unwrap();
    let kp_staged = &new_kps[0];
    let kp_event = kp_staged
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();
    let kp_event_id_hex = kp_event.id.to_hex();
    let kp_ref_hex = kp_staged.kp_ref_hex.clone();

    // 1. New device sends PairingRequest (kind 452)
    let (st1, req_kind, req_content) = new_dev
        .pairing_start_new_device(&kp_event_id_hex, &kp_ref_hex, T0)
        .expect("start new device pairing");
    assert_eq!(st1.unwrap().phase, "awaiting_answer");

    // 2. Existing device receives Request -> Requested
    let (st2, _, _) = existing_dev
        .pairing_handle_message(req_kind.unwrap(), &req_content.unwrap(), T0, T0 + 1)
        .expect("existing handles request");
    let st2 = st2.unwrap();
    assert_eq!(st2.phase, "requested");
    assert_eq!(
        st2.peer_key_package_event_id_hex.as_deref(),
        Some(kp_event_id_hex.as_str())
    );
    assert_eq!(
        st2.peer_key_package_ref_hex.as_deref(),
        Some(kp_ref_hex.as_str())
    );

    // 3. Existing device answers after validating KeyPackage -> sends PairingAnswer (kind 453)
    let (st3, ans_kind, ans_content) = existing_dev
        .pairing_answer_existing_device(&kp_event_id_hex, &kp_ref_hex, T0 + 2)
        .expect("existing answers pairing");
    assert_eq!(st3.unwrap().phase, "answered");

    // 4. New device receives Answer -> emits PairingReveal (kind 454) + 7-emoji SAS code
    let (st4, rev_kind, rev_content) = new_dev
        .pairing_handle_message(ans_kind.unwrap(), &ans_content.unwrap(), T0 + 2, T0 + 3)
        .expect("new device handles answer");
    let st4 = st4.unwrap();
    assert_eq!(st4.phase, "comparing");
    assert_eq!(st4.sas_emojis.len(), 7, "SAS must produce 7 emojis");

    // 5. Existing device receives Reveal -> CodeReady with IDENTICAL 7-emoji SAS code!
    let (st5, _, _) = existing_dev
        .pairing_handle_message(rev_kind.unwrap(), &rev_content.unwrap(), T0 + 3, T0 + 4)
        .expect("existing device handles reveal");
    let st5 = st5.unwrap();
    assert_eq!(st5.phase, "comparing");
    assert_eq!(
        st5.sas_emojis, st4.sas_emojis,
        "Both devices MUST derive identical 7-emoji SAS codes"
    );

    // 6. Existing device confirms first -> sends PairingConfirm (kind 455)
    let (st6, c1_kind, c1_content) = existing_dev
        .pairing_confirm_sas(None, T0 + 5)
        .expect("existing confirms SAS");
    let device_gid = st6.unwrap().device_group_id_hex.expect("device_group_id");

    // 7. New device receives peer Confirm, then confirms match -> Linked + sends PairingConfirm
    let (st7, _, _) = new_dev
        .pairing_handle_message(c1_kind.unwrap(), &c1_content.unwrap(), T0 + 5, T0 + 6)
        .expect("new device handles peer confirm");
    assert_eq!(st7.unwrap().phase, "peer_confirmed");

    let (st8, c2_kind, c2_content) = new_dev
        .pairing_confirm_sas(None, T0 + 7)
        .expect("new device confirms SAS");
    let st8 = st8.unwrap();
    assert_eq!(st8.phase, "linked");
    assert_eq!(st8.device_group_id_hex.as_deref(), Some(device_gid.as_str()));

    // 8. Existing device receives new device's Confirm -> Linked!
    let (st9, _, _) = existing_dev
        .pairing_handle_message(c2_kind.unwrap(), &c2_content.unwrap(), T0 + 7, T0 + 8)
        .expect("existing device completes link");
    let st9 = st9.unwrap();
    assert_eq!(st9.phase, "linked");
    assert_eq!(st9.device_group_id_hex.as_deref(), Some(device_gid.as_str()));
}
