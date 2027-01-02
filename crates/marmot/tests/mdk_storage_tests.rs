//! Comprehensive unit & integration tests for `MarmotEngineStorage`,
//! `NativeMarmotStore`, and `MdkAccountSession` (pure-Rust MDK facade).

#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::disallowed_methods)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use cgka_traits::capabilities::GroupCapabilities;
use cgka_traits::group::{DisbandTombstone, Group, ProtocolProfile};
use cgka_traits::storage::{
    DisbandTombstoneStorage, GroupStorage, MessageStorage, StorageError, StorageProvider,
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
            StoragePartitionOp::DeleteGroup { group_id_hex, .. } if group_id_hex == &hex::encode(g2.as_slice())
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
        let msg_expired_edit = DecryptedMarmotMessage {
            event_id: "ev2_edit".into(),
            outer_event_id: "out2_edit".into(),
            mls_group_id_hex: "g1".into(),
            nostr_group_id_hex: "h1".into(),
            sender_pubkey_hex: pk.clone(),
            kind: nostrblue_protocol::marmot_types::KIND_INNER_EDIT,
            tags: vec![vec!["e".into(), "ev2".into()]],
            content: "edited secret".into(),
            created_at: T0 - 50,
            epoch: 1,
            expires_at: None,
            retention_seconds: 0,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        };
        store
            .upsert_chat_messages(&[msg_keep, msg_expired.clone(), msg_expired_edit])
            .unwrap();
        let pruned = store.prune_expired_chat_messages(T0).unwrap();
        assert_eq!(pruned, 2, "expired message + targeting edit modifier must be scrubbed");
        let remaining = store.load_all_chat_messages().unwrap();
        let kept = remaining.iter().find(|m| m.event_id == "ev1").expect("ev1 kept");
        assert_eq!(kept.content, "persisted hello");
        assert!(!kept.is_content_scrubbed());
        let scrubbed = remaining
            .iter()
            .find(|m| m.event_id == "ev2")
            .expect("ev2 scrubbed tombstone kept to prevent replay resurrection");
        assert!(scrubbed.is_content_scrubbed());
        assert!(scrubbed.content.is_empty());
        assert!(scrubbed.tags.is_empty());
        let scrubbed_edit = remaining
            .iter()
            .find(|m| m.event_id == "ev2_edit")
            .expect("targeting edit scrubbed");
        assert!(scrubbed_edit.is_content_scrubbed());
        assert!(scrubbed_edit.content.is_empty());

        // W2-P1-14: Re-upserting the expired message via relay backfill MUST NOT
        // resurrect its content over the durable scrubbed tombstone.
        store.upsert_chat_messages(&[msg_expired]).unwrap();
        let after_replay = store.load_all_chat_messages().unwrap();
        let still_scrubbed = after_replay
            .iter()
            .find(|m| m.event_id == "ev2")
            .expect("ev2 still present as tombstone");
        assert!(still_scrubbed.is_content_scrubbed());
        assert!(still_scrubbed.content.is_empty());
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
            vec![],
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
    let raw_png = nostrblue_protocol::media_placeholder::encode_rgba_png(2, 2, &[255; 16])
        .expect("encode 2x2 png");
    let prep = MdkAccountSession::prepare_group_avatar(&BASE64_STD.encode(&raw_png), "image/png")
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

    // --- 2b. Clearing 0x8002 encrypted group avatar encodes valid default wire bytes ---
    let clear_av = alice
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
            Some(None),
            false,
            T0 + 6,
        )
        .expect("stage clear 0x8002 avatar");
    let clear_pending = clear_av.pending_ref.expect("clear avatar pending_ref");
    let clear_commit = clear_av.commit_event.expect("clear avatar commit");
    let cleared = alice
        .confirm_published(&pq_created.summary.mls_group_id_hex, clear_pending)
        .expect("confirm clear avatar");
    assert_eq!(cleared.summary.encrypted_avatar_hash_hex, None);
    assert_eq!(cleared.summary.encrypted_avatar_media_type, None);
    let _ = bob.process_group_event(&clear_commit);
    if let (Some(ms), _) = bob
        .prepare_convergence_delay(&bob_pq_group.mls_group_id_hex)
        .expect("prepare clear-avatar convergence")
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = bob.advance_convergence(Some(&bob_pq_group.mls_group_id_hex));
    }
    let bob_after_clear = bob
        .group_summary(&bob_pq_group.mls_group_id_hex)
        .expect("bob summary after clear");
    assert_eq!(bob_after_clear.encrypted_avatar_hash_hex, None);

    // --- 2c. Tampered BIP-340 signature on kind 445 is rejected at ingest boundary ---
    let mut forged = clear_commit.clone();
    forged.content = format!("{}A", forged.content);
    let forged_res = bob
        .process_group_event(&forged)
        .expect("process_group_event returns structured Err outcome");
    assert!(
        forged_res.outcome.is_err(),
        "forged kind-445 event must fail BIP-340 verification at ingest boundary"
    );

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
    assert!(
        alice_disband.commit_event.is_some() && alice_disband.pending_ref.is_some(),
        "Disband must stage and surface its terminal commit immediately on a settled group"
    );
    let pending = alice_disband.pending_ref.expect("disband pending_ref");
    let confirmed_disband = alice
        .confirm_published(&pq_created.summary.mls_group_id_hex, pending)
        .expect("confirm disband");
    if confirmed_disband.summary.lifecycle != GroupLifecycle::Disbanded {
        let (delay_ms, _) = alice
            .prepare_convergence_delay(&pq_created.summary.mls_group_id_hex)
            .expect("prepare disband convergence delay");
        if let Some(ms) = delay_ms {
            std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        }
        let settled = alice
            .advance_convergence(Some(&pq_created.summary.mls_group_id_hex))
            .expect("settle disband convergence");
        let after = settled
            .groups
            .iter()
            .find(|g| g.mls_group_id_hex == pq_created.summary.mls_group_id_hex)
            .expect("disbanded group summary");
        assert_eq!(after.lifecycle, GroupLifecycle::Disbanded);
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
            vec![],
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
    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let account_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut existing_dev, _) = init_ready_session(&account_keys, now);
    let (mut new_dev, _) = init_ready_session(&account_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // Publish primary 0x0001 KeyPackage on new_dev.
    let (new_kps, _) = new_dev.generate_key_packages(None, now).unwrap();
    let kp_staged = new_kps
        .iter()
        .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
        .expect("primary 0x0001 KP");
    let kp_event = kp_staged
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();
    let kp_event_id_hex = kp_event.id.to_hex();
    let kp_ref_hex = kp_staged.kp_ref_hex.clone();
    let new_dev_slot_hex = kp_staged.slot_id.clone();

    // 1. New device sends PairingRequest (kind 452)
    let (st1, req_kind, req_content, _) = new_dev
        .pairing_start_new_device(&kp_event_id_hex, &kp_ref_hex, now)
        .expect("start new device pairing");
    assert_eq!(st1.unwrap().phase, "awaiting_answer");

    // 2. Existing device receives Request -> Requested
    let (st2, _, _, _) = existing_dev
        .pairing_handle_message(req_kind.unwrap(), &req_content.unwrap(), now, now + 1)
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

    // 3. Existing device verifies fetched kind-30443 KeyPackage and answers -> PairingAnswer (kind 453)
    let (st3, ans_kind, ans_content, _) = existing_dev
        .pairing_answer_existing_device(&kp_event_id_hex, &kp_ref_hex, Some(kp_event.clone()), now + 2)
        .expect("existing answers pairing");
    assert_eq!(st3.unwrap().phase, "answered");

    // 4. New device receives Answer -> emits PairingReveal (kind 454) + 7-emoji SAS code
    let (st4, rev_kind, rev_content, _) = new_dev
        .pairing_handle_message(ans_kind.unwrap(), &ans_content.unwrap(), now + 2, now + 3)
        .expect("new device handles answer");
    let st4 = st4.unwrap();
    assert_eq!(st4.phase, "comparing");
    assert_eq!(st4.sas_emojis.len(), 7, "SAS must produce 7 emojis");

    // 5. Existing device receives Reveal -> CodeReady with IDENTICAL 7-emoji SAS code!
    let (st5, _, _, _) = existing_dev
        .pairing_handle_message(rev_kind.unwrap(), &rev_content.unwrap(), now + 3, now + 4)
        .expect("existing device handles reveal");
    let st5 = st5.unwrap();
    assert_eq!(st5.phase, "comparing");
    assert_eq!(
        st5.sas_emojis, st4.sas_emojis,
        "Both devices MUST derive identical 7-emoji SAS codes"
    );

    // 6. Existing device confirms first -> sends PairingConfirm (kind 455)
    let (st6, c1_kind, c1_content, _) = existing_dev
        .pairing_confirm_sas(None, now + 5)
        .expect("existing confirms SAS");
    let device_gid = st6.unwrap().device_group_id_hex.expect("device_group_id");

    // 7. New device receives peer Confirm, then confirms match -> persists DeviceGroupWelcomeExpectation
    //    BEFORE returning Confirm (455)!
    let (st7, _, _, _) = new_dev
        .pairing_handle_message(c1_kind.unwrap(), &c1_content.unwrap(), now + 5, now + 6)
        .expect("new device handles peer confirm");
    assert_eq!(st7.unwrap().phase, "peer_confirmed");

    let (st8, c2_kind, c2_content, expect_ops) = new_dev
        .pairing_confirm_sas(None, now + 7)
        .expect("new device confirms SAS");
    let st8 = st8.unwrap();
    assert_eq!(st8.phase, "linked");
    assert_eq!(st8.device_group_id_hex.as_deref(), Some(device_gid.as_str()));
    assert!(
        !expect_ops.is_empty(),
        "new device must emit dirty AccountPartition ops persisting DeviceGroupWelcomeExpectation"
    );

    // 8. Existing device receives new device's Confirm -> Linked + ready_to_link_group!
    let (st9, _, _, _) = existing_dev
        .pairing_handle_message(c2_kind.unwrap(), &c2_content.unwrap(), now + 7, now + 8)
        .expect("existing device completes link");
    let st9 = st9.unwrap();
    assert_eq!(st9.phase, "linked");
    assert!(st9.ready_to_link_group);
    assert_eq!(st9.device_group_id_hex.as_deref(), Some(device_gid.as_str()));

    // 9. Existing device founds the `0x800e` Device Group and delivers Welcome to new_dev!
    let link_res = existing_dev
        .pairing_link_device_commit(
            &device_gid,
            kp_event,
            &new_dev_slot_hex,
            vec!["wss://relay.example.com".into()],
            now + 9,
        )
        .expect("found 0x800e device group");
    assert!(link_res.is_founding);
    assert_eq!(link_res.device_group_id_hex, device_gid);
    assert_eq!(link_res.welcomes.len(), 1);

    let dg_join = deliver_welcome_to_session(
        &account_keys,
        &account_keys,
        &mut new_dev,
        link_res.welcomes[0].clone(),
        now + 10,
    );
    let joined_dg = dg_join
        .auto_joined_group
        .expect("new device must auto-join expected 0x800e device group");
    assert!(joined_dg.is_device_group);
    assert_eq!(joined_dg.mls_group_id_hex, device_gid);

    // 10. New device performs initial SelfUpdate in device group so link transitions to Made!
    let su = new_dev
        .stage_self_update(&device_gid, now + 11)
        .expect("new_dev initial SelfUpdate in device group");
    let su_ev = su.commit_event.expect("SelfUpdate commit");
    let _ = new_dev
        .confirm_published(&device_gid, su.pending_ref.expect("pending_ref"))
        .expect("confirm new_dev SelfUpdate");
    let _ = existing_dev
        .process_group_event(&su_ev)
        .expect("existing ingests new_dev SelfUpdate");
    if let (Some(ms), _) = existing_dev
        .prepare_convergence_delay(&device_gid)
        .expect("prepare dg convergence")
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = existing_dev
            .advance_convergence(Some(&device_gid))
            .expect("converge dg SelfUpdate");
    }

    // 11. Existing device creates a chat with Bob, requests private KPs (459) from new_dev,
    //     receives 460 hand-off, adds new_dev via AddOwnAccountDevices, and delivers 461 SiblingWelcome!
    let (bob_kps, _) = bob.generate_key_packages(None, now).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let chat = existing_dev
        .create_group(
            "Multi-Device Chat".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events,
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            now + 12,
        )
        .expect("existing creates chat with Bob");
    let chat_gid = chat.summary.mls_group_id_hex.clone();

    let req_459 = existing_dev
        .device_group_request_private_key_packages(
            &device_gid,
            &new_dev_slot_hex,
            CIPHERSUITE_CLASSICAL_0X0001,
            2,
            now + 13,
        )
        .expect("existing sends kind 459 request");
    let proc_459 = new_dev
        .process_group_event(&req_459.outer_event.expect("459 outer"))
        .expect("new_dev processes 459");
    assert!(
        proc_459.effects.messages.is_empty(),
        "kind 459 control message must not leak into chat messages"
    );
    assert!(
        !proc_459.effects.auto_app_messages.is_empty(),
        "new_dev must automatically emit kind 460 PrivateKeyPackageHandOff"
    );
    for (handoff_ev, _) in proc_459.effects.auto_app_messages {
        let proc_460 = existing_dev
            .process_group_event(&handoff_ev)
            .expect("existing processes 460 hand-off");
        assert!(
            proc_460.effects.messages.is_empty(),
            "kind 460 hand-off must not leak into chat messages"
        );
    }

    let add_own = existing_dev
        .device_group_add_own_devices_to_chat(&chat_gid, now + 14)
        .expect("existing stages AddOwnAccountDevices");
    let add_own_confirmed = existing_dev
        .confirm_published(&chat_gid, add_own.pending_ref.expect("pending_ref"))
        .expect("confirm AddOwnAccountDevices");
    assert!(
        !add_own_confirmed.effects.auto_app_messages.is_empty(),
        "confirming AddOwnAccountDevices must flush kind 461 SiblingWelcome into device group"
    );
    assert_eq!(
        add_own_confirmed.effects.auto_sibling_welcome_carriers.len(),
        1,
        "flushed sibling Welcome must emit correlation metadata for post-publish settlement"
    );
    let sw_carrier_ref = add_own_confirmed.effects.auto_sibling_welcome_carriers[0].clone();
    assert_eq!(
        sw_carrier_ref.carrier_hex.len(),
        64,
        "sibling Welcome carrier_hex must encode a 32-byte decoded event ID (64 hex chars), not 64 ASCII bytes"
    );
    for (sw_ev, _) in add_own_confirmed.effects.auto_app_messages {
        let proc_461 = new_dev
            .process_group_event(&sw_ev)
            .expect("new_dev processes 461 SiblingWelcome");
        assert!(
            proc_461.effects.messages.is_empty(),
            "kind 461 SiblingWelcome must not leak into chat messages"
        );
    }
    let delivered_ops = existing_dev
        .mark_sibling_welcome_delivered(&sw_carrier_ref.owed_id_hex, &sw_carrier_ref.carrier_hex)
        .expect("mark sibling Welcome delivered after relay publish");
    assert!(
        !delivered_ops.is_empty(),
        "marking sibling Welcome delivered must emit dirty partition ops"
    );
    assert!(
        new_dev
            .list_groups()
            .iter()
            .any(|g| g.mls_group_id_hex == chat_gid),
        "new device must automatically join the existing chat group via 461 SiblingWelcome"
    );
}

#[test]
fn native_store_single_message_delete_persists_and_capability_honesty_holds() {
    // 1. Single-message delete ("Delete for me") removes only the targeted row.
    let pk = "44".repeat(32);
    let dek = [0x5Au8; 32];
    let mut store = NativeMarmotStore::open_in_memory(&pk, dek).expect("open in-memory store");
    let make_msg = |eid: &str| nostrblue_protocol::marmot_types::DecryptedMarmotMessage {
        event_id: eid.to_string(),
        outer_event_id: format!("outer_{eid}"),
        mls_group_id_hex: "aa".repeat(32),
        nostr_group_id_hex: "bb".repeat(32),
        sender_pubkey_hex: pk.clone(),
        kind: 9,
        tags: Vec::new(),
        content: format!("msg {eid}"),
        created_at: 1_775_000_000,
        epoch: 1,
        expires_at: None,
        retention_seconds: 0,
        moderation_grant: None,
        invalidated: false,
        origin_commit_id: None,
        media_secret_hex: None,
    };
    store
        .upsert_chat_messages(&[make_msg("ev1"), make_msg("ev2")])
        .expect("upsert messages");
    store
        .delete_chat_message(&"aa".repeat(32), "ev1")
        .expect("delete single message");
    let loaded = store.load_all_chat_messages().expect("load messages");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].event_id, "ev2");

    // 2. Generated KeyPackages must honestly advertise implemented components
    //    (0x800d, 0x800e, 0x8010) while still withholding unimplemented ones (0x8006).
    let keys = Keys::generate();
    let (mut sess, _) = init_ready_session(&keys, 1_775_000_000);
    let (kps, _) = sess
        .generate_key_packages(None, 1_775_000_001)
        .expect("generate key packages");
    assert!(!kps.is_empty());
    for kp in &kps {
        let app_comps = kp
            .tags
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("app_components"))
            .expect("app_components tag present");
        assert!(
            !app_comps
                .iter()
                .any(|v| v.eq_ignore_ascii_case("0x8006")),
            "KeyPackage must not advertise unimplemented component 0x8006: {app_comps:?}"
        );
        for required in ["0x800d", "0x800e", "0x8010"] {
            assert!(
                app_comps
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(required)),
                "KeyPackage must advertise Phase 5 implemented component {required}: {app_comps:?}"
            );
        }
    }
}

