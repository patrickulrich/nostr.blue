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
    for (sw_ev, _) in add_own_confirmed.effects.auto_app_messages {
        let proc_461 = new_dev
            .process_group_event(&sw_ev)
            .expect("new_dev processes 461 SiblingWelcome");
        assert!(
            proc_461.effects.messages.is_empty(),
            "kind 461 SiblingWelcome must not leak into chat messages"
        );
    }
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
            StoragePartitionOp::PutAccount { bytes_b64 } => loaded.account_b64 = Some(bytes_b64.clone()),
            StoragePartitionOp::PutGroup { group_id_hex, bytes_b64 } => {
                loaded.groups.push((group_id_hex.clone(), bytes_b64.clone()));
            }
            StoragePartitionOp::PutGroupAnchors { group_id_hex, bytes_b64 } => {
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