#[test]
fn storage_parity_fingerprints_write_gen_isolation_split_anchors_and_unix_perms() {
    let storage = MarmotEngineStorage::new_empty();
    let gid_a = GroupId::new(vec![0xA1; 32]);
    let gid_b = GroupId::new(vec![0xB2; 32]);
    storage
        .put_group_keeping_roster(&sample_group(gid_a.as_slice(), "Group A"))
        .unwrap();
    storage
        .put_group_keeping_roster(&sample_group(gid_b.as_slice(), "Group B"))
        .unwrap();
    let _ = storage.take_dirty_partition_ops().unwrap();

    // 1. Snapshot fingerprint determinism & unchanged-capture skip.
    storage.create_group_state_snapshot(&gid_a, "anchor-1").unwrap();
    let fp1 = storage
        .group_snapshot_fingerprint(&gid_a, "anchor-1")
        .unwrap()
        .expect("fingerprint present");
    let ops1 = storage.take_dirty_partition_ops().unwrap();
    assert!(
        ops1.iter()
            .any(|op| matches!(op, StoragePartitionOp::PutGroupAnchors { .. })),
        "snapshot creation must emit PutGroupAnchors"
    );
    assert!(
        !ops1
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutGroup { .. })),
        "snapshot creation must not rewrite hot GroupPartition"
    );

    // Re-capturing identical state keeps the exact same fingerprint and emits ZERO dirty ops.
    storage.create_group_state_snapshot(&gid_a, "anchor-1").unwrap();
    let fp2 = storage
        .group_snapshot_fingerprint(&gid_a, "anchor-1")
        .unwrap()
        .expect("fingerprint present");
    assert_eq!(fp1, fp2, "canonical snapshot fingerprint must be deterministic");
    assert!(
        storage.take_dirty_partition_ops().unwrap().is_empty(),
        "re-capturing unchanged snapshot must skip dirty rewrite"
    );

    // 2. Mutating Group A changes fingerprint and does NOT bump Group B's mls_group_write_generation.
    let gen_b_before = storage.mls_group_write_generation(&gid_b).unwrap();
    let replay_b_before = storage.group_replay_state_fingerprint(&gid_b).unwrap().unwrap();
    let mut g_a_v2 = sample_group(gid_a.as_slice(), "Group A v2");
    g_a_v2.epoch = EpochId(2);
    storage.put_group_keeping_roster(&g_a_v2).unwrap();
    let hot_ops = storage.take_dirty_partition_ops().unwrap();
    assert!(
        hot_ops
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutGroup { .. }))
            && !hot_ops
                .iter()
                .any(|op| matches!(op, StoragePartitionOp::PutGroupAnchors { .. })),
        "hot group mutation must only emit PutGroup, never PutGroupAnchors"
    );
    assert_eq!(
        storage.mls_group_write_generation(&gid_b).unwrap(),
        gen_b_before,
        "Group A mutation must not invalidate Group B's mls_group_write_generation"
    );
    assert_eq!(
        storage.group_replay_state_fingerprint(&gid_b).unwrap().unwrap(),
        replay_b_before,
        "Group A mutation must not change Group B's replay state fingerprint"
    );

    storage.create_group_state_snapshot(&gid_a, "anchor-1").unwrap();
    let fp3 = storage
        .group_snapshot_fingerprint(&gid_a, "anchor-1")
        .unwrap()
        .expect("updated fingerprint");
    assert_ne!(fp1, fp3, "replacing snapshot with new state must change fingerprint");

    // 3. Releasing a missing snapshot MUST return StorageError::SnapshotMissing.
    let err = storage
        .release_group_snapshot(&gid_a, "does-not-exist")
        .unwrap_err();
    assert!(
        matches!(err, cgka_traits::storage::StorageError::SnapshotMissing(_)),
        "expected SnapshotMissing, got {err:?}"
    );

    // 4. group_replay_state_fingerprint reacts to snapshot release and roundtrips via split partitions.
    let replay_a_with_snap = storage.group_replay_state_fingerprint(&gid_a).unwrap().unwrap();
    let all_ops = storage.export_all_partition_ops().unwrap();
    let mut loaded = LoadedMarmotPartitions::default();
    for op in &all_ops {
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
            _ => {}
        }
    }
    let reloaded = MarmotEngineStorage::from_loaded_partitions(&loaded).unwrap();
    assert_eq!(
        reloaded.group_replay_state_fingerprint(&gid_a).unwrap().unwrap(),
        replay_a_with_snap,
        "split anchor partitions must roundtrip replay state fingerprint identically"
    );
    storage.release_group_snapshot(&gid_a, "anchor-1").unwrap();
    assert_ne!(
        storage.group_replay_state_fingerprint(&gid_a).unwrap().unwrap(),
        replay_a_with_snap,
        "releasing snapshot must change replay state fingerprint"
    );

    // 5. Native SQLite Unix 0600 permissions on DB + WAL/SHM sidecars.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp_dir = std::env::temp_dir().join(format!(
            "nostrblue_marmot_perm_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let db_path = tmp_dir.join("marmot_test.sqlite");
        let mut store = NativeMarmotStore::open(&db_path, &"55".repeat(32), [0x77u8; 32])
            .expect("open file-backed NativeMarmotStore");
        store.apply_partition_ops(&all_ops, 1_775_000_000).unwrap();
        let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "SQLite DB file must have 0600 permissions");
        let loaded_from_disk = store.load_all_partitions().unwrap();
        assert!(
            !loaded_from_disk.group_anchors.is_empty(),
            "NativeMarmotStore must persist and reload group_anchors partitions"
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}

#[test]
fn phase3_kp_lifecycle_kind5_deletions_multidevice_suite_pow_and_persistent_f2e1() {
    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, now);
    let (mut bob_dev1, _) = init_ready_session(&bob_keys, now);
    let (mut bob_dev2, _) = init_ready_session(&bob_keys, now);

    // 1. Primary 0x0001 generated first; health + confirmed lifecycle + delete_key_package.
    let (dev1_kps, _) = bob_dev1.generate_key_packages(None, now).unwrap();
    assert_eq!(dev1_kps.len(), 2);
    assert_eq!(
        dev1_kps[0].ciphersuite, CIPHERSUITE_CLASSICAL_0X0001,
        "primary classical 0x0001 slot must be generated first"
    );
    assert_eq!(dev1_kps[1].ciphersuite, CIPHERSUITE_PQ_0X0020);
    let dev1_events: Vec<Event> = dev1_kps
        .iter()
        .cloned()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let _ = bob_dev1
        .record_key_package_published(
            dev1_kps[0].ciphersuite,
            &dev1_events[0].id.to_hex(),
            &dev1_kps[0].kp_ref_hex,
            now,
        )
        .unwrap();
    let _ = bob_dev1
        .record_key_package_published(
            dev1_kps[1].ciphersuite,
            &dev1_events[1].id.to_hex(),
            &dev1_kps[1].kp_ref_hex,
            now,
        )
        .unwrap();
    let health = bob_dev1.check_own_key_package_health(now);
    assert!(!health.needs_rotation, "fresh published KPs must not need rotation");
    assert_eq!(health.primary_kp_ref_hex.as_deref(), Some(dev1_kps[0].kp_ref_hex.as_str()));
    assert_eq!(health.secondary_kp_ref_hex.as_deref(), Some(dev1_kps[1].kp_ref_hex.as_str()));

    // 2. Multi-device Bob (Device 1: 0x0001+0x0020; Device 2: 0x0001 only):
    // founding ciphersuite auto-selection must fall back to 0x0001 to preserve Device 2.
    let (dev2_kps, _) = bob_dev2
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), now)
        .unwrap();
    let dev2_event = dev2_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();
    let mut mixed_candidates = dev1_events.clone();
    mixed_candidates.push(dev2_event.clone());

    let inspected = MdkAccountSession::inspect_peer_key_packages(&mixed_candidates, &[], now);
    assert_eq!(inspected.device_count, 2);
    assert!(inspected.has_post_quantum);
    assert!(inspected.has_classical);
    assert!(!inspected.all_devices_pq);

    let multi_created = alice
        .create_group(
            "Multi-Device Group".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            mixed_candidates.clone(),
            vec![],
            None,
            None,
            vec![],
            now + 1,
        )
        .expect("multi-device founding create");
    assert_eq!(
        multi_created.summary.ciphersuite, CIPHERSUITE_CLASSICAL_0X0001,
        "must choose 0x0001 when a peer device lacks 0x0020 so all devices are preserved"
    );
    assert_eq!(multi_created.welcomes.len(), 2, "both of Bob's devices must receive Welcomes");

    // 3. NIP-09 kind-5 `a`-tag deletion on Device 1's primary slot must also
    // exclude its derived secondary 0x0020 slot!
    let del_ev = nostr::event::EventBuilder::new(nostr::event::Kind::EventDeletion, "revoked")
        .tag(nostr::event::Tag::custom(
            "a",
            [format!("30443:{}:{}", bob_keys.public_key().to_hex(), dev1_kps[0].slot_id)],
        ))
        .custom_created_at(nostr::types::Timestamp::from(now + 10))
        .finalize(&bob_keys)
        .unwrap();
    let inspected_after_del =
        MdkAccountSession::inspect_peer_key_packages(&mixed_candidates, &[del_ev], now + 10);
    assert_eq!(
        inspected_after_del.device_count, 1,
        "primary slot kind-5 deletion must also remove its derived secondary 0x0020 slot"
    );
    assert!(!inspected_after_del.has_post_quantum);

    // 4. Policy A `0xF2E1` external ratchet-tree create + off-UI-thread PoW rewrap
    // + persistent receiver across cold worker restart!
    let (prepared_blob, _) = alice
        .prepare_create_group_external_tree(
            "External Tree Group".into(),
            "Policy A 0xF2E1".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            dev1_events,
            vec![],
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec!["https://blossom.example.com".into()],
            now + 20,
        )
        .expect("prepare_create_group_external_tree");
    let locator_url = format!("https://blossom.example.com/{}", prepared_blob.blob_sha256_hex);
    let ext_created = alice
        .commit_create_group_external_tree(
            &prepared_blob.blob_sha256_hex,
            vec![locator_url.clone()],
            now + 21,
        )
        .expect("commit_create_group_external_tree");
    assert_eq!(ext_created.welcomes.len(), 1);

    let (orig_wrap, rewrap_b64) = match &ext_created.welcomes[0] {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event,
            rewrap_material_b64,
            ..
        } => (
            gift_wrap_event.clone(),
            rewrap_material_b64
                .clone()
                .expect("PQ Welcome must carry rewrap_material_b64"),
        ),
        other => panic!("expected PreWrapped PQ Welcome, got {other:?}"),
    };

    // Re-wrap with NIP-13 PoW (8 bits) off-UI-thread and verify leading zero bits!
    let pow_wrap = alice
        .rewrap_welcome_with_pow(
            &bob_keys.public_key().to_hex(),
            &orig_wrap.as_json(),
            &rewrap_b64,
            8,
            now + 22,
        )
        .expect("rewrap_welcome_with_pow");
    assert!(pow_wrap.verify().is_ok());
    assert!(
        nostr::nips::nip13::get_leading_zero_bits(pow_wrap.id.to_bytes()) >= 8,
        "mined Welcome must satisfy requested NIP-13 PoW difficulty"
    );

    // Bob ingests the PoW-mined 0xF2E1 Welcome -> parked persistently in AccountPartition!
    let unwrapped = nip59::extract_rumor(&bob_keys, &pow_wrap).unwrap();
    let seal_json = nip44::decrypt(
        bob_keys.secret_key(),
        &pow_wrap.pubkey,
        &pow_wrap.content,
    )
    .unwrap();
    let rumor_json = serde_json::to_string(&unwrapped.rumor).unwrap();
    let ingest = bob_dev1
        .ingest_inbox_gift_wrap(&pow_wrap.as_json(), &seal_json, &rumor_json, now + 23)
        .expect("bob ingests 0xF2E1 Welcome");
    assert_eq!(ingest.outcome, "needs_ratchet_tree_fetch");
    assert!(
        !ingest.partition_ops.is_empty(),
        "0xF2E1 Welcome must emit dirty AccountPartition ops for durable persistence"
    );

    // Simulate cold worker restart on Bob's device from exported encrypted partitions!
    let all_bob_ops = bob_dev1.storage().export_all_partition_ops().unwrap();
    let mut bob_db = NativeMarmotStore::open_in_memory(&bob_keys.public_key().to_hex(), [0x33u8; 32]).unwrap();
    bob_db.apply_partition_ops(&all_bob_ops, now + 24).unwrap();
    let bob_loaded = bob_db.load_all_partitions().unwrap();
    let (mut bob_restarted, init_after_restart) =
        MdkAccountSession::init(&bob_keys.public_key().to_hex(), &bob_loaded, now + 25).unwrap();
    assert!(init_after_restart.ready);
    assert_eq!(
        init_after_restart.pending_welcomes.len(),
        1,
        "persisted 0xF2E1 Welcome must survive worker restart"
    );
    let welcome_id = init_after_restart.pending_welcomes[0].welcome_id_hex.clone();

    // User explicitly taps Accept after restart, supplying the downloaded Blossom blob!
    let joined = bob_restarted
        .accept_pending_welcome(&welcome_id, Some(prepared_blob.ciphertext_b64.clone()), None)
        .expect("bob accepts persisted 0xF2E1 Welcome after restart");
    assert_eq!(
        joined.summary.mls_group_id_hex,
        ext_created.summary.mls_group_id_hex
    );
    assert!(bob_restarted.list_pending_welcomes().is_empty());
}

#[test]
fn phase4_redacted_debug_avatar_hardening_sync_cursors_and_maintenance() {
    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // 1. Custom redacted Debug impls must NEVER leak secret hex or ciphertext.
    let secret_sentinel = "deadbeefcafebabe0123456789abcdefdeadbeefcafebabe0123456789abcdef";
    let mut png_with_text =
        nostrblue_protocol::media_placeholder::encode_rgba_png(2, 2, &[255; 16]).unwrap();
    let iend = png_with_text.split_off(png_with_text.len() - 12);
    let text_payload = b"Author\0LeakSecretGPS";
    png_with_text.extend_from_slice(&(text_payload.len() as u32).to_be_bytes());
    png_with_text.extend_from_slice(b"tEXt");
    png_with_text.extend_from_slice(text_payload);
    png_with_text.extend_from_slice(&[0, 0, 0, 0]);
    png_with_text.extend_from_slice(&iend);

    let prep_av =
        MdkAccountSession::prepare_group_avatar(&BASE64_STD.encode(&png_with_text), "image/png")
            .expect("valid png avatar prepares after metadata strip");
    let prep_dbg = format!("{prep_av:?}");
    assert!(
        !prep_dbg.contains(&prep_av.image_key_hex),
        "MarmotPreparedGroupAvatar Debug must redact image_key_hex"
    );
    assert!(
        !prep_dbg.contains(&prep_av.ciphertext_b64),
        "MarmotPreparedGroupAvatar Debug must redact ciphertext_b64"
    );

    // Spoofed avatar MIME is rejected prior to encryption.
    assert!(
        MdkAccountSession::prepare_group_avatar(&BASE64_STD.encode(&png_with_text), "image/jpeg")
            .is_err(),
        "PNG bytes declared as image/jpeg must be rejected"
    );
    assert!(
        MdkAccountSession::prepare_group_avatar(&BASE64_STD.encode(b"<svg/>"), "image/png")
            .is_err(),
        "SVG payload must be rejected"
    );

    let msg_redacted = nostrblue_protocol::marmot_types::DecryptedMarmotMessage {
        event_id: "ev1".into(),
        outer_event_id: "outer1".into(),
        mls_group_id_hex: "aa".repeat(32),
        nostr_group_id_hex: "bb".repeat(32),
        sender_pubkey_hex: alice_keys.public_key().to_hex(),
        kind: 9,
        tags: vec![],
        content: "TOP_SECRET_CHAT_PLAINTEXT".into(),
        created_at: now,
        epoch: 1,
        expires_at: None,
        retention_seconds: 0,
        moderation_grant: None,
        invalidated: false,
        origin_commit_id: None,
        media_secret_hex: Some(secret_sentinel.into()),
    };
    let msg_dbg = format!("{msg_redacted:?}");
    assert!(!msg_dbg.contains("TOP_SECRET_CHAT_PLAINTEXT"));
    assert!(!msg_dbg.contains(secret_sentinel));

    let ep_pin = nostrblue_protocol::marmot_types::MarmotEpochPin {
        epoch: 3,
        identity_hex: "11".repeat(32),
        media_secret_hex: secret_sentinel.into(),
        member_pubkeys: vec![alice_keys.public_key().to_hex()],
        encrypted_media_v2: false,
    };
    assert!(!format!("{ep_pin:?}").contains(secret_sentinel));

    // 2. Durable per-(group, relay) sync cursors advance monotonically and survive persistence.
    let (bob_kps, _) = bob.generate_key_packages(None, now).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let created = alice
        .create_group(
            "Phase 4 Group".into(),
            "Maintenance + Cursors".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events,
            vec![],
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec![],
            now + 1,
        )
        .expect("create group");
    let gid = created.summary.mls_group_id_hex.clone();

    let summary_dbg = format!("{:?}", created.summary);
    assert!(
        !summary_dbg.contains("Phase 4 Group"),
        "MarmotGroupSummary Debug must redact name/description"
    );

    let _ = alice.update_group_sync_cursors(&[
        (gid.clone(), "wss://relay.example.com".into(), now + 100),
    ]);
    // Lower timestamp must NOT regress the persisted cursor.
    let _ = alice.update_group_sync_cursors(&[
        (gid.clone(), "wss://relay.example.com".into(), now + 50),
    ]);
    let cursors = alice.get_group_sync_cursors().expect("get sync cursors");
    assert_eq!(
        cursors
            .iter()
            .find(|(g, r, _)| g == &gid && r == "wss://relay.example.com")
            .map(|(_, _, ts)| *ts),
        Some(now + 100),
        "sync cursor must advance monotonically"
    );

    // 3. Maintenance pass respects 60s quiet window after activity and becomes due after 36 days.
    let plan_immediate = alice.run_maintenance_pass(now + 5).expect("maintenance pass");
    assert!(
        !plan_immediate.due_self_update_groups.contains(&gid),
        "recently active group must not trigger immediate PCS rotation"
    );
    let plan_far_future = alice
        .run_maintenance_pass(now + 37 * 86_400)
        .expect("far-future maintenance pass");
    assert!(
        plan_far_future.due_self_update_groups.contains(&gid),
        "settled group past 36-day PCS cadence must be scheduled for maintenance SelfUpdate"
    );
    let _ = alice
        .mark_group_maintenance_rotated(&gid, now + 37 * 86_400)
        .expect("mark rotated");
    let plan_after_rotate = alice
        .run_maintenance_pass(now + 37 * 86_400 + 120)
        .expect("post-rotate maintenance pass");
    assert!(
        !plan_after_rotate.due_self_update_groups.contains(&gid),
        "group just rotated must not immediately re-trigger maintenance"
    );

    // 4. Avatar EXIF/tEXt was stripped before encryption and decrypts cleanly.
    let staged_av = alice
        .stage_update_group_metadata(
            &gid,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(Some(prep_av.clone())),
            false,
            now + 2,
        )
        .expect("stage avatar");
    let _ = alice
        .confirm_published(&gid, staged_av.pending_ref.unwrap())
        .expect("confirm avatar");
    let (dec_b64, dec_mime) = alice
        .decrypt_group_avatar(&gid, &prep_av.ciphertext_b64)
        .expect("decrypt avatar");
    assert_eq!(dec_mime, "image/png");
    let dec_bytes = BASE64_STD.decode(dec_b64.as_bytes()).unwrap();
    assert!(
        !dec_bytes.windows(13).any(|w| w == b"LeakSecretGPS"),
        "tEXt metadata chunk must be stripped prior to 0x8002 avatar encryption"
    );
}

#[test]
fn phase5_pq_reinit_0x0001_to_0x0020_end_to_end() {
    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // 1. Create classical 0x0001 group between Alice and Bob.
    let (bob_kps, _) = bob.generate_key_packages(None, now).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let created = alice
        .create_group(
            "Classical To PQ".into(),
            "Upgrade test".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events,
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            now + 1,
        )
        .expect("create 0x0001 group");
    let old_gid = created.summary.mls_group_id_hex.clone();
    assert_eq!(created.summary.ciphersuite, CIPHERSUITE_CLASSICAL_0X0001);
    assert!(!created.summary.is_post_quantum);

    let bob_joined = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        created.welcomes[0].clone(),
        now + 2,
    );
    assert!(bob_joined.auto_joined_group.is_some());

    // 2. Check ReInit readiness: capabilities ready, offers not yet collected.
    let r1 = alice
        .get_reinit_readiness(&old_gid, CIPHERSUITE_PQ_0X0020)
        .expect("initial reinit readiness");
    assert!(r1.all_capabilities_ready);
    assert!(!r1.all_offers_ready);

    // 3. Alice broadcasts inner kind 462 -> Bob auto-replies with inner kind 463 PQ offer!
    let req_462 = alice
        .request_reinit_key_packages(&old_gid, CIPHERSUITE_PQ_0X0020, now + 3)
        .expect("send 462 ReInit request");
    let proc_bob_462 = bob
        .process_group_event(&req_462.outer_event.expect("462 outer"))
        .expect("bob ingests 462");
    assert!(
        proc_bob_462.effects.messages.is_empty(),
        "kind 462 must not leak into chat messages"
    );
    assert_eq!(
        proc_bob_462.effects.auto_app_messages.len(),
        1,
        "Bob must automatically respond to kind 462 with a kind 463 PQ KeyPackage offer"
    );

    // 4. Alice ingests Bob's kind 463 offer -> readiness flips to all_offers_ready!
    let (offer_463_ev, _) = proc_bob_462.effects.auto_app_messages[0].clone();
    let proc_alice_463 = alice
        .process_group_event(&offer_463_ev)
        .expect("alice ingests 463");
    assert!(
        proc_alice_463.effects.messages.is_empty(),
        "kind 463 must not leak into chat messages"
    );
    let r2 = alice
        .get_reinit_readiness(&old_gid, CIPHERSUITE_PQ_0X0020)
        .expect("post-offer reinit readiness");
    assert!(r2.all_offers_ready, "all offers must now be ready: {r2:?}");

    // 5. Alice stages + confirms Phase-1 ReInit Commit -> settles G_old and owes Phase 2!
    let staged_reinit = alice
        .stage_reinit_commit(&old_gid, CIPHERSUITE_PQ_0X0020, now + 4)
        .expect("stage ReInit commit");
    let reinit_commit_ev = staged_reinit.commit_event.expect("ReInit commit event");
    let mut confirmed_reinit = alice
        .confirm_published(&old_gid, staged_reinit.pending_ref.expect("pending_ref"))
        .expect("confirm ReInit commit");
    if !confirmed_reinit
        .effects
        .owed_reinit_phase2_group_ids
        .contains(&old_gid)
        && let (Some(ms), _) = alice
            .prepare_convergence_delay(&old_gid)
            .expect("prepare reinit convergence")
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let conv = alice
            .advance_convergence(Some(&old_gid))
            .expect("converge reinit on alice");
        confirmed_reinit.effects = conv.effects;
    }
    assert!(
        confirmed_reinit
            .effects
            .owed_reinit_phase2_group_ids
            .contains(&old_gid),
        "Alice must owe Phase 2 after G_old settles"
    );

    // Bob ingests Phase-1 ReInit Commit and settles G_old.
    let _ = bob
        .process_group_event(&reinit_commit_ev)
        .expect("bob ingests ReInit commit");
    if let (Some(ms), _) = bob
        .prepare_convergence_delay(&old_gid)
        .expect("prepare bob reinit convergence")
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = bob
            .advance_convergence(Some(&old_gid))
            .expect("converge bob reinit");
    }

    // 6. Alice runs Phase 2 -> creates Epoch-1 0x0020 PQ successor G_new + Bob joins!
    let phase2 = alice
        .complete_reinit_phase2(&old_gid, now + 6)
        .expect("complete ReInit Phase 2");
    assert_eq!(phase2.new_group.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(phase2.new_group.is_post_quantum);
    assert_eq!(phase2.welcomes.len(), 1);
    let new_gid = phase2.new_group.mls_group_id_hex.clone();

    let bob_pq_join = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        phase2.welcomes[0].clone(),
        now + 7,
    );
    let bob_new = bob_pq_join
        .auto_joined_group
        .expect("Bob must auto-join Epoch-1 PQ successor G_new");
    assert_eq!(bob_new.mls_group_id_hex, new_gid);
    assert_eq!(bob_new.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(bob_new.is_post_quantum);

    // 7. Alice and Bob exchange PQ encrypted messages in G_new!
    let sent = alice
        .encrypt_group_app_event(
            &new_gid,
            KIND_INNER_CHAT_RUMOR,
            "upgraded to post-quantum!".into(),
            vec![],
            now + 8,
            None,
            None,
            None,
        )
        .expect("alice sends PQ message in G_new");
    let proc = bob
        .process_group_event(&sent.outer_event.expect("outer"))
        .expect("bob decrypts PQ message in G_new");
    match proc.outcome.expect("outcome") {
        MarmotProcessedEvent::ApplicationMessage(m) => {
            assert_eq!(m.content, "upgraded to post-quantum!");
        }
        other => panic!("expected ApplicationMessage, got {other:?}"),
    }
}

fn ops_to_loaded_partitions(ops: &[StoragePartitionOp]) -> LoadedMarmotPartitions {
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
                loaded
                    .groups
                    .push((group_id_hex.clone(), bytes_b64.clone()));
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
    loaded
}

#[test]
fn p1_61_delete_group_cascades_all_five_account_partition_tables() {
    use cgka_traits::maintenance::{
        DurableGroupEvolution, DurableTransportFanout, GroupEvolutionPhase, GroupEvolutionSemantic,
        MaintenanceObligation, MaintenancePhase, MaintenanceTrigger,
    };
    use cgka_traits::storage::{MaintenanceStorage, OutboundFanoutStorage, SiblingAddStorage};
    use cgka_traits::transport::{TransportEnvelope, TransportMessage, TransportSource, Timestamp};
    use cgka_traits::transport_adapter::{
        OutboundFanout, TransportEndpoint, TransportPublishRequest, TransportPublishTarget,
    };

    let storage = MarmotEngineStorage::new_empty();
    let gid_del = GroupId::new(vec![0xD1; 32]);
    let gid_keep = GroupId::new(vec![0xE2; 32]);
    storage
        .put_group_keeping_roster(&sample_group(gid_del.as_slice(), "Delete Me"))
        .unwrap();
    storage
        .put_group_keeping_roster(&sample_group(gid_keep.as_slice(), "Keep Me"))
        .unwrap();

    let make_msg = |byte: u8, tg: Vec<u8>| TransportMessage {
        id: MessageId::new(vec![byte; 32]),
        payload: b"{}".to_vec(),
        timestamp: Timestamp(T0),
        causal_deps: Vec::new(),
        source: TransportSource("nostr".to_string()),
        envelope: TransportEnvelope::GroupMessage {
            transport_group_id: tg,
        },
    };
    let make_target = |gid: &GroupId, tg: Vec<u8>| TransportPublishTarget::Group {
        group_id: gid.clone(),
        transport_group_id: tg,
        endpoints: vec![TransportEndpoint("wss://relay.example.com".to_string())],
    };

    // 1. outbound_fanouts
    let tg_del = vec![0x11; 32];
    let tg_keep = vec![0x22; 32];
    let fanout_del = OutboundFanout::stage(
        TransportPublishRequest {
            account_id: MemberId::new(vec![0xAA; 32]),
            message: make_msg(0x01, tg_del.clone()),
            target: make_target(&gid_del, tg_del.clone()),
            required_acks: 1,
        },
        None,
        Some(gid_del.clone()),
        T0 * 1_000,
    )
    .expect("stage del fanout");
    let fanout_keep = OutboundFanout::stage(
        TransportPublishRequest {
            account_id: MemberId::new(vec![0xAA; 32]),
            message: make_msg(0x02, tg_keep.clone()),
            target: make_target(&gid_keep, tg_keep.clone()),
            required_acks: 1,
        },
        None,
        Some(gid_keep.clone()),
        T0 * 1_000,
    )
    .expect("stage keep fanout");
    storage.put_outbound_fanout(&fanout_del).unwrap();
    storage.put_outbound_fanout(&fanout_keep).unwrap();

    // 2. maintenance_obligations
    let make_obl = |id_byte: u8, gid: &GroupId| MaintenanceObligation {
        id: MessageId::new(vec![id_byte; 32]),
        group_id: gid.clone(),
        trigger: MaintenanceTrigger::Periodic,
        phase: MaintenancePhase::Quiet,
        created_at: Timestamp(T0),
        operational_target_at: None,
        overdue: false,
        eose_deadline_at: None,
        grace_until: None,
        quiet_since: None,
        own_leaf_baseline_hash: None,
        sampled_jitter_ms: 0,
        not_before: None,
        attempt_count: 0,
        semantic_rearm_count: 0,
        last_failure_code: None,
    };
    storage
        .put_maintenance_obligation(&make_obl(0x03, &gid_del))
        .unwrap();
    storage
        .put_maintenance_obligation(&make_obl(0x04, &gid_keep))
        .unwrap();

    // 3. group_evolutions
    let make_evo = |id_byte: u8, gid: &GroupId| DurableGroupEvolution {
        id: MessageId::new(vec![id_byte; 32]),
        group_id: gid.clone(),
        source_epoch: EpochId(0),
        target_epoch: EpochId(1),
        phase: GroupEvolutionPhase::Prepared,
        semantic: GroupEvolutionSemantic::Invite,
        own_leaf_before_hash: None,
        removal_members: Vec::new(),
        signed_message_id: None,
        pending_ref: None,
    };
    storage
        .put_group_evolution(&make_evo(0x05, &gid_del))
        .unwrap();
    storage
        .put_group_evolution(&make_evo(0x06, &gid_keep))
        .unwrap();

    // 4. transport_fanouts
    let make_tf = |id_byte: u8, gid: &GroupId, tg: Vec<u8>| DurableTransportFanout {
        id: MessageId::new(vec![id_byte; 32]),
        group_id: Some(gid.clone()),
        evolution_id: None,
        exact_message: make_msg(id_byte, tg.clone()),
        pow_message: None,
        target: make_target(gid, tg),
        targets: Vec::new(),
        required_acks: 1,
        evolution_confirmed: false,
        possible_exposure: false,
        created_at: Timestamp(T0),
        bounded_until: None,
    };
    storage
        .put_transport_fanout(&make_tf(0x07, &gid_del, tg_del))
        .unwrap();
    storage
        .put_transport_fanout(&make_tf(0x08, &gid_keep, tg_keep))
        .unwrap();

    // 5. sibling_adds
    storage
        .record_sibling_adds(&gid_del, &[[0x91; 32]], T0)
        .unwrap();
    storage
        .record_sibling_adds(&gid_keep, &[[0x92; 32]], T0)
        .unwrap();

    // Drain initial dirty flags so we assert delete_group marks AccountPartition dirty.
    let _ = storage.take_dirty_partition_ops().unwrap();

    storage.delete_group(&gid_del).unwrap();

    let ops = storage.take_dirty_partition_ops().unwrap();
    assert!(
        ops.iter()
            .any(|op| matches!(op, StoragePartitionOp::PutAccount { .. })),
        "delete_group cascading account tables must mark AccountPartition dirty"
    );
    assert!(
        ops.iter()
            .any(|op| matches!(op, StoragePartitionOp::DeleteGroup { .. })),
        "delete_group must emit DeleteGroup"
    );
    assert!(
        ops.iter()
            .any(|op| matches!(op, StoragePartitionOp::DeleteGroupAnchors { .. })),
        "delete_group must emit DeleteGroupAnchors"
    );

    let fanouts = storage.list_outbound_fanouts().unwrap();
    assert_eq!(fanouts.len(), 1);
    assert_eq!(fanouts[0].group_id(), Some(&gid_keep));

    let obls = storage.list_maintenance_obligations().unwrap();
    assert_eq!(obls.len(), 1);
    assert_eq!(obls[0].group_id, gid_keep);

    let evos = storage.list_group_evolutions().unwrap();
    assert_eq!(evos.len(), 1);
    assert_eq!(evos[0].group_id, gid_keep);

    let tfs = storage.list_transport_fanouts().unwrap();
    assert_eq!(tfs.len(), 1);
    assert_eq!(tfs[0].group_id.as_ref(), Some(&gid_keep));

    let sibs = storage.sibling_adds().unwrap();
    assert_eq!(sibs.len(), 1);
    assert_eq!(sibs[0].group_id, gid_keep);
}

#[test]
fn p1_62_legacy_anchor_migration_preserves_existing_and_marks_dirty() {
    use cgka_traits::storage::GroupStateCheckpointRef;
    use nostrblue_marmot::mdk_storage::partitions::{
        GroupAnchorsPartition, GroupPartition, StoredGroupCheckpoint, StoredGroupSnapshot,
        encode_partition,
    };

    let gid = GroupId::new(vec![0xC3; 32]);
    let gid_hex = hex::encode(gid.as_slice());

    let mut legacy_group = GroupPartition {
        group: Some(sample_group(gid.as_slice(), "Legacy Migrated")),
        ..Default::default()
    };
    legacy_group.snapshots.insert(
        "shared".to_string(),
        StoredGroupSnapshot {
            group: sample_group(gid.as_slice(), "Legacy Old"),
            convergence_policy: None,
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
            messages: None,
            message_insert_orders: None,
            queued_outbound_intents: None,
            pending_application_events: None,
            fingerprint: [0x11; 32],
        },
    );
    legacy_group.snapshots.insert(
        "legacy-only".to_string(),
        StoredGroupSnapshot {
            group: sample_group(gid.as_slice(), "Legacy Only"),
            convergence_policy: None,
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
            messages: None,
            message_insert_orders: None,
            queued_outbound_intents: None,
            pending_application_events: None,
            fingerprint: [0x22; 32],
        },
    );
    legacy_group.checkpoints.insert(
        "cp-shared".to_string(),
        StoredGroupCheckpoint {
            meta: GroupStateCheckpointRef {
                id: "cp-shared".to_string(),
                resulting_epoch: EpochId(1),
            },
            group: sample_group(gid.as_slice(), "Legacy CP"),
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
        },
    );
    legacy_group.checkpoints.insert(
        "cp-legacy".to_string(),
        StoredGroupCheckpoint {
            meta: GroupStateCheckpointRef {
                id: "cp-legacy".to_string(),
                resulting_epoch: EpochId(2),
            },
            group: sample_group(gid.as_slice(), "Legacy Only CP"),
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
        },
    );

    let mut existing_anchors = GroupAnchorsPartition::default();
    existing_anchors.snapshots.insert(
        "shared".to_string(),
        StoredGroupSnapshot {
            group: sample_group(gid.as_slice(), "Newer Split Anchor"),
            convergence_policy: None,
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
            messages: None,
            message_insert_orders: None,
            queued_outbound_intents: None,
            pending_application_events: None,
            fingerprint: [0x99; 32],
        },
    );
    existing_anchors.checkpoints.insert(
        "cp-shared".to_string(),
        StoredGroupCheckpoint {
            meta: GroupStateCheckpointRef {
                id: "cp-shared".to_string(),
                resulting_epoch: EpochId(99),
            },
            group: sample_group(gid.as_slice(), "Newer Split CP"),
            validated_tree_marker: None,
            openmls_group_values: Default::default(),
        },
    );

    let loaded = LoadedMarmotPartitions {
        account_b64: None,
        groups: vec![(
            gid_hex.clone(),
            BASE64_STD.encode(encode_partition(&legacy_group).unwrap()),
        )],
        group_anchors: vec![(
            gid_hex.clone(),
            BASE64_STD.encode(encode_partition(&existing_anchors).unwrap()),
        )],
    };

    let restored = MarmotEngineStorage::from_loaded_partitions(&loaded).unwrap();

    // Existing split anchor MUST NOT be overwritten by legacy inline copy.
    assert_eq!(
        restored.group_snapshot_fingerprint(&gid, "shared").unwrap(),
        Some([0x99; 32]),
        "existing split snapshot must take precedence over legacy inline snapshot"
    );
    // Legacy-only snapshot MUST be migrated into split anchors.
    assert_eq!(
        restored
            .group_snapshot_fingerprint(&gid, "legacy-only")
            .unwrap(),
        Some([0x22; 32]),
        "legacy-only snapshot must migrate into group_anchors"
    );
    let cps = restored.list_group_state_checkpoints(&gid).unwrap();
    assert_eq!(
        cps.iter()
            .find(|c| c.id == "cp-shared")
            .map(|c| c.resulting_epoch),
        Some(EpochId(99)),
        "existing split checkpoint must not be overwritten"
    );
    assert_eq!(
        cps.iter()
            .find(|c| c.id == "cp-legacy")
            .map(|c| c.resulting_epoch),
        Some(EpochId(2)),
        "legacy-only checkpoint must migrate into group_anchors"
    );

    // Dirty flags MUST be set for both GroupAnchors and Group so migration persists!
    let dirty_ops = restored.take_dirty_partition_ops().unwrap();
    assert!(
        dirty_ops.iter().any(|op| matches!(
            op,
            StoragePartitionOp::PutGroupAnchors { group_id_hex, .. } if group_id_hex == &gid_hex
        )),
        "migrated group anchors must be marked dirty"
    );
    assert!(
        dirty_ops.iter().any(|op| matches!(
            op,
            StoragePartitionOp::PutGroup { group_id_hex, .. } if group_id_hex == &gid_hex
        )),
        "legacy group partition stripped of inline anchors must be marked dirty"
    );
}

#[test]
fn p1_51_restore_dirty_from_ops_rearms_failed_commit_for_retry() {
    let storage = MarmotEngineStorage::new_empty();
    let gid = GroupId::new(vec![0x51; 32]);
    let gid_hex = hex::encode(gid.as_slice());

    let _ = storage.get_or_create_ml_dsa_seed().unwrap();
    storage
        .put_group_keeping_roster(&sample_group(gid.as_slice(), "Dirty Restore"))
        .unwrap();
    storage.create_group_state_snapshot(&gid, "snap-1").unwrap();

    let drained = storage.take_dirty_partition_ops().unwrap();
    assert!(
        drained
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutAccount { .. }))
    );
    assert!(
        drained
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutGroup { .. }))
    );
    assert!(
        drained
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutGroupAnchors { .. }))
    );
    assert!(
        storage.take_dirty_partition_ops().unwrap().is_empty(),
        "dirty set must be clear immediately after take_dirty_partition_ops"
    );

    // Simulate persistence failure: restore dirty flags from the uncommitted ops.
    storage.restore_dirty_from_ops(&drained).unwrap();
    let retried = storage.take_dirty_partition_ops().unwrap();
    assert!(
        retried
            .iter()
            .any(|op| matches!(op, StoragePartitionOp::PutAccount { .. }))
    );
    assert!(retried.iter().any(|op| matches!(
        op,
        StoragePartitionOp::PutGroup { group_id_hex, .. } if group_id_hex == &gid_hex
    )));
    assert!(retried.iter().any(|op| matches!(
        op,
        StoragePartitionOp::PutGroupAnchors { group_id_hex, .. } if group_id_hex == &gid_hex
    )));

    // Simulate a failed delete commit too.
    storage.delete_group(&gid).unwrap();
    let del_ops = storage.take_dirty_partition_ops().unwrap();
    storage.restore_dirty_from_ops(&del_ops).unwrap();
    let retried_del = storage.take_dirty_partition_ops().unwrap();
    assert!(retried_del.iter().any(|op| matches!(
        op,
        StoragePartitionOp::DeleteGroup { group_id_hex, .. } if group_id_hex == &gid_hex
    )));
    assert!(retried_del.iter().any(|op| matches!(
        op,
        StoragePartitionOp::DeleteGroupAnchors { group_id_hex, .. } if group_id_hex == &gid_hex
    )));
}

#[test]
fn p1_50_reload_partitions_preserves_pairing_rejects_staged_and_propagates_errors() {
    let keys = Keys::generate();
    let (mut session, _) = init_ready_session(&keys, T0);
    let (kps, _) = session.generate_key_packages(None, T0 + 1).unwrap();
    let primary_kp = kps
        .iter()
        .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
        .expect("primary KP");
    let kp_ev = primary_kp
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&keys)
        .unwrap();

    // 1. Active in-memory pairing state must survive cross-tab ReloadPartitions.
    let (st, _, _, _) = session
        .pairing_start_new_device(&kp_ev.id.to_hex(), &primary_kp.kp_ref_hex, T0 + 2)
        .expect("start pairing");
    assert_eq!(st.unwrap().phase, "awaiting_answer");

    let valid_ops = session.storage().export_all_partition_ops().unwrap();
    let loaded = ops_to_loaded_partitions(&valid_ops);
    let reload_res = session
        .reload_partitions(&loaded, T0 + 3)
        .expect("reload with valid partitions");
    assert!(reload_res.ready);

    // Pairing cancel still finds and cancels the preserved in-memory pairing session.
    let (_, cancel_kind, _, _) = session.pairing_cancel().expect("cancel preserved pairing");
    assert!(
        cancel_kind.is_some(),
        "pairing_new must be preserved across ReloadPartitions"
    );

    // 2. Corrupt partitions return Err and leave live session intact.
    let bad_loaded = LoadedMarmotPartitions {
        account_b64: Some("!!!not-valid-base64!!!".to_string()),
        groups: Vec::new(),
        group_anchors: Vec::new(),
    };
    assert!(
        session.reload_partitions(&bad_loaded, T0 + 4).is_err(),
        "corrupt ReloadPartitions must propagate error"
    );
    assert!(
        session.is_ready(),
        "failed ReloadPartitions must leave live session intact"
    );

    // 3. Staged in-memory MLS commit (EpochState::PendingPublish) blocks destructive reload.
    let created = session
        .create_group(
            "Reload Guard".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            vec![],
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            T0 + 5,
        )
        .expect("create group");
    let gid = created.summary.mls_group_id_hex.clone();
    let staged = session
        .stage_self_update(&gid, T0 + 6)
        .expect("stage self update");
    assert!(session.has_blocking_staged_state());

    let post_stage_ops = session.storage().export_all_partition_ops().unwrap();
    let post_stage_loaded = ops_to_loaded_partitions(&post_stage_ops);
    assert!(
        session
            .reload_partitions(&post_stage_loaded, T0 + 7)
            .is_err(),
        "ReloadPartitions must refuse destructive reload while PendingPublish is active"
    );

    // Staged commit remains valid and confirms cleanly after refused reload!
    let _ = session
        .confirm_published(&gid, staged.pending_ref.expect("pending_ref"))
        .expect("confirm staged commit after refused reload");
    assert!(!session.has_blocking_staged_state());
}

#[test]
fn p1_56_unsafe_group_avatar_urls_rejected_on_stage() {
    let keys = Keys::generate();
    let (mut session, _) = init_ready_session(&keys, T0);
    let created = session
        .create_group(
            "Avatar Validation".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            vec![],
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            T0 + 1,
        )
        .expect("create group");
    let gid = created.summary.mls_group_id_hex;

    for unsafe_url in [
        "http://example.com/avatar.png",
        "https://127.0.0.1/avatar.png",
        "https://10.0.0.1/avatar.png",
        "https://localhost/avatar.png",
        "javascript:alert(1)",
    ] {
        let res = session.stage_update_group_metadata(
            &gid,
            None,
            None,
            None,
            None,
            None,
            Some(Some(unsafe_url.to_string())),
            None,
            None,
            None,
            false,
            T0 + 2,
        );
        assert!(
            res.is_err(),
            "unsafe 0x8007 avatar URL `{unsafe_url}` must be rejected"
        );
    }

    let ok_res = session.stage_update_group_metadata(
        &gid,
        None,
        None,
        None,
        None,
        None,
        Some(Some("https://cdn.example.com/avatar.png".to_string())),
        None,
        None,
        None,
        false,
        T0 + 3,
    );
    assert!(
        ok_res.is_ok(),
        "public HTTPS 0x8007 avatar URL must be accepted: {ok_res:?}"
    );
}

#[test]
fn p1_58_pending_application_events_acknowledged_and_not_replayed_after_restart() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    let (bob_kps, _) = bob.generate_key_packages(None, T0 + 1).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();

    let created = alice
        .create_group(
            "Outbox Ack".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events,
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            T0 + 2,
        )
        .expect("alice creates group");
    let gid = created.summary.mls_group_id_hex.clone();

    let join_res = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        created.welcomes[0].clone(),
        T0 + 3,
    );
    assert!(join_res.auto_joined_group.is_some());
    if !join_res.effects.pending_app_event_ids.is_empty() {
        let _ = bob
            .acknowledge_pending_application_events(&join_res.effects.pending_app_event_ids)
            .expect("ack join event");
    }

    let sent = alice
        .encrypt_group_app_event(
            &gid,
            KIND_INNER_CHAT_RUMOR,
            "hello durable outbox".into(),
            vec![],
            T0 + 4,
            None,
            None,
            None,
        )
        .expect("alice sends message");
    let proc = bob
        .process_group_event(&sent.outer_event.expect("outer"))
        .expect("bob ingests message");
    assert!(
        !proc.effects.pending_app_event_ids.is_empty(),
        "MessageReceived must expose pending_app_event_ids for host acknowledgement"
    );
    assert!(
        !bob.storage()
            .list_pending_application_events()
            .unwrap()
            .is_empty(),
        "pending_application_events must remain durable until host acknowledges"
    );

    let ack_ops = bob
        .acknowledge_pending_application_events(&proc.effects.pending_app_event_ids)
        .expect("acknowledge pending app events");
    assert!(
        !ack_ops.is_empty(),
        "acknowledging pending_application_events must emit dirty partition ops"
    );
    assert!(
        bob.storage()
            .list_pending_application_events()
            .unwrap()
            .is_empty(),
        "pending_application_events outbox must be empty after acknowledgement"
    );

    // Cold restart from exported partitions must NOT replay the acknowledged message!
    let all_ops = bob.storage().export_all_partition_ops().unwrap();
    let loaded = ops_to_loaded_partitions(&all_ops);
    let (_, restarted_init) =
        MdkAccountSession::init(&bob_keys.public_key().to_hex(), &loaded, T0 + 10)
            .expect("cold restart bob");
    assert!(restarted_init.ready);
    assert!(
        restarted_init.effects.messages.is_empty(),
        "acknowledged messages must not replay after cold restart"
    );
    assert!(
        restarted_init.effects.pending_app_event_ids.is_empty(),
        "acknowledged pending_app_event_ids must stay empty after cold restart"
    );
}

#[test]
fn p1_63_outbound_welcomes_bind_list_outstanding_and_settle_on_delivery() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    let (bob_kps, _) = bob.generate_key_packages(None, T0 + 1).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();

    // 1. PQ (`0x0020`) founding Welcome is sealed & bound immediately by convert_outbound_welcomes.
    let pq_group = alice
        .create_group(
            "PQ Custody".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events.clone(),
            vec![],
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec![],
            T0 + 2,
        )
        .expect("create PQ group");
    let pq_wrap_id = match &pq_group.welcomes[0] {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event.id.to_hex(),
        other => panic!("expected PQ PreWrapped Welcome, got {other:?}"),
    };
    let (outstanding_pq, _, _) = alice
        .list_outstanding_sent_welcomes(T0 + 3)
        .expect("list outstanding PQ welcomes");
    assert!(
        outstanding_pq
            .iter()
            .any(|w| w.welcome_id_hex == pq_wrap_id),
        "bound PQ Welcome must appear in MDK outstanding_sent_welcomes"
    );
    let settle_pq_ops = alice
        .mark_outbound_welcome_delivered(&pq_wrap_id)
        .expect("mark PQ welcome delivered");
    assert!(!settle_pq_ops.is_empty());
    let (after_pq, _, _) = alice
        .list_outstanding_sent_welcomes(T0 + 4)
        .expect("list after PQ delivery");
    assert!(
        !after_pq.iter().any(|w| w.welcome_id_hex == pq_wrap_id),
        "delivered PQ Welcome must no longer be outstanding"
    );

    // 2. Classical (`0x0001`) founding Welcome (MDK attaches 0x8014 X-Wing wrap to modern
    //    KPs so it may arrive PreWrapped; if ClassicalRumor is returned, bind via
    //    `bind_sealed_welcome`) settles cleanly through MDK custody.
    let (bob_kps_2, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 5)
        .unwrap();
    let bob_kp_events_2: Vec<Event> = bob_kps_2
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let cl_group = alice
        .create_group(
            "Classical Custody".into(),
            "".into(),
            vec!["wss://relay.example.com".into()],
            vec![],
            bob_kp_events_2,
            vec![],
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec![],
            T0 + 6,
        )
        .expect("create Classical group");
    let cl_wrap_id = match cl_group.welcomes[0].clone() {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event.id.to_hex(),
        MarmotOutboundWelcome::ClassicalRumor {
            local_id_hex,
            rumor_444,
            ..
        } => {
            let wrapped = nip59::GiftWrapBuilder::new(bob_keys.public_key(), rumor_444)
                .finalize(&alice_keys)
                .expect("wrap classical Welcome");
            let bind_ops = alice
                .bind_sealed_welcome(
                    &local_id_hex,
                    &bob_keys.public_key().to_hex(),
                    &wrapped,
                    None,
                    T0 + 7,
                )
                .expect("bind sealed classical Welcome");
            assert!(!bind_ops.is_empty());
            wrapped.id.to_hex()
        }
    };

    let (outstanding_cl, _, _) = alice
        .list_outstanding_sent_welcomes(T0 + 8)
        .expect("list outstanding classical welcomes");
    assert!(
        outstanding_cl
            .iter()
            .any(|w| w.welcome_id_hex == cl_wrap_id),
        "bound classical Welcome must appear in MDK outstanding_sent_welcomes"
    );
    let _ = alice
        .mark_outbound_welcome_delivered(&cl_wrap_id)
        .expect("mark classical Welcome delivered");
    let (after_cl, _, _) = alice
        .list_outstanding_sent_welcomes(T0 + 9)
        .expect("list after classical delivery");
    assert!(
        !after_cl.iter().any(|w| w.welcome_id_hex == cl_wrap_id),
        "delivered classical Welcome must no longer be outstanding"
    );
}

#[test]
fn p1_66_pairing_new_cleared_on_peer_cancel_and_does_not_hijack_existing_device() {
    let account_keys = Keys::generate();
    let (mut dev_a, _) = init_ready_session(&account_keys, T0);
    let (mut dev_b, _) = init_ready_session(&account_keys, T0);

    let (a_kps, _) = dev_a.generate_key_packages(None, T0 + 1).unwrap();
    let a_primary = a_kps
        .iter()
        .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
        .expect("dev_a primary KP");
    let a_kp_ev = a_primary
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();

    // 1. dev_a starts as NewDevice; dev_b receives request, answers (entering
    //    `Answered`), and then cancels -> emits kind 456 Cancel.
    let (_, req_kind, req_content, _) = dev_a
        .pairing_start_new_device(&a_kp_ev.id.to_hex(), &a_primary.kp_ref_hex, T0 + 2)
        .expect("dev_a starts pairing");
    let _ = dev_b
        .pairing_handle_message(req_kind.unwrap(), &req_content.unwrap(), T0 + 2, T0 + 3)
        .expect("dev_b receives request");
    let _ = dev_b
        .pairing_answer_existing_device(
            &a_kp_ev.id.to_hex(),
            &a_primary.kp_ref_hex,
            Some(a_kp_ev),
            T0 + 3,
        )
        .expect("dev_b answers request");
    let (_, cancel_kind, cancel_content, _) = dev_b.pairing_cancel().expect("dev_b cancels");

    // 2. dev_a receives Cancel -> NewDeviceEvent::Ended MUST clear `self.pairing_new`!
    let (ended_st, _, _, _) = dev_a
        .pairing_handle_message(
            cancel_kind.expect("cancel kind"),
            &cancel_content.expect("cancel content"),
            T0 + 4,
            T0 + 4,
        )
        .expect("dev_a handles peer cancel");
    assert_eq!(ended_st.unwrap().phase, "ended");

    // 3. Now dev_b initiates a NEW PairingRequest (kind 452) and sends it to dev_a.
    //    Because `dev_a.pairing_new` was cleared, dev_a's ExistingDevicePairing
    //    MUST handle it instead of being hijacked by a stale `pairing_new`!
    let (b_kps, _) = dev_b.generate_key_packages(None, T0 + 5).unwrap();
    let b_primary = b_kps
        .iter()
        .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
        .expect("dev_b primary KP");
    let b_kp_ev = b_primary
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();
    let (_, req2_kind, req2_content, _) = dev_b
        .pairing_start_new_device(&b_kp_ev.id.to_hex(), &b_primary.kp_ref_hex, T0 + 6)
        .expect("dev_b starts fresh pairing");
    let (handled_st, _, _, _) = dev_a
        .pairing_handle_message(req2_kind.unwrap(), &req2_content.unwrap(), T0 + 6, T0 + 7)
        .expect("dev_a handles subsequent PairingRequest as existing device");
    let handled_st = handled_st.expect("dev_a must produce existing_device status");
    assert_eq!(handled_st.role, "existing_device");
    assert_eq!(handled_st.phase, "requested");
}

#[test]
fn phase0_snapshot_restore_preserves_acknowledged_outbox_and_prunes_discarded() {
    use cgka_traits::engine::GroupEvent;
    use cgka_traits::message::{MessageRecord, MessageState};
    use cgka_traits::storage::{MessageStorage, StorageError};
    use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};

    let storage = MarmotEngineStorage::new_empty();
    let gid = GroupId::new(vec![0xAB; 32]);
    storage
        .put_group_keeping_roster(&sample_group(gid.as_slice(), "Outbox Test"))
        .unwrap();

    let m1 = MessageId::new(vec![0x01; 32]);
    let m2 = MessageId::new(vec![0x02; 32]);
    let m3 = MessageId::new(vec![0x03; 32]);
    let make_rec = |id: &MessageId| MessageRecord {
        id: id.clone(),
        group_id: gid.clone(),
        epoch: EpochId(1),
        state: MessageState::Processed,
        payload: vec![1, 2, 3],
        deferred_peel: None,
    };
    let make_ev = |id: &MessageId| GroupEvent::MessageReceived {
        group_id: gid.clone(),
        message_id: id.clone(),
        epoch: EpochId(1),
        sender: MemberId::new(vec![0xAA; 32]),
        sender_leaf_index: Some(0),
        payload: b"hello".to_vec(),
        authority: None,
        retention: Default::default(),
        encrypted_media_secret: None,
    };

    // Put m1 and m2 and enqueue both in the pending application outbox.
    storage.put_message(&make_rec(&m1)).unwrap();
    storage.put_message(&make_rec(&m2)).unwrap();
    storage.put_pending_application_event(&make_ev(&m1)).unwrap();
    storage.put_pending_application_event(&make_ev(&m2)).unwrap();

    // Capture full snapshot while m1 and m2 are pending.
    storage.create_group_snapshot(&gid, "snap-1").unwrap();

    // Acknowledge m1 (host delivered it), and add post-snapshot m3.
    storage
        .delete_pending_application_events(std::slice::from_ref(&m1))
        .unwrap();
    storage.put_message(&make_rec(&m3)).unwrap();
    storage.put_pending_application_event(&make_ev(&m3)).unwrap();

    // Restore snap-1: m1 MUST stay acknowledged (not resurrected), m2 MUST stay
    // pending (source message survived), and m3 MUST be pruned (discarded by rollback).
    storage.rollback_group_to_snapshot(&gid, "snap-1").unwrap();
    let pending = storage.list_pending_application_events().unwrap();
    assert_eq!(pending.len(), 1);
    match &pending[0] {
        GroupEvent::MessageReceived { message_id, .. } => assert_eq!(message_id, &m2),
        other => panic!("unexpected pending event: {other:?}"),
    }

    // Releasing a missing checkpoint MUST return SnapshotMissing (MDK contract).
    let missing_err = storage
        .release_group_state_checkpoint(&gid, "does-not-exist")
        .unwrap_err();
    assert!(
        matches!(missing_err, StorageError::SnapshotMissing(ref name) if name == "does-not-exist"),
        "expected SnapshotMissing, got {missing_err:?}"
    );
}

#[test]
fn phase0_pending_application_events_ordered_globally_across_groups() {
    use cgka_traits::engine::GroupEvent;
    use cgka_traits::message::{MessageRecord, MessageState};
    use cgka_traits::storage::MessageStorage;
    use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};

    let storage = MarmotEngineStorage::new_empty();
    let g1 = GroupId::new(vec![0x11; 32]);
    let g2 = GroupId::new(vec![0x22; 32]);
    storage
        .put_group_keeping_roster(&sample_group(g1.as_slice(), "G1"))
        .unwrap();
    storage
        .put_group_keeping_roster(&sample_group(g2.as_slice(), "G2"))
        .unwrap();

    // Use reverse-sorted IDs so tie-breaking cannot accidentally pass!
    let id_first = MessageId::new(vec![0xFF; 32]);
    let id_second = MessageId::new(vec![0xEE; 32]);
    let id_third = MessageId::new(vec![0xDD; 32]);

    let put = |gid: &GroupId, id: &MessageId| {
        storage
            .put_message(&MessageRecord {
                id: id.clone(),
                group_id: gid.clone(),
                epoch: EpochId(1),
                state: MessageState::Processed,
                payload: vec![0],
                deferred_peel: None,
            })
            .unwrap();
        storage
            .put_pending_application_event(&GroupEvent::MessageReceived {
                group_id: gid.clone(),
                message_id: id.clone(),
                epoch: EpochId(1),
                sender: MemberId::new(vec![0xAA; 32]),
                sender_leaf_index: Some(0),
                payload: b"p".to_vec(),
                authority: None,
                retention: Default::default(),
                encrypted_media_secret: None,
            })
            .unwrap();
    };

    put(&g1, &id_first);
    put(&g2, &id_second);
    put(&g1, &id_third);

    let ordered: Vec<MessageId> = storage
        .list_pending_application_events()
        .unwrap()
        .into_iter()
        .map(|ev| match ev {
            GroupEvent::MessageReceived { message_id, .. } => message_id,
            other => panic!("unexpected event: {other:?}"),
        })
        .collect();
    assert_eq!(ordered, vec![id_first, id_second, id_third]);
}

#[test]
fn phase0_native_store_drops_stale_export_seq_and_paginates_history() {
    use nostrblue_marmot::native_store::NativeMarmotStore;
    use nostrblue_protocol::marmot_types::{DecryptedMarmotMessage, KIND_INNER_CHAT_RUMOR};

    let mut store = NativeMarmotStore::open_in_memory(&"aa".repeat(32), [0x42; 32]).unwrap();
    let v1_b64 = BASE64_STD.encode(b"v1-stale-account-payload");
    let v2_b64 = BASE64_STD.encode(b"v2-newer-account-payload");

    // Commit seq=2 first, then stale seq=1 arrives out-of-order: seq=1 MUST be dropped!
    store
        .apply_partition_ops(
            &[StoragePartitionOp::PutAccount {
                bytes_b64: v2_b64.clone(),
                export_seq: 2,
            }],
            1_700_000_002,
        )
        .unwrap();
    store
        .apply_partition_ops(
            &[StoragePartitionOp::PutAccount {
                bytes_b64: v1_b64,
                export_seq: 1,
            }],
            1_700_000_003,
        )
        .unwrap();
    let loaded = store.load_all_partitions().unwrap();
    assert_eq!(
        loaded.account_b64.as_deref(),
        Some(v2_b64.as_str()),
        "stale export_seq=1 must not overwrite committed export_seq=2"
    );

    // Upsert 620 messages and verify recent window + backward pagination preserve all 620.
    let gid = "bb".repeat(32);
    let msgs: Vec<DecryptedMarmotMessage> = (1..=620u64)
        .map(|i| DecryptedMarmotMessage {
            event_id: format!("ev-{i:04}"),
            outer_event_id: format!("outer-{i:04}"),
            mls_group_id_hex: gid.clone(),
            nostr_group_id_hex: "cc".repeat(32),
            sender_pubkey_hex: "dd".repeat(32),
            kind: KIND_INNER_CHAT_RUMOR,
            tags: Vec::new(),
            content: format!("msg {i}"),
            created_at: 1_700_000_000 + i,
            epoch: 1,
            expires_at: None,
            retention_seconds: 0,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        })
        .collect();
    store.upsert_chat_messages(&msgs).unwrap();

    let recent = store.load_recent_chat_messages(500).unwrap();
    let (tail, has_older) = recent.get(&gid).expect("group recent window");
    assert_eq!(tail.len(), 500);
    assert!(has_older);
    assert_eq!(tail.first().unwrap().event_id, "ev-0121");
    assert_eq!(tail.last().unwrap().event_id, "ev-0620");

    let (page1, more1) = store
        .load_group_chat_messages_before(&gid, tail[0].created_at, &tail[0].event_id, 100)
        .unwrap();
    assert_eq!(page1.len(), 100);
    assert!(more1);
    assert_eq!(page1.first().unwrap().event_id, "ev-0021");
    assert_eq!(page1.last().unwrap().event_id, "ev-0120");

    let (page2, more2) = store
        .load_group_chat_messages_before(&gid, page1[0].created_at, &page1[0].event_id, 100)
        .unwrap();
    assert_eq!(page2.len(), 20);
    assert!(!more2);
    assert_eq!(page2.first().unwrap().event_id, "ev-0001");
    assert_eq!(page2.last().unwrap().event_id, "ev-0020");
}

#[test]
fn phase1_possibly_exposed_commit_refuses_rollback_and_confirms_via_fanout() {
    let alice_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let created = alice
        .create_group(
            "Exposure Guard".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 1,
        )
        .expect("create group");
    let gid = created.summary.mls_group_id_hex.clone();

    let staged = alice
        .stage_update_group_metadata(
            &gid,
            Some("Renamed Safely".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            T0 + 2,
        )
        .expect("stage metadata commit");
    let pending_ref = staged.pending_ref.expect("pending_ref");
    let commit_ev = staged.commit_event.expect("commit_event");

    // Simulate CompletionUnknown: record durable OutboundFanout possible exposure.
    alice
        .record_commit_unknown(
            &gid,
            pending_ref,
            &commit_ev,
            &["wss://relay.example".to_string()],
            T0 + 3,
        )
        .expect("record_commit_unknown succeeds");

    // Rollback MUST be refused once exposure is recorded.
    let rollback_err = alice
        .publish_failed(&gid, pending_ref)
        .expect_err("possibly-exposed commit must refuse publish_failed rollback");
    assert!(
        rollback_err.to_ascii_lowercase().contains("possibly-exposed"),
        "unexpected error: {rollback_err}"
    );

    // Late relay confirmation reconciles cleanly via confirm_published_fanout.
    let confirmed = alice
        .confirm_published(&gid, pending_ref)
        .expect("confirm_published reconciles exposed fanout");
    assert_eq!(confirmed.summary.name, "Renamed Safely");
    assert!(confirmed.summary.epoch > created.summary.epoch);
}

#[test]
fn phase1_commit_unbuffering_future_app_message_still_returns_groups_snapshot() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .expect("bob kp");
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();

    let created = alice
        .create_group(
            "Before Rename".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            vec![bob_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("alice creates group with bob");
    let gid = created.summary.mls_group_id_hex.clone();

    // Deliver founding Welcome to Bob so both are at epoch 0.
    let welcome = created.welcomes.first().expect("founding welcome").clone();
    let _ = deliver_welcome_to_session(&alice_keys, &bob_keys, &mut bob, welcome, T0 + 4);

    // Alice stages + confirms a rename commit (epoch 1), then sends an app message at epoch 1.
    let staged = alice
        .stage_update_group_metadata(
            &gid,
            Some("After Rename".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            T0 + 5,
        )
        .expect("stage rename");
    let rename_commit = staged.commit_event.expect("rename commit");
    let _ = alice
        .confirm_published(&gid, staged.pending_ref.expect("pending_ref"))
        .expect("confirm rename");

    let app_msg = alice
        .encrypt_group_app_event(
            &gid,
            KIND_INNER_CHAT_RUMOR,
            "hello at epoch 1".to_string(),
            Vec::new(),
            T0 + 6,
            None,
            None,
            None,
        )
        .expect("encrypt epoch 1 app message");
    let outer_app = app_msg.outer_event.expect("outer app event");

    // Out-of-order delivery: Bob receives epoch-1 app message FIRST (buffered),
    // then the epoch-1 rename commit. If MDK buffers the remote commit for its
    // convergence window, advance past cutoff and verify `epoch_or_state_changed`
    // + refreshed groups + unbuffered app message.
    let buffered = bob.process_group_event(&outer_app).expect("bob buffers future app");
    assert!(matches!(
        buffered.outcome,
        Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::PeelDeferred { .. })
    ));

    let proc_commit = bob
        .process_group_event(&rename_commit)
        .expect("bob ingests rename commit");
    if proc_commit.effects.epoch_or_state_changed {
        let refreshed_groups = proc_commit.groups.expect(
            "process_group_event MUST return groups snapshot even when app messages unbuffered",
        );
        let bob_group = refreshed_groups
            .iter()
            .find(|g| g.mls_group_id_hex == gid)
            .expect("bob group present");
        assert_eq!(bob_group.name, "After Rename");
        assert!(bob_group.epoch >= 1);
    } else {
        // Remote commit entered convergence cutoff; also verify a child commit
        // or convergence advance sets `epoch_or_state_changed` and unbuffers the app message.
        let (delay_ms, _) = bob
            .prepare_convergence_delay(&gid)
            .expect("prepare convergence delay");
        if let Some(ms) = delay_ms {
            std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        }
        // Ingesting a second epoch-1 app message after cutoff (or advancing convergence)
        // drains the epoch change AND unbuffers the queued app message.
        let conv = bob
            .advance_convergence(Some(&gid))
            .expect("bob advance convergence");
        assert!(
            conv.effects.epoch_or_state_changed,
            "applying epoch change must set epoch_or_state_changed"
        );
        assert!(
            conv.effects
                .messages
                .iter()
                .any(|m| m.content == "hello at epoch 1"),
            "buffered epoch-1 app message must drain once epoch 1 applies"
        );
        let bob_group = conv
            .groups
            .iter()
            .find(|g| g.mls_group_id_hex == gid)
            .expect("bob group present");
        assert_eq!(bob_group.name, "After Rename");
        assert!(bob_group.epoch >= 1);
    }
}

#[test]
fn phase2_pending_confirmation_state_machine_replay_guard_accept_and_decline() {
    use nostrblue_marmot::mdk_storage::partitions::{
        GroupConfirmationProjection, StoredGroupConfirmation,
    };

    // 1. Unit-test exact MDK `marmot-app` `apply_confirmation_state` transitions:
    let mut conf = StoredGroupConfirmation::default();
    assert!(!conf.apply_confirmation_state(GroupConfirmationProjection::Welcome {
        explicitly_confirmed: false,
        via_welcome_message_id_hex: "w1".to_string(),
        welcomer_account_id_hex: Some("alice".to_string()),
    }));
    assert!(conf.pending_confirmation);
    assert_eq!(conf.welcomer_account_id_hex.as_deref(), Some("alice"));

    // Accept clears pending_confirmation without unarchiving.
    assert!(!conf.apply_confirmation_state(GroupConfirmationProjection::Accepted));
    assert!(!conf.pending_confirmation);

    // Replay of SAME via_welcome_message_id_hex is short-circuited!
    assert!(!conf.apply_confirmation_state(GroupConfirmationProjection::Welcome {
        explicitly_confirmed: false,
        via_welcome_message_id_hex: "w1".to_string(),
        welcomer_account_id_hex: Some("alice".to_string()),
    }));
    assert!(!conf.pending_confirmation);

    // Genuine re-invite with DIFFERENT via_welcome_message_id_hex re-surfaces pending!
    assert!(!conf.apply_confirmation_state(GroupConfirmationProjection::Welcome {
        explicitly_confirmed: false,
        via_welcome_message_id_hex: "w2".to_string(),
        welcomer_account_id_hex: Some("carol".to_string()),
    }));
    assert!(conf.pending_confirmation);
    assert_eq!(conf.welcomer_account_id_hex.as_deref(), Some("carol"));

    // ReInitAutoAccepted clears pending_confirmation without unarchiving.
    assert!(!conf.apply_confirmation_state(GroupConfirmationProjection::ReInitAutoAccepted {
        via_welcome_message_id_hex: "w3".to_string(),
        welcomer_account_id_hex: None,
    }));
    assert!(!conf.pending_confirmation);
    assert_eq!(conf.welcomer_account_id_hex.as_deref(), Some("carol"));

    // Consented rejoin (`explicitly_confirmed: true`) with new welcome id returns `true` (unarchive!).
    assert!(conf.apply_confirmation_state(GroupConfirmationProjection::Welcome {
        explicitly_confirmed: true,
        via_welcome_message_id_hex: "w4".to_string(),
        welcomer_account_id_hex: Some("alice".to_string()),
    }));
    assert!(!conf.pending_confirmation);

    // 2. End-to-end session test: Alice creates group with Bob & Carol.
    //    - Founder Alice has `pending_confirmation == false`.
    //    - Unsolicited inline Welcome recipient Bob has `pending_confirmation == true` & `welcomer == Alice`.
    //    - Bob accepts -> `pending_confirmation == false`; subsequent decline MUST fail!
    //    - Carol declines while `pending_confirmation == true` -> stages Leave & clears `pending_confirmation`.
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let carol_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);
    let (mut carol, _) = init_ready_session(&carol_keys, T0);

    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .unwrap();
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();
    let (carol_kps, _) = carol
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .unwrap();
    let carol_kp_ev = carol_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&carol_keys)
        .unwrap();

    let created = alice
        .create_group(
            "Pending Parity".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            vec![bob_kp_ev, carol_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("alice creates group");
    assert!(
        !created.summary.pending_confirmation,
        "group founder must never be pending_confirmation"
    );
    let gid = created.summary.mls_group_id_hex.clone();
    let alice_hex = alice_keys.public_key().to_hex();
    let bob_hex = bob_keys.public_key().to_hex();
    let carol_hex = carol_keys.public_key().to_hex();

    let bob_welcome = created
        .welcomes
        .iter()
        .find(|w| w.recipient_pubkey_hex().eq_ignore_ascii_case(&bob_hex))
        .expect("bob welcome")
        .clone();
    let carol_welcome = created
        .welcomes
        .iter()
        .find(|w| w.recipient_pubkey_hex().eq_ignore_ascii_case(&carol_hex))
        .expect("carol welcome")
        .clone();

    let bob_ingest = deliver_welcome_to_session(&alice_keys, &bob_keys, &mut bob, bob_welcome, T0 + 3);
    let bob_joined = bob_ingest
        .auto_joined_group
        .expect("inline welcome joins at MLS layer");
    assert!(
        bob_joined.pending_confirmation,
        "unsolicited inline Welcome must project with pending_confirmation=true"
    );
    assert_eq!(
        bob_joined.welcomer_pubkey_hex.as_deref(),
        Some(alice_hex.as_str())
    );

    let accepted = bob
        .accept_pending_group_invitation(&gid, T0 + 4)
        .expect("bob accepts pending group invitation");
    assert!(!accepted.summary.pending_confirmation);

    // Guard: declining an already-accepted chat MUST be refused (never leave accepted chat!).
    assert!(
        bob.decline_pending_group_invitation(&gid, T0 + 5).is_err(),
        "declining an already-accepted group must fail"
    );

    // Carol receives unsolicited inline Welcome and declines -> stages MLS Leave & clears pending!
    let carol_ingest =
        deliver_welcome_to_session(&alice_keys, &carol_keys, &mut carol, carol_welcome, T0 + 3);
    assert!(
        carol_ingest
            .auto_joined_group
            .expect("carol joined at MLS layer")
            .pending_confirmation
    );
    let declined = carol
        .decline_pending_group_invitation(&gid, T0 + 6)
        .expect("carol declines pending invitation");
    assert!(
        declined.commit_event.is_some()
            || !declined.effects.auto_proposals.is_empty()
            || declined.queued_intent_id_hex.is_some(),
        "declining a pending group invitation should stage MLS Leave"
    );
    // W2-P1-11: Phase 1 keeps the invitation durably Declined (leave_pending=true,
    // projected as pending_confirmation=true — NEVER promoted to Accepted) until
    // relay Leave settles and `finalize_declined_group_invitation` runs.
    let carol_mid = carol
        .list_groups()
        .into_iter()
        .find(|g| g.mls_group_id_hex == gid)
        .expect("carol group record before finalize");
    assert!(
        carol_mid.pending_confirmation,
        "declining must NEVER clear pending_confirmation before Leave settles"
    );
    let _ = carol
        .finalize_declined_group_invitation(&gid, T0 + 7)
        .expect("carol finalizes declined invitation after Leave confirmed");
    let carol_after = carol
        .list_groups()
        .into_iter()
        .find(|g| g.mls_group_id_hex == gid)
        .expect("carol group record after finalize");
    assert!(!carol_after.pending_confirmation);
    assert!(
        carol_after.is_removed,
        "finalized declined invitation must project as removed/declined, never active Known chat"
    );
}

#[test]
fn phase3_sas_pairing_new_device_confirms_first_and_existing_confirms_second() {
    let account_keys = Keys::generate();
    let (mut existing_dev, _) = init_ready_session(&account_keys, T0);
    let (mut new_dev, _) = init_ready_session(&account_keys, T0);

    let (new_kps, _) = new_dev
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .expect("new_dev primary KP");
    let new_kp_ev = new_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();
    let new_kp_eid = new_kp_ev.id.to_hex();
    let new_kp_ref = new_kps[0].kp_ref_hex.clone();
    let new_dev_slot_hex = new_kps[0].slot_id.clone();

    // 1. New device sends Request (452) -> Existing answers (453) -> New reveals (454) -> Both compare SAS.
    let (_, req_k, req_c, _) = new_dev
        .pairing_start_new_device(&new_kp_eid, &new_kp_ref, T0 + 2)
        .expect("new_dev starts pairing");
    let _ = existing_dev
        .pairing_handle_message(req_k.unwrap(), &req_c.unwrap(), T0 + 2, T0 + 3)
        .expect("existing receives request");
    let (_, ans_k, ans_c, _) = existing_dev
        .pairing_answer_existing_device(&new_kp_eid, &new_kp_ref, Some(new_kp_ev.clone()), T0 + 4)
        .expect("existing answers");
    let (st_new_cmp, rev_k, rev_c, _) = new_dev
        .pairing_handle_message(ans_k.unwrap(), &ans_c.unwrap(), T0 + 4, T0 + 5)
        .expect("new receives answer");
    let (st_ex_cmp, _, _, _) = existing_dev
        .pairing_handle_message(rev_k.unwrap(), &rev_c.unwrap(), T0 + 5, T0 + 6)
        .expect("existing receives reveal");
    assert_eq!(
        st_new_cmp.unwrap().sas_emojis,
        st_ex_cmp.unwrap().sas_emojis,
        "both devices must derive identical 7-emoji SAS codes"
    );

    // 2. Reverse confirmation order: NEW device confirms FIRST -> enters waiting_for_peer_confirm.
    let (st_new_wait, new_c_early, _, _) = new_dev
        .pairing_confirm_sas(None, T0 + 7)
        .expect("new_dev confirms first");
    assert_eq!(st_new_wait.unwrap().phase, "waiting_for_peer_confirm");
    assert!(new_c_early.is_none());

    // 3. EXISTING device confirms SECOND -> sends Confirm(ExistingDevice).
    let (st_ex_wait, ex_c_k, ex_c_c, _) = existing_dev
        .pairing_confirm_sas(None, T0 + 8)
        .expect("existing confirms second");
    let dg_id = st_ex_wait
        .unwrap()
        .device_group_id_hex
        .expect("device_group_id_hex");

    // 4. NEW device receives Confirm(ExistingDevice) -> immediately transitions to Linked & emits Confirm(NewDevice)!
    let (st_new_linked, new_c_k, new_c_c, _) = new_dev
        .pairing_handle_message(ex_c_k.unwrap(), &ex_c_c.unwrap(), T0 + 8, T0 + 9)
        .expect("new receives existing confirm");
    assert_eq!(st_new_linked.unwrap().phase, "linked");

    // 5. EXISTING device receives Confirm(NewDevice) -> ready_to_link_group=true -> commits founding Device Group!
    let (st_ex_linked, _, _, _) = existing_dev
        .pairing_handle_message(new_c_k.unwrap(), &new_c_c.unwrap(), T0 + 9, T0 + 10)
        .expect("existing reaches linked");
    let st_ex_linked = st_ex_linked.expect("linked status");
    assert!(st_ex_linked.ready_to_link_group);

    let linked_res = existing_dev
        .pairing_link_device_commit(
            &dg_id,
            new_kp_ev,
            &new_dev_slot_hex,
            vec!["wss://relay.example".to_string()],
            T0 + 11,
        )
        .expect("founding device group commit succeeds");
    assert!(linked_res.is_founding);
    assert_eq!(linked_res.welcomes.len(), 1);

    // Linked device roster lists both primary and newly linked device cleanly.
    let devices = existing_dev
        .list_linked_devices()
        .expect("list_linked_devices");
    assert_eq!(devices.len(), 2);
    assert!(devices[0].is_self);
    assert!(!devices[1].is_self);
    assert_eq!(devices[1].slot_id_hex, new_dev_slot_hex);
}

#[test]
fn phase3_peer_pq_key_pinning_refuses_unconfirmed_conflict_and_allows_after_confirm() {
    use nostrblue_marmot::mdk_storage::partitions::StoredGroupLeafPqKey;

    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_PQ_0X0020), T0 + 1)
        .expect("bob PQ KP");
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();

    // Pre-pin a DIFFERENT ML-DSA-44 hash for Alice in Bob's storage before Alice invites Bob!
    let alice_hex = alice_keys.public_key().to_hex();
    let bob_hex = bob_keys.public_key().to_hex();
    let fake_prior_pin = [0x42u8; 32];
    bob.storage()
        .record_group_pq_keys(
            "00".repeat(32).as_str(),
            &[StoredGroupLeafPqKey {
                leaf_index: 0,
                account_id_hex: alice_hex.clone(),
                pq_key_hash: Some(fake_prior_pin),
                downgraded: false,
                incarnation_epoch: 0,
                held: true,
                signature_key_hash: [0x11u8; 32],
            }],
            true,
            T0 + 1,
        )
        .expect("seed prior pin for Alice");

    // Alice creates a 0x0020 PQ group with Bob -> Bob joins at MLS layer as pending_confirmation.
    let created = alice
        .create_group(
            "PQ Pinned Group".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            vec![bob_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("alice creates PQ group");
    assert!(created.summary.shows_post_quantum_badge());
    let gid = created.summary.mls_group_id_hex.clone();

    let bob_welcome = created
        .welcomes
        .iter()
        .find(|w| w.recipient_pubkey_hex().eq_ignore_ascii_case(&bob_hex))
        .expect("bob welcome")
        .clone();
    let bob_ingest = deliver_welcome_to_session(&alice_keys, &bob_keys, &mut bob, bob_welcome, T0 + 3);
    let bob_group = bob_ingest.auto_joined_group.expect("bob joined pending");
    assert!(bob_group.pending_confirmation);
    assert!(
        !bob_group.shows_post_quantum_badge(),
        "pending_confirmation group must NOT display verified PQ badge until accepted"
    );

    // Bob's PQ pinning scan detected Alice's real 0x8011 key differs from `fake_prior_pin`!
    let alerts = bob.list_peer_pq_key_alerts().expect("list PQ alerts");
    let alice_alert = alerts
        .iter()
        .find(|a| a.account_id_hex == alice_hex && a.group_id_hex.as_deref() == Some(gid.as_str()))
        .expect("conflict alert must be raised for Alice's changed 0x8011 key");
    let observed_hex = alice_alert.observed_pq_key_hash_hex.clone();

    // Accepting the pending invitation MUST be refused while conflict is unconfirmed!
    let refuse_err = bob
        .accept_pending_group_invitation(&gid, T0 + 4)
        .expect_err("must refuse accepting invitation with unconfirmed peer PQ key conflict");
    assert!(
        refuse_err.contains("0x8011"),
        "expected 0x8011 refusal message, got: {refuse_err}"
    );

    // After Bob explicitly confirms Alice's observed 0x8011 key, alerts clear and accept succeeds!
    bob.confirm_peer_pq_key(&alice_hex, observed_hex.as_deref(), T0 + 5)
        .expect("confirm peer PQ key");
    assert!(
        bob.list_peer_pq_key_alerts()
            .expect("alerts after confirm")
            .is_empty()
    );
    let accepted = bob
        .accept_pending_group_invitation(&gid, T0 + 6)
        .expect("accept succeeds after confirming peer PQ key");
    assert!(!accepted.summary.pending_confirmation);
    assert!(
        accepted.summary.shows_post_quantum_badge(),
        "active accepted 0x0020 group shows PQ badge"
    );

    // Verify accurate 0x0020 ciphersuite display name in diagnostics!
    let diag = bob.get_group_diagnostics(&gid).expect("diagnostics");
    assert!(
        diag.ciphersuite_name
            .contains("MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44"),
        "unexpected 0x0020 ciphersuite name: {}",
        diag.ciphersuite_name
    );
}

#[test]
fn phase3_maintenance_honors_policy_and_manual_replay_obligations() {
    use cgka_traits::maintenance::{
        MaintenanceObligation, MaintenancePhase, MaintenanceTrigger, PeriodicMaintenancePolicy,
    };
    use cgka_traits::storage::MaintenanceStorage;
    use cgka_traits::transport::Timestamp as MdkTimestamp;
    use cgka_traits::types::{GroupId, MessageId};

    let alice_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let created = alice
        .create_group(
            "Maintenance Policy Test".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("create solo group");
    let gid_hex = created.summary.mls_group_id_hex.clone();
    let gid = GroupId::new(hex::decode(&gid_hex).unwrap());

    // 1. Disable periodic maintenance policy -> even 40 days later, periodic rotation is NOT scheduled.
    alice
        .storage()
        .put_periodic_maintenance_policy(PeriodicMaintenancePolicy::Disabled)
        .expect("disable periodic policy");
    let plan_disabled = alice
        .run_maintenance_pass(T0 + 40 * 86_400)
        .expect("maintenance pass while disabled");
    assert!(
        !plan_disabled.due_self_update_groups.contains(&gid_hex),
        "PeriodicMaintenancePolicy::Disabled must not schedule periodic self-update"
    );

    // 2. Insert a mandatory `MaintenanceTrigger::Manual` obligation (e.g., checkpoint replay rotation).
    let ob_id = MessageId::new(vec![0x99; 32]);
    alice
        .storage()
        .put_maintenance_obligation(&MaintenanceObligation {
            id: ob_id.clone(),
            group_id: gid.clone(),
            trigger: MaintenanceTrigger::Manual,
            phase: MaintenancePhase::Quiet,
            created_at: MdkTimestamp(T0 + 100),
            operational_target_at: None,
            overdue: false,
            eose_deadline_at: None,
            grace_until: None,
            quiet_since: Some(MdkTimestamp(T0 + 100)),
            own_leaf_baseline_hash: None,
            sampled_jitter_ms: 0,
            not_before: Some(MdkTimestamp(T0 + 200)),
            attempt_count: 0,
            semantic_rearm_count: 0,
            last_failure_code: None,
        })
        .expect("put manual obligation");

    let plan_due = alice
        .run_maintenance_pass(T0 + 40 * 86_400 + 500)
        .expect("maintenance pass with manual obligation");
    assert!(
        plan_due.due_self_update_groups.contains(&gid_hex),
        "open Manual obligation (require_replay_rotation) must schedule self-update even when periodic is Disabled"
    );

    // 3. Marking group rotated completes the open obligation!
    alice
        .mark_group_maintenance_rotated(&gid_hex, T0 + 40 * 86_400 + 600)
        .expect("mark rotated");
    let ob_after = alice
        .storage()
        .maintenance_obligation(&ob_id)
        .expect("read obligation")
        .expect("obligation exists");
    assert_eq!(ob_after.phase, MaintenancePhase::Complete);
}

#[test]
fn wave3_p0_16_reload_partitions_monotonic_seq_and_native_store_batch_coalescing() {
    let alice_keys = Keys::generate();
    let pk_hex = alice_keys.public_key().to_hex();
    let (mut alice, init_ops) = init_ready_session(&alice_keys, T0);

    let mut db = NativeMarmotStore::open_in_memory(&pk_hex, [0x61u8; 32]).unwrap();
    db.apply_partition_ops(&init_ops, T0).unwrap();

    // Create a group so `export_seq` advances past 1.
    let created = alice
        .create_group(
            "Reload Seq Group".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 1,
        )
        .expect("create group");
    db.apply_partition_ops(&created.partition_ops, T0 + 1)
        .unwrap();
    let seq_before_reload = alice.storage().current_export_seq();
    assert!(seq_before_reload >= 1);

    // Reload partitions (simulating cross-tab reload) -> reloaded session's
    // `current_export_seq` MUST stay >= `seq_before_reload`, and any ops emitted
    // during/after reload MUST carry strictly higher `export_seq`.
    let loaded = db.load_all_partitions().unwrap();
    let reload_res = alice
        .reload_partitions(&loaded, T0 + 2)
        .expect("reload_partitions succeeds");
    assert!(reload_res.ready);
    assert!(
        alice.storage().current_export_seq() >= seq_before_reload,
        "reload_partitions must preserve monotonic export_seq floor"
    );
    for op in &reload_res.partition_ops {
        assert!(
            op.export_seq() > seq_before_reload,
            "reload init ops must carry export_seq > pre-reload sequence"
        );
    }

    // Subsequent mutation after reload must strictly advance `export_seq` and apply cleanly.
    let (_, kp_ops) = alice.generate_key_packages(None, T0 + 3).unwrap();
    let next_seq = kp_ops
        .iter()
        .map(StoragePartitionOp::export_seq)
        .max()
        .unwrap_or(0);
    assert!(
        next_seq > seq_before_reload,
        "post-reload ops ({next_seq}) must strictly exceed pre-reload seq ({seq_before_reload})"
    );
    db.apply_partition_ops(&kp_ops, T0 + 3).unwrap();

    // Verify `NativeMarmotStore::apply_partition_ops` coalesces duplicate
    // `partition_key` ops within a single batch (keeping highest `export_seq`
    // and resolving PUT vs DELETE conflicts cleanly).
    let gid_keep = "11".repeat(32);
    let gid_del = "22".repeat(32);
    let old_b64 = BASE64_STD.encode(b"stale-payload");
    let new_b64 = BASE64_STD.encode(b"fresh-payload");
    let batch = vec![
        // Higher-seq PUT arrives BEFORE lower-seq stale PUT in same batch -> higher-seq MUST win!
        StoragePartitionOp::PutGroup {
            group_id_hex: gid_keep.clone(),
            bytes_b64: new_b64.clone(),
            export_seq: 500,
        },
        StoragePartitionOp::PutGroup {
            group_id_hex: gid_keep.clone(),
            bytes_b64: old_b64.clone(),
            export_seq: 450,
        },
        // Higher-seq DELETE arrives BEFORE lower-seq PUT in same batch -> DELETE MUST win!
        StoragePartitionOp::DeleteGroup {
            group_id_hex: gid_del.clone(),
            export_seq: 600,
        },
        StoragePartitionOp::PutGroup {
            group_id_hex: gid_del.clone(),
            bytes_b64: old_b64,
            export_seq: 550,
        },
    ];
    db.apply_partition_ops(&batch, T0 + 4).unwrap();
    let reloaded_parts = db.load_all_partitions().unwrap();
    let keep_entry = reloaded_parts
        .groups
        .iter()
        .find(|(id, _)| id == &gid_keep)
        .expect("coalesced PutGroup must survive");
    assert_eq!(
        keep_entry.1, new_b64,
        "intra-batch coalescing must retain the highest export_seq payload"
    );
    assert!(
        !reloaded_parts.groups.iter().any(|(id, _)| id == &gid_del),
        "higher-seq DeleteGroup must beat lower-seq PutGroup in the same batch"
    );
}

#[test]
fn wave3_p1_32_sibling_welcome_projects_pending_wall_and_0x8011_pq_conflict() {
    use nostrblue_marmot::mdk_storage::partitions::StoredGroupLeafPqKey;

    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let account_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let bob_hex = bob_keys.public_key().to_hex();
    let (mut existing_dev, _) = init_ready_session(&account_keys, now);
    let (mut new_dev, _) = init_ready_session(&account_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // 1. Pair `existing_dev` and `new_dev` into their `0x800e` Device Group.
    let (new_kps, _) = new_dev.generate_key_packages(None, now).unwrap();
    let kp_staged = new_kps
        .iter()
        .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
        .expect("primary 0x0001 KP");
    let kp_event = kp_staged
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&account_keys)
        .unwrap();
    let kp_eid = kp_event.id.to_hex();
    let kp_ref = kp_staged.kp_ref_hex.clone();
    let new_dev_slot_hex = kp_staged.slot_id.clone();

    let (_, req_k, req_c, _) = new_dev
        .pairing_start_new_device(&kp_eid, &kp_ref, now)
        .unwrap();
    let _ = existing_dev
        .pairing_handle_message(req_k.unwrap(), &req_c.unwrap(), now, now + 1)
        .unwrap();
    let (_, ans_k, ans_c, _) = existing_dev
        .pairing_answer_existing_device(&kp_eid, &kp_ref, Some(kp_event.clone()), now + 2)
        .unwrap();
    let (_, rev_k, rev_c, _) = new_dev
        .pairing_handle_message(ans_k.unwrap(), &ans_c.unwrap(), now + 2, now + 3)
        .unwrap();
    let _ = existing_dev
        .pairing_handle_message(rev_k.unwrap(), &rev_c.unwrap(), now + 3, now + 4)
        .unwrap();
    let (st6, c1_k, c1_c, _) = existing_dev.pairing_confirm_sas(None, now + 5).unwrap();
    let device_gid = st6.unwrap().device_group_id_hex.expect("device_group_id");
    let _ = new_dev
        .pairing_handle_message(c1_k.unwrap(), &c1_c.unwrap(), now + 5, now + 6)
        .unwrap();
    let (_, c2_k, c2_c, _) = new_dev.pairing_confirm_sas(None, now + 7).unwrap();
    let _ = existing_dev
        .pairing_handle_message(c2_k.unwrap(), &c2_c.unwrap(), now + 7, now + 8)
        .unwrap();
    let link_res = existing_dev
        .pairing_link_device_commit(
            &device_gid,
            kp_event,
            &new_dev_slot_hex,
            vec!["wss://relay.example.com".into()],
            now + 9,
        )
        .unwrap();
    let _ = deliver_welcome_to_session(
        &account_keys,
        &account_keys,
        &mut new_dev,
        link_res.welcomes[0].clone(),
        now + 10,
    );
    let su = new_dev.stage_self_update(&device_gid, now + 11).unwrap();
    let su_ev = su.commit_event.expect("SelfUpdate commit");
    let _ = new_dev
        .confirm_published(&device_gid, su.pending_ref.unwrap())
        .unwrap();
    let _ = existing_dev.process_group_event(&su_ev).unwrap();
    if let (Some(ms), _) = existing_dev.prepare_convergence_delay(&device_gid).unwrap() {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = existing_dev.advance_convergence(Some(&device_gid)).unwrap();
    }

    // 2. Pre-pin a conflicting `0x8011` PQ key for Bob on `new_dev`!
    new_dev
        .storage()
        .record_group_pq_keys(
            &"99".repeat(32),
            &[StoredGroupLeafPqKey {
                leaf_index: 0,
                account_id_hex: bob_hex.clone(),
                pq_key_hash: Some([0x77u8; 32]),
                downgraded: false,
                incarnation_epoch: 0,
                held: true,
                signature_key_hash: [0x11u8; 32],
            }],
            true,
            now + 11,
        )
        .unwrap();

    // 3. `existing_dev` creates a 0x0020 PQ chat with Bob (so `existing_dev` is founder/accepted),
    //    hands off a private 0x0020 KP from `new_dev`, and sends `kind 461` SiblingWelcome to `new_dev`.
    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_PQ_0X0020), now + 12)
        .unwrap();
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();
    let chat = existing_dev
        .create_group(
            "PQ Sibling Chat".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            vec![bob_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            Vec::new(),
            now + 13,
        )
        .unwrap();
    let chat_gid = chat.summary.mls_group_id_hex.clone();

    let req_459 = existing_dev
        .device_group_request_private_key_packages(
            &device_gid,
            &new_dev_slot_hex,
            CIPHERSUITE_PQ_0X0020,
            2,
            now + 14,
        )
        .unwrap();
    let proc_459 = new_dev
        .process_group_event(&req_459.outer_event.unwrap())
        .unwrap();
    for (handoff_ev, _) in proc_459.effects.auto_app_messages {
        let _ = existing_dev.process_group_event(&handoff_ev).unwrap();
    }

    let add_own = existing_dev
        .device_group_add_own_devices_to_chat(&chat_gid, now + 15)
        .unwrap();
    let add_own_confirmed = existing_dev
        .confirm_published(&chat_gid, add_own.pending_ref.unwrap())
        .unwrap();
    assert!(!add_own_confirmed.effects.auto_app_messages.is_empty());

    // 4. `new_dev` ingests the `kind 461` SiblingWelcome:
    //    Full `project_group_events` MUST set `epoch_or_state_changed = true`,
    //    detect Bob's `0x8011` PQ key conflict, keep `pending_confirmation = true`,
    //    and refuse `accept_pending_group_invitation` until Bob's key is confirmed!
    let mut saw_epoch_change = false;
    let mut saw_pq_alert_change = false;
    for (sw_ev, _) in add_own_confirmed.effects.auto_app_messages {
        let proc_461 = new_dev.process_group_event(&sw_ev).unwrap();
        if proc_461.effects.epoch_or_state_changed {
            saw_epoch_change = true;
        }
        if proc_461.effects.peer_pq_key_alerts_changed {
            saw_pq_alert_change = true;
        }
    }
    assert!(
        saw_epoch_change,
        "kind 461 sibling Welcome join must set effects.epoch_or_state_changed"
    );
    assert!(
        saw_pq_alert_change,
        "kind 461 sibling Welcome join must scan 0x8011 PQ keys and raise conflict alert"
    );
    let sibling_summary = new_dev
        .group_summary(&chat_gid)
        .expect("new_dev joined chat via kind 461");
    assert!(
        sibling_summary.pending_confirmation,
        "0x8011 PQ conflict on sibling Welcome must keep pending_confirmation = true"
    );
    let refuse = new_dev
        .accept_pending_group_invitation(&chat_gid, now + 16)
        .expect_err("accepting sibling-joined group with unconfirmed 0x8011 conflict must fail");
    assert!(refuse.contains("0x8011"), "unexpected error: {refuse}");
}

#[test]
fn wave3_p1_33_pq_pinning_holes_1_and_3_and_available_until_expiry() {
    use nostrblue_marmot::mdk_storage::partitions::StoredGroupLeafPqKey;

    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let alice_hex = alice_keys.public_key().to_hex();
    let bob_hex = bob_keys.public_key().to_hex();
    let (mut alice, _) = init_ready_session(&alice_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // Mint two fresh 0x0020 PQ KeyPackages for Bob.
    let (bob_kps_a, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_PQ_0X0020), now + 1)
        .unwrap();
    let bob_kp_ev_a = bob_kps_a[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();

    // --- Hole 3: Outbound KeyPackage selection refuses conflicting pinned peer ---
    alice
        .storage()
        .record_group_pq_keys(
            &"88".repeat(32),
            &[StoredGroupLeafPqKey {
                leaf_index: 0,
                account_id_hex: bob_hex.clone(),
                pq_key_hash: Some([0x33u8; 32]),
                downgraded: false,
                incarnation_epoch: 0,
                held: true,
                signature_key_hash: [0x22u8; 32],
            }],
            true,
            now + 2,
        )
        .unwrap();

    let create_err = alice
        .create_group(
            "Blocked Create".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            vec![bob_kp_ev_a.clone()],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            Vec::new(),
            now + 3,
        )
        .expect_err("create_group must refuse peer KP with conflicting 0x8011 PQ pin");
    assert!(create_err.contains("0x8011"), "got: {create_err}");

    let ext_err = alice
        .prepare_create_group_external_tree(
            "Blocked Ext Create".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            vec![bob_kp_ev_a.clone()],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec!["https://blossom.example.com".into()],
            now + 4,
        )
        .expect_err("prepare_create_group_external_tree must refuse conflicting 0x8011 PQ pin");
    assert!(ext_err.contains("0x8011"), "got: {ext_err}");

    // Solo group + `stage_add_member` must ALSO refuse Bob's conflicting PQ KeyPackage.
    let solo = alice
        .create_group(
            "Solo PQ".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            Vec::new(),
            now + 5,
        )
        .expect("create solo PQ group");
    let add_err = alice
        .stage_add_member(
            &solo.summary.mls_group_id_hex,
            std::slice::from_ref(&bob_kp_ev_a),
            &[],
            &[],
            false,
            now + 6,
        )
        .expect_err("stage_add_member must refuse conflicting 0x8011 PQ pin");
    assert!(add_err.contains("0x8011"), "got: {add_err}");

    // Alice's conflict alert for Bob was recorded; confirming Bob's observed PQ key unblocks Alice!
    let alice_alerts = alice.list_peer_pq_key_alerts().unwrap();
    let bob_alert = alice_alerts
        .iter()
        .find(|a| a.account_id_hex == bob_hex)
        .expect("outbound KP conflict alert recorded for Bob");
    alice
        .confirm_peer_pq_key(&bob_hex, bob_alert.observed_pq_key_hash_hex.as_deref(), now + 7)
        .expect("confirm Bob PQ key on Alice");

    // --- Hole 1: Case 1 `accept_pending_welcome` (0xF2E1) keeps `pending_confirmation = true` on conflict ---
    bob.storage()
        .record_group_pq_keys(
            &"77".repeat(32),
            &[StoredGroupLeafPqKey {
                leaf_index: 0,
                account_id_hex: alice_hex.clone(),
                pq_key_hash: Some([0x55u8; 32]),
                downgraded: false,
                incarnation_epoch: 0,
                held: true,
                signature_key_hash: [0x44u8; 32],
            }],
            true,
            now + 8,
        )
        .unwrap();

    let (prepared_blob, _) = alice
        .prepare_create_group_external_tree(
            "0xF2E1 PQ Conflict".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            vec![bob_kp_ev_a],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec!["https://blossom.example.com".into()],
            now + 9,
        )
        .expect("prepare external-tree group after confirming Bob");
    let locator_url = format!("https://blossom.example.com/{}", prepared_blob.blob_sha256_hex);
    let ext_created = alice
        .commit_create_group_external_tree(
            &prepared_blob.blob_sha256_hex,
            vec![locator_url],
            now + 10,
        )
        .expect("commit external-tree group");

    let wrap = match &ext_created.welcomes[0] {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event.clone(),
        other => panic!("expected PreWrapped 0xF2E1 Welcome, got {other:?}"),
    };
    let (seal_json, rumor_json) = unwrap_nip59_with_raw(&bob_keys, &wrap);
    let ingest = bob
        .ingest_inbox_gift_wrap(&wrap.as_json(), &seal_json, &rumor_json, now + 11)
        .expect("bob ingests 0xF2E1 Welcome");
    assert_eq!(ingest.outcome, "needs_ratchet_tree_fetch");
    let wid = bob.list_pending_welcomes()[0].welcome_id_hex.clone();

    let accepted = bob
        .accept_pending_welcome(&wid, Some(prepared_blob.ciphertext_b64.clone()), None)
        .expect("accept_pending_welcome joins at MLS layer");
    assert!(
        accepted.summary.pending_confirmation,
        "Hole 1: 0xF2E1 Welcome with 0x8011 PQ conflict MUST keep pending_confirmation = true"
    );
    assert!(
        accepted.effects.peer_pq_key_alerts_changed,
        "Hole 1: conflict alert must be surfaced in effects"
    );
    assert!(
        bob.accept_pending_group_invitation(&accepted.summary.mls_group_id_hex, now + 12)
            .is_err(),
        "accepting group with unconfirmed 0x8011 conflict must still be refused"
    );

    // --- `available_until` expiry enforcement ---
    let (bob_kps_b, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_PQ_0X0020), now + 13)
        .unwrap();
    let bob_kp_ev_b = bob_kps_b[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();
    let (exp_blob, _) = alice
        .prepare_create_group_external_tree(
            "Expired 0xF2E1".into(),
            String::new(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            vec![bob_kp_ev_b],
            Vec::new(),
            Some(CIPHERSUITE_PQ_0X0020),
            None,
            vec!["https://blossom.example.com".into()],
            now + 14,
        )
        .expect("prepare second external-tree group");
    let exp_loc = format!("https://blossom.example.com/{}", exp_blob.blob_sha256_hex);
    let exp_created = alice
        .commit_create_group_external_tree(&exp_blob.blob_sha256_hex, vec![exp_loc], now + 15)
        .expect("commit second external-tree group");
    let exp_wrap = match &exp_created.welcomes[0] {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event.clone(),
        other => panic!("expected PreWrapped 0xF2E1 Welcome, got {other:?}"),
    };
    let (exp_seal, exp_rumor) = unwrap_nip59_with_raw(&bob_keys, &exp_wrap);
    let _ = bob
        .ingest_inbox_gift_wrap(&exp_wrap.as_json(), &exp_seal, &exp_rumor, now + 16)
        .expect("bob ingests second 0xF2E1 Welcome");
    let exp_wid = bob.list_pending_welcomes()[0].welcome_id_hex.clone();

    // Advance clock well past MDK's `available_until + 300s` skew window.
    let _ = bob
        .run_maintenance_pass(now + 100 * 86_400)
        .expect("advance clock via maintenance");
    assert!(
        bob.list_pending_welcomes().is_empty(),
        "expired 0xF2E1 Welcome must be filtered out of list_pending_welcomes"
    );
    let exp_err = bob
        .accept_pending_welcome(&exp_wid, Some(exp_blob.ciphertext_b64), None)
        .expect_err("accepting expired 0xF2E1 Welcome must fail");
    assert!(
        exp_err.to_ascii_lowercase().contains("expired"),
        "expected expired error, got: {exp_err}"
    );
}

#[test]
fn wave3_p1_33_and_p2_39_reinit_phase2_external_tree_and_confirmation_parity() {
    let now = cgka_traits::WallClock::now(&cgka_engine::engine::SystemWallClock).0;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, now);
    let (mut bob, _) = init_ready_session(&bob_keys, now);

    // 1. Create classical 0x0001 group between Alice and Bob, and accept on Bob.
    let (bob_kps, _) = bob.generate_key_packages(None, now).unwrap();
    let bob_kp_events: Vec<Event> = bob_kps
        .into_iter()
        .map(|s| s.into_event_builder().unwrap().finalize(&bob_keys).unwrap())
        .collect();
    let created = alice
        .create_group(
            "ReInit External Tree".into(),
            "Phase 2 external tree test".into(),
            vec!["wss://relay.example.com".into()],
            Vec::new(),
            bob_kp_events,
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            vec!["https://blossom.example.com".into()],
            now + 1,
        )
        .expect("create 0x0001 group");
    let old_gid = created.summary.mls_group_id_hex.clone();

    let _ = deliver_welcome_to_session(
        &alice_keys,
        &bob_keys,
        &mut bob,
        created.welcomes[0].clone(),
        now + 2,
    );
    let _ = bob
        .accept_pending_group_invitation(&old_gid, now + 2)
        .expect("bob accepts classical group");

    // 2. Request & exchange 462/463 offers, then commit + settle Phase 1 ReInit.
    let req_462 = alice
        .request_reinit_key_packages(&old_gid, CIPHERSUITE_PQ_0X0020, now + 3)
        .unwrap();
    let proc_bob_462 = bob
        .process_group_event(&req_462.outer_event.unwrap())
        .unwrap();
    let (offer_463, _) = proc_bob_462.effects.auto_app_messages[0].clone();
    let _ = alice.process_group_event(&offer_463).unwrap();

    let staged_reinit = alice
        .stage_reinit_commit(&old_gid, CIPHERSUITE_PQ_0X0020, now + 4)
        .unwrap();
    let reinit_commit_ev = staged_reinit.commit_event.unwrap();
    let _ = alice
        .confirm_published(&old_gid, staged_reinit.pending_ref.unwrap())
        .unwrap();
    if let (Some(ms), _) = alice.prepare_convergence_delay(&old_gid).unwrap() {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = alice.advance_convergence(Some(&old_gid)).unwrap();
    }
    let _ = bob.process_group_event(&reinit_commit_ev).unwrap();
    if let (Some(ms), _) = bob.prepare_convergence_delay(&old_gid).unwrap() {
        std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        let _ = bob.advance_convergence(Some(&old_gid)).unwrap();
    }

    // 3. Test `measure_reinit_phase2_needs_external_tree`, `prepare_reinit_phase2_external_tree`,
    //    `abort_reinit_phase2_external_tree`, then re-prepare & `commit_reinit_phase2_external_tree`!
    let _ = alice
        .measure_reinit_phase2_needs_external_tree(&old_gid, 64 * 1024)
        .expect("measure_reinit_phase2_needs_external_tree");
    let (aborted_blob, _) = alice
        .prepare_reinit_phase2_external_tree(
            &old_gid,
            vec!["https://blossom.example.com".into()],
            now + 5,
        )
        .expect("prepare_reinit_phase2_external_tree (abort test)");
    assert!(
        alice.has_blocking_staged_state(),
        "prepared_reinit_phase2 must block cross-tab reload"
    );
    let _ = alice
        .abort_reinit_phase2_external_tree(&aborted_blob.blob_sha256_hex, "upload_failed")
        .expect("abort_reinit_phase2_external_tree");
    assert!(
        !alice.has_blocking_staged_state(),
        "aborting prepared ReInit Phase 2 must clear blocking staged state"
    );

    let (reinit_blob, _) = alice
        .prepare_reinit_phase2_external_tree(
            &old_gid,
            vec!["https://blossom.example.com".into()],
            now + 6,
        )
        .expect("re-prepare ReInit Phase 2 external tree");
    let reinit_loc = format!("https://blossom.example.com/{}", reinit_blob.blob_sha256_hex);
    let phase2 = alice
        .commit_reinit_phase2_external_tree(
            &reinit_blob.blob_sha256_hex,
            vec![reinit_loc],
            now + 7,
        )
        .expect("commit_reinit_phase2_external_tree");
    assert_eq!(phase2.new_group.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(phase2.new_group.is_post_quantum);
    assert!(
        !phase2.new_group.pending_confirmation,
        "P2-39: ReInit Phase 2 creator must project synthesized GroupCreated confirmation"
    );
    assert!(
        phase2.effects.epoch_or_state_changed,
        "P2-39: ReInit Phase 2 must drain effects and flag epoch_or_state_changed before returning summary"
    );
    assert_eq!(phase2.welcomes.len(), 1);

    // 4. Bob ingests the 0xF2E1 ReInit Welcome and joins G_new using `reinit_blob`!
    let wrap = match &phase2.welcomes[0] {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => gift_wrap_event.clone(),
        other => panic!("expected PreWrapped 0xF2E1 ReInit Welcome, got {other:?}"),
    };
    let (seal_json, rumor_json) = unwrap_nip59_with_raw(&bob_keys, &wrap);
    let bob_ingest = bob
        .ingest_inbox_gift_wrap(&wrap.as_json(), &seal_json, &rumor_json, now + 8)
        .expect("bob ingests 0xF2E1 ReInit Welcome");
    assert_eq!(bob_ingest.outcome, "needs_ratchet_tree_fetch");
    let wid = bob.list_pending_welcomes()[0].welcome_id_hex.clone();
    let bob_joined = bob
        .accept_pending_welcome(&wid, Some(reinit_blob.ciphertext_b64), None)
        .expect("bob joins ReInit G_new via 0xF2E1");
    assert_eq!(
        bob_joined.summary.mls_group_id_hex,
        phase2.new_group.mls_group_id_hex
    );
    assert!(
        !bob_joined.summary.pending_confirmation,
        "accepted predecessor + explicit accept with no PQ conflict must clear pending_confirmation"
    );
}

#[test]
fn p0_27_pending_confirmation_emits_zero_maintenance_and_refuses_mutators() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);

    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .unwrap();
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();

    let created = alice
        .create_group(
            "Zero-Fetch Privacy Wall".to_string(),
            String::new(),
            vec!["wss://attacker-relay.example".to_string()],
            Vec::new(),
            vec![bob_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("alice creates group");
    let gid = created.summary.mls_group_id_hex.clone();
    let bob_welcome = created.welcomes[0].clone();
    let bob_ingest = deliver_welcome_to_session(&alice_keys, &bob_keys, &mut bob, bob_welcome, T0 + 3);
    assert!(
        bob_ingest
            .auto_joined_group
            .as_ref()
            .is_some_and(|g| g.pending_confirmation),
        "unsolicited inline Welcome must enter pending_confirmation=true"
    );

    // Advance clock well past Post-Join quiet window + jitter AND 30d periodic window.
    let plan_early = bob
        .run_maintenance_pass(T0 + 3_600)
        .expect("maintenance pass +1h");
    assert!(
        plan_early.due_self_update_groups.is_empty(),
        "P0-27: pending_confirmation group must emit ZERO scheduled SelfUpdate rotations"
    );
    let plan_late = bob
        .run_maintenance_pass(T0 + 40 * 86_400)
        .expect("maintenance pass +40d");
    assert!(
        plan_late.due_self_update_groups.is_empty(),
        "P0-27: pending_confirmation group must NEVER schedule periodic rotation while unaccepted"
    );

    // Every outbound group mutator & MIP-05 push gossip must refuse while pending.
    assert!(bob.stage_self_update(&gid, T0 + 40 * 86_400 + 1).is_err());
    assert!(bob.get_epoch_pin(&gid).is_err());
    assert!(
        bob.encrypt_group_app_event(
            &gid,
            KIND_INNER_CHAT_RUMOR,
            "should fail".to_string(),
            Vec::new(),
            T0 + 40 * 86_400 + 2,
            None,
            None,
            None,
        )
        .is_err()
    );
    assert!(
        bob.stage_update_group_metadata(
            &gid,
            Some("renamed".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            T0 + 40 * 86_400 + 3,
        )
        .is_err()
    );
    assert!(
        !bob.can_gossip_push_tokens_for_group(&gid)
            .expect("push policy check"),
        "P0-27: MIP-05 push token gossip must stay disabled while pending_confirmation=true"
    );

    // Once accepted at T_accept, enrollment starts fresh from T_accept (no instant trigger
    // during the Post-Join grace window, then becomes due after grace window elapses).
    let t_accept = T0 + 40 * 86_400 + 100;
    let accepted = bob
        .accept_pending_group_invitation(&gid, t_accept)
        .expect("bob accepts invitation");
    assert!(!accepted.summary.pending_confirmation);
    let plan_immediate = bob
        .run_maintenance_pass(t_accept + 10)
        .expect("maintenance immediately after accept");
    assert!(
        plan_immediate.due_self_update_groups.is_empty(),
        "Post-Join grace window must start at acceptance time, not Welcome receipt time"
    );
    let plan_after_grace = bob
        .run_maintenance_pass(t_accept + 3_600)
        .expect("maintenance after post-join grace");
    assert!(
        plan_after_grace.due_self_update_groups.contains(&gid),
        "accepted group should schedule Post-Join rotation once grace window elapses"
    );
}

#[test]
fn w2_p1_11_admin_step_down_confirmation_and_zero_contact_local_decline() {
    use nostrblue_protocol::marmot_types::MarmotDeclinePendingResult;

    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let carol_keys = Keys::generate();
    let (mut alice, _) = init_ready_session(&alice_keys, T0);
    let (mut bob, _) = init_ready_session(&bob_keys, T0);
    let (mut carol, _) = init_ready_session(&carol_keys, T0);

    let (bob_kps, _) = bob
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .unwrap();
    let bob_kp_ev = bob_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&bob_keys)
        .unwrap();
    let (carol_kps, _) = carol
        .generate_key_packages(Some(CIPHERSUITE_CLASSICAL_0X0001), T0 + 1)
        .unwrap();
    let carol_kp_ev = carol_kps[0]
        .clone()
        .into_event_builder()
        .unwrap()
        .finalize(&carol_keys)
        .unwrap();

    // Alice invites Bob as a co-admin (`extra_admins = [bob]`) and Carol as a regular member.
    let bob_hex = bob_keys.public_key().to_hex();
    let carol_hex = carol_keys.public_key().to_hex();
    let created = alice
        .create_group(
            "Admin Decline Test".to_string(),
            String::new(),
            vec!["wss://relay.example".to_string()],
            vec![bob_hex.clone()],
            vec![bob_kp_ev, carol_kp_ev],
            Vec::new(),
            Some(CIPHERSUITE_CLASSICAL_0X0001),
            None,
            Vec::new(),
            T0 + 2,
        )
        .expect("alice creates group with bob co-admin");
    let gid = created.summary.mls_group_id_hex.clone();

    let bob_welcome = created
        .welcomes
        .iter()
        .find(|w| w.recipient_pubkey_hex().eq_ignore_ascii_case(&bob_hex))
        .unwrap()
        .clone();
    let carol_welcome = created
        .welcomes
        .iter()
        .find(|w| w.recipient_pubkey_hex().eq_ignore_ascii_case(&carol_hex))
        .unwrap()
        .clone();

    let _ = deliver_welcome_to_session(&alice_keys, &bob_keys, &mut bob, bob_welcome, T0 + 3);
    let _ = deliver_welcome_to_session(&alice_keys, &carol_keys, &mut carol, carol_welcome, T0 + 3);

    // 1. Bob (live co-admin alongside Alice) must receive `AdminStepDownRequired`
    //    unless `confirm_admin_step_down == true`.
    let first_attempt = bob
        .stage_decline_pending_group_invitation(&gid, false, T0 + 4)
        .expect("first decline attempt");
    match first_attempt {
        MarmotDeclinePendingResult::AdminStepDownRequired {
            active_admin_count, ..
        } => {
            assert_eq!(active_admin_count, 2);
        }
        other => panic!("expected AdminStepDownRequired, got {other:?}"),
    }

    // Confirming admin step-down stages Leave and keeps durable Declined state.
    let confirmed_attempt = bob
        .stage_decline_pending_group_invitation(&gid, true, T0 + 5)
        .expect("confirmed admin step-down decline");
    assert!(matches!(
        confirmed_attempt,
        MarmotDeclinePendingResult::StagedLeave { .. }
    ));

    // 2. Carol uses zero-contact local "Ignore & Forget" without touching relays.
    let local_res = carol
        .decline_pending_group_invitation_local(&gid, T0 + 6)
        .expect("carol zero-contact local decline");
    assert!(
        local_res
            .groups
            .as_ref()
            .is_some_and(|gs| gs.iter().all(|g| g.mls_group_id_hex != gid)),
        "zero-contact local decline must forget group locally via Engine::forget_group_local"
    );
}

#[test]
fn w2_p1_15_worker_dispatch_validates_mip05_xwing_and_reinit_external_tree() {
    use nostrblue_marmot::worker_dispatch::dispatch_worker_request;
    use nostrblue_protocol::marmot_types::{MarmotWorkerRequest, MarmotWorkerResponse};

    let server_pk = Keys::generate().public_key().to_hex();
    let mut slot: Option<MdkAccountSession> = None;

    // 1. Malformed ML-KEM-768 coefficients (`0xFF` >= 3329) MUST fail trial X-Wing seal via RPC.
    let bad_kem_hex = "ff".repeat(1_216);
    let bad_res = dispatch_worker_request(
        &mut slot,
        MarmotWorkerRequest::ValidateMip05ServerConfig {
            server_pubkey_hex: server_pk.clone(),
            server_kem_pk_hex: bad_kem_hex,
            server_key_id_hex: String::new(),
            relay_hint: Some("wss://push.example.org".to_string()),
        },
    );
    assert!(
        bad_res.is_err(),
        "malformed ML-KEM-768 key must be rejected fail-closed by ValidateMip05ServerConfig"
    );

    // 2. Valid X-Wing KEM key passes trial HPKE seal (`enc.len() == 1120`) and derives key ID.
    let (_sk, valid_pk) = nostrblue_marmot::push_v2::generate_xwing_server_keypair()
        .expect("generate X-Wing server keypair");
    let ok_res = dispatch_worker_request(
        &mut slot,
        MarmotWorkerRequest::ValidateMip05ServerConfig {
            server_pubkey_hex: server_pk.clone(),
            server_kem_pk_hex: hex::encode(&valid_pk),
            server_key_id_hex: String::new(),
            relay_hint: Some("wss://push.example.org".to_string()),
        },
    )
    .expect("valid X-Wing config must validate");
    match ok_res {
        MarmotWorkerResponse::Mip05ServerConfigValidated {
            server_pubkey_hex,
            server_key_id_hex,
            relay_hint,
        } => {
            assert_eq!(server_pubkey_hex, server_pk);
            assert_eq!(server_key_id_hex.len(), 16);
            assert_eq!(relay_hint.as_deref(), Some("wss://push.example.org"));
        }
        other => panic!("unexpected response: {other:?}"),
    }
}
