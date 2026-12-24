use super::groups::extract_basic_credential_identity;
use super::*;
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag, UnsignedEvent};
use nostr::key::Keys;
use openmls_traits::OpenMlsProvider;
use std::collections::BTreeSet;
use tls_codec::Serialize as TlsSerializeTrait;

fn sign_builder(builder: EventBuilder, keys: &Keys) -> Event {
    builder.finalize(keys).expect("sign event")
}

fn sign_unsigned(unsigned: UnsignedEvent, keys: &Keys) -> Event {
    use nostr::event::SignEvent;
    keys.sign_event(unsigned).expect("sign unsigned event")
}

fn init_signed_engine(keys: &Keys, now: u64) -> MarmotEngine {
    let mut engine = MarmotEngine::new(keys.public_key().to_hex()).unwrap();
    let req = engine.account_identity_proof_request(now).unwrap();
    let signed = sign_unsigned(req, keys);
    engine.set_signed_account_identity_proof(&signed).unwrap();
    engine
}

#[test]
fn quic_varint_and_app_component_codecs_roundtrip() {
    for v in [0u64, 1, 63, 64, 16_383, 16_384, 1_073_741_823, 1_073_741_824] {
        let mut buf = Vec::new();
        encode_quic_varint(v, &mut buf).unwrap();
        let (dec, used) = decode_quic_varint(&buf).unwrap();
        assert_eq!(dec, v);
        assert_eq!(used, buf.len());
    }
    // Non-canonical 2-byte encoding of 5 must be rejected
    assert!(decode_quic_varint(&[0x40, 0x05]).is_err());

    let ids: BTreeSet<u16> = [0x8001, 0x8003, 0x8004, 0x8009].into_iter().collect();
    let comp_bytes = encode_components_list(&ids);
    assert_eq!(decode_components_list(&comp_bytes).unwrap(), ids);

    let prof = encode_group_profile_v1("MLS Squad", "Private room").unwrap();
    assert_eq!(
        decode_group_profile_v1(&prof).unwrap(),
        ("MLS Squad".to_string(), "Private room".to_string())
    );

    let a = Keys::generate().public_key().to_bytes();
    let b = Keys::generate().public_key().to_bytes();
    let admins = encode_admin_policy_v1(&[b, a, a]).unwrap();
    let dec_admins = decode_admin_policy_v1(&admins).unwrap();
    assert_eq!(dec_admins.len(), 2);
    assert!(dec_admins[0] < dec_admins[1]);

    let gid = [0x42u8; 32];
    let routing = encode_nostr_routing_v1(
        gid,
        &[
            "wss://relay.b.example".to_string(),
            "wss://relay.a.example".to_string(),
            "wss://relay.a.example".to_string(),
        ],
    )
    .unwrap();
    let (dec_gid, dec_relays) = decode_nostr_routing_v1(&routing).unwrap();
    assert_eq!(dec_gid, gid);
    assert_eq!(
        dec_relays,
        vec!["wss://relay.a.example", "wss://relay.b.example"]
    );

    assert_eq!(
        decode_group_lifecycle_v1(&encode_group_lifecycle_v1(GroupLifecycle::Active)).unwrap(),
        GroupLifecycle::Active
    );
    assert_eq!(
        decode_group_lifecycle_v1(&encode_group_lifecycle_v1(GroupLifecycle::Disbanded))
            .unwrap(),
        GroupLifecycle::Disbanded
    );
}

#[test]
fn account_identity_proof_v2_is_104_bytes_and_rejects_forgery() {
    let alice = Keys::generate();
    let mallory = Keys::generate();
    let leaf_sig_pk = vec![0x77u8; 32];
    let now = 1_770_000_000;

    let req = build_account_identity_proof_event(alice.public_key(), &leaf_sig_pk, now).unwrap();
    assert_eq!(req.kind.as_u16(), KIND_ACCOUNT_IDENTITY_PROOF);
    assert_eq!(req.content, ACCOUNT_IDENTITY_PROOF_CONTENT);
    let signed = sign_unsigned(req, &alice);
    let proof = encode_account_identity_proof_v2(&signed, &leaf_sig_pk).unwrap();
    assert_eq!(proof.len(), 104);

    let verified_ts =
        verify_account_identity_proof_v2(&proof, &alice.public_key().to_bytes(), &leaf_sig_pk)
            .unwrap();
    assert_eq!(verified_ts, now);

    // Wrong account pubkey or wrong leaf key must fail
    assert!(verify_account_identity_proof_v2(
        &proof,
        &mallory.public_key().to_bytes(),
        &leaf_sig_pk
    )
    .is_err());
    assert!(verify_account_identity_proof_v2(
        &proof,
        &alice.public_key().to_bytes(),
        &[0x88u8; 32]
    )
    .is_err());
}

#[test]
fn marmot_group_data_legacy_tls_roundtrip() {
    let alice = Keys::generate().public_key().to_hex();
    let data = MarmotGroupData {
        version: 1,
        nostr_group_id: [0xAB; 32],
        name: "Core Devs".to_string(),
        description: "Encrypted MLS room".to_string(),
        admin_pubkeys: vec![alice],
        relays: vec!["wss://relay.damus.io".to_string()],
        lifecycle: GroupLifecycle::Active,
        encrypted_media_v2: false,
    };
    let encoded = data.encode_tls().expect("encode tls");
    let decoded = MarmotGroupData::decode_tls(&encoded).expect("decode tls");
    assert_eq!(decoded, data);
}

#[test]
fn full_current_profile_lifecycle_roundtrip() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let charlie_keys = Keys::generate();
    let now = 1_770_000_000;

    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);
    let mut charlie = init_signed_engine(&charlie_keys, now);

    // 1. Bob & Charlie publish current-profile kind-30443 KeyPackages
    let (bob_kp_builder, _kp_ref) = bob.create_key_package_event("slot-bob", now).unwrap();
    let bob_kp_event = sign_builder(bob_kp_builder, &bob_keys);
    assert_eq!(bob_kp_event.kind.as_u16(), KIND_KEY_PACKAGE);
    // Verify exact current-profile tag shape (no `encoding`, no `relays`, has `mls_proposals` + `app_components`)
    assert!(!bob_kp_event
        .tags
        .iter()
        .any(|t| matches!(t.as_slice().first().map(String::as_str), Some("encoding" | "relays"))));
    assert!(bob_kp_event
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("mls_proposals")));
    assert!(bob_kp_event
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("app_components")));

    let (charlie_kp_builder, _) = charlie
        .create_key_package_event("slot-charlie", now)
        .unwrap();
    let charlie_kp_event = sign_builder(charlie_kp_builder, &charlie_keys);

    // 2. Alice creates a current-profile group (AppDataDictionary 0x0006)
    let group = alice
        .create_group(
            "Marmot Squad".to_string(),
            "Forward-secret chat".to_string(),
            vec!["wss://relay.example".to_string()],
            vec![],
        )
        .unwrap();
    assert_eq!(group.epoch, 0);
    assert!(group.encrypted_media_v2);
    assert_eq!(group.lifecycle, GroupLifecycle::Active);
    assert_eq!(group.members, vec![alice_keys.public_key().to_hex()]);

    // 3. Publish-before-apply abort check: stage an add, abort it, verify epoch stays 0!
    let _aborted = alice
        .stage_add_member(&group.mls_group_id_hex, &bob_kp_event, now + 1)
        .unwrap();
    alice.abort_pending_commit(&group.mls_group_id_hex).unwrap();
    assert_eq!(alice.group_summary(&group.mls_group_id_hex).unwrap().epoch, 0);

    // 4. Stage & commit adding Bob -> strict Welcome (`e` ONLY, never both `e` & `i`)
    let bundle = alice
        .stage_add_member(&group.mls_group_id_hex, &bob_kp_event, now + 2)
        .unwrap();
    assert!(validate_kind_444_welcome_tags(&bundle.welcome_rumor_444).is_ok());
    assert!(!bundle
        .welcome_rumor_444
        .tags
        .iter()
        .any(|t| matches!(t.as_slice().first().map(String::as_str), Some("i" | "encoding"))));
    let updated = alice.commit_pending(&group.mls_group_id_hex).unwrap();
    assert_eq!(updated.epoch, 1);

    // 5. Bob joins from Welcome
    let bob_group = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();
    assert_eq!(bob_group.mls_group_id_hex, group.mls_group_id_hex);
    assert_eq!(bob_group.nostr_group_id_hex, group.nostr_group_id_hex);
    assert_eq!(bob_group.name, "Marmot Squad");
    assert_eq!(bob_group.epoch, 1);
    assert_eq!(bob_group.members.len(), 2);

    // 6. Alice sends a kind-9 message in epoch 1 (delayed), then rotates to epoch 2!
    let (delayed_ep1_msg, local_msg1) = alice
        .encrypt_group_message(&group.mls_group_id_hex, "Delayed epoch-1 msg", now + 3)
        .unwrap();
    assert_eq!(delayed_ep1_msg.created_at.as_secs(), now + 3);
    assert_eq!(local_msg1.kind, KIND_INNER_CHAT_RUMOR);

    // Rotate to epoch 2 and apply on Bob FIRST
    let (rot_commit, new_ep) = alice
        .stage_self_update(&group.mls_group_id_hex, now + 4)
        .unwrap();
    assert_eq!(new_ep, 2);
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    match bob.process_group_event(&rot_commit).unwrap() {
        MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 2),
        other => panic!("expected EpochAdvanced, got {other:?}"),
    }

    // Bob STILL decrypts the delayed epoch-1 message thanks to max_past_epochs + retained exporter keys!
    match bob.process_group_event(&delayed_ep1_msg).unwrap() {
        MarmotProcessedEvent::ApplicationMessage(dec) => {
            assert_eq!(dec.event_id, local_msg1.event_id);
            assert_eq!(dec.content, "Delayed epoch-1 msg");
            assert_eq!(dec.epoch, 1);
        }
        other => panic!("expected delayed ApplicationMessage, got {other:?}"),
    }

    // 7. Snapshot v2 roundtrip preserves proof + retained keys
    let snap = bob.export_snapshot().unwrap();
    let mut bob_reloaded = MarmotEngine::import_snapshot(&snap).unwrap();
    assert!(bob_reloaded.has_account_identity_proof());

    // 8. Admin metadata edit (AppDataUpdate 0x8001) propagates to Bob
    let (meta_commit, _) = alice
        .stage_update_group_metadata(
            &group.mls_group_id_hex,
            Some("Renamed Squad".to_string()),
            None,
            None,
            None,
            false,
            now + 5,
        )
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    bob_reloaded.process_group_event(&meta_commit).unwrap();
    assert_eq!(
        bob_reloaded
            .group_summary(&group.mls_group_id_hex)
            .unwrap()
            .name,
        "Renamed Squad"
    );

    // 9. Add Charlie, then Bob leaves via SelfRemove (works because PURE_PLAINTEXT_WIRE_FORMAT_POLICY!)
    let bundle_c = alice
        .add_member(&group.mls_group_id_hex, &charlie_kp_event, now + 6)
        .unwrap();
    bob_reloaded
        .process_group_event(&bundle_c.commit_event_445)
        .unwrap();
    let _ = charlie
        .join_from_welcome(&bundle_c.welcome_rumor_444)
        .unwrap();

    let bob_self_remove = bob_reloaded
        .create_self_remove(&group.mls_group_id_hex, now + 7)
        .unwrap();
    match alice.process_group_event(&bob_self_remove).unwrap() {
        MarmotProcessedEvent::ProposalQueued { .. } => {}
        other => panic!("expected ProposalQueued for SelfRemove, got {other:?}"),
    }

    // 10. Admin removes Charlie, then disbands group (`0x800c`)
    let (remove_c, _) = alice
        .stage_remove_member(
            &group.mls_group_id_hex,
            &charlie_keys.public_key().to_hex(),
            now + 8,
        )
        .unwrap();
    let after_rm = alice.commit_pending(&group.mls_group_id_hex).unwrap();
    assert!(!after_rm.members.contains(&charlie_keys.public_key().to_hex()));
    let _ = remove_c;

    let (_disband_commit, _) = alice
        .stage_update_group_metadata(
            &group.mls_group_id_hex,
            None,
            None,
            None,
            None,
            true,
            now + 9,
        )
        .unwrap();
    let disbanded = alice.commit_pending(&group.mls_group_id_hex).unwrap();
    assert_eq!(disbanded.lifecycle, GroupLifecycle::Disbanded);
    assert!(alice
        .encrypt_group_message(&group.mls_group_id_hex, "blocked", now + 10)
        .is_err());
}

#[test]
fn strict_validation_rejects_malformed_welcome_and_inner_app_event() {
    let sender = Keys::generate();
    let mut bad_welcome = EventBuilder::new(Kind::Custom(KIND_WELCOME_RUMOR), "AAAA")
        .tag(Tag::custom("e", ["a".repeat(64)]))
        .tag(Tag::custom("i", ["b".repeat(64)]))
        .finalize_unsigned(sender.public_key());
    bad_welcome.ensure_id();
    assert!(validate_kind_444_welcome_tags(&bad_welcome).is_err());

    // Inner MarmotAppEvent MUST reject `sig` / unknown fields and missing `id`
    let with_sig = r#"{"id":"0000000000000000000000000000000000000000000000000000000000000000","pubkey":"0000000000000000000000000000000000000000000000000000000000000000","created_at":1,"kind":9,"tags":[],"content":"hi","sig":"00"}"#;
    assert!(serde_json::from_str::<MarmotAppEvent>(with_sig).is_err());

    let missing_id = r#"{"pubkey":"0000000000000000000000000000000000000000000000000000000000000000","created_at":1,"kind":9,"tags":[],"content":"hi"}"#;
    assert!(serde_json::from_str::<MarmotAppEvent>(missing_id).is_err());

    // Forged KeyPackage impersonation MUST fail
    let alice = init_signed_engine(&sender, 1_770_000_000);
    let mallory = Keys::generate();
    let (kp_b, _) = alice.create_key_package_event("default", 1_770_000_000).unwrap();
    let forged = sign_builder(kp_b, &mallory);
    assert!(alice.parse_and_validate_key_package(&forged).is_err());

    // Local at-rest blob encryption binds AAD to the storage key
    let mk = [0x33u8; 32];
    let sealed = seal_local_blob(&mk, "slot-a", "top secret mls history").unwrap();
    assert!(sealed.starts_with(LOCAL_BLOB_PREFIX));
    assert_eq!(
        open_local_blob(&mk, "slot-a", &sealed).unwrap(),
        "top secret mls history"
    );
    assert!(open_local_blob(&mk, "slot-b", &sealed).is_err());
    assert!(open_local_blob(&[0x44u8; 32], "slot-a", &sealed).is_err());
}

#[test]
fn incoming_commits_enforce_admin_auth_and_allow_non_admin_self_update_and_self_remove() {
    let now = 1_770_000_000;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let charlie_keys = Keys::generate();
    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);
    let charlie = init_signed_engine(&charlie_keys, now);

    let group = alice
        .create_group(
            "Authz Group".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();
    let (bob_kp_b, _) = bob.create_key_package_event("default", now + 1).unwrap();
    let bob_kp_ev = sign_builder(bob_kp_b, &bob_keys);
    let bundle = alice
        .add_member(&group.mls_group_id_hex, &bob_kp_ev, now + 2)
        .unwrap();
    bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();

    // 1. Non-admin Bob CAN perform a PCS SelfUpdate commit (carrying valid 0x8009 leaf).
    let (bob_self_update, _) = bob
        .self_update(&group.mls_group_id_hex, now + 3)
        .unwrap();
    let res = alice.process_group_event(&bob_self_update).unwrap();
    assert!(matches!(res, MarmotProcessedEvent::EpochAdvanced { .. }));

    // 2. Non-admin Bob tries to craft a forged MLS Remove commit kicking admin Alice.
    let forged_remove = {
        let mut bob_group = bob.load_group(&group.mls_group_id_hex).unwrap();
        let pre_key = bob.export_group_event_key(&bob_group).unwrap();
        let alice_leaf = bob_group
            .members()
            .find(|m| {
                extract_basic_credential_identity(&m.credential)
                    .is_ok_and(|id| id == alice_keys.public_key().to_hex())
            })
            .unwrap()
            .index;
        let commit_bundle = bob_group
            .commit_builder()
            .propose_removals(vec![alice_leaf])
            .load_psks(bob.provider.storage())
            .unwrap()
            .build(
                bob.provider.rand(),
                bob.provider.crypto(),
                &bob.signer,
                |_| true,
            )
            .unwrap()
            .stage_commit(&bob.provider)
            .unwrap();
        let bytes = commit_bundle.into_commit().tls_serialize_detached().unwrap();
        bob.abort_pending_commit(&group.mls_group_id_hex).unwrap();
        bob.seal_kind_445(&group.nostr_group_id_hex, &pre_key, &bytes, now + 4)
            .unwrap()
    };
    let err = alice.process_group_event(&forged_remove).unwrap_err();
    assert!(
        err.contains("non-admin"),
        "expected non-admin rejection, got: {err}"
    );

    // 3. Non-admin Bob tries to craft a forged MLS Add commit adding Charlie.
    let (charlie_kp_b, _) = charlie
        .create_key_package_event("default", now + 4)
        .unwrap();
    let charlie_kp_ev = sign_builder(charlie_kp_b, &charlie_keys);
    let (charlie_kp, _) = alice.parse_and_validate_key_package(&charlie_kp_ev).unwrap();
    let forged_add = {
        let mut bob_group = bob.load_group(&group.mls_group_id_hex).unwrap();
        let pre_key = bob.export_group_event_key(&bob_group).unwrap();
        let (commit_out, _, _) = bob_group
            .add_members(&bob.provider, &bob.signer, &[charlie_kp])
            .unwrap();
        let bytes = commit_out.tls_serialize_detached().unwrap();
        bob.abort_pending_commit(&group.mls_group_id_hex).unwrap();
        bob.seal_kind_445(&group.nostr_group_id_hex, &pre_key, &bytes, now + 5)
            .unwrap()
    };
    let err = alice.process_group_event(&forged_add).unwrap_err();
    assert!(
        err.contains("non-admin"),
        "expected non-admin Add rejection, got: {err}"
    );

    // 4. Non-admin Bob CAN send a SelfRemove proposal, and Alice accepts & queues it.
    let self_rm = bob
        .create_self_remove(&group.mls_group_id_hex, now + 6)
        .unwrap();
    let queued = alice.process_group_event(&self_rm).unwrap();
    assert!(matches!(queued, MarmotProcessedEvent::ProposalQueued { .. }));

    // 5. When admin Alice removes Bob, Bob's engine evicts the group from group_index.
    let (rm_bob_commit, _) = alice
        .stage_remove_member(
            &group.mls_group_id_hex,
            &bob_keys.public_key().to_hex(),
            now + 7,
        )
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    let bob_res = bob.process_group_event(&rm_bob_commit).unwrap();
    assert!(matches!(bob_res, MarmotProcessedEvent::EpochAdvanced { .. }));
    assert!(
        bob.list_groups().is_empty(),
        "removed member must evict inactive group from group_index"
    );
}

#[test]
fn incoming_welcome_rejects_missing_or_forged_0x8009_proof() {
    let now = 1_770_000_000;
    let victim_keys = Keys::generate();
    let attacker_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let mut bob = init_signed_engine(&bob_keys, now);

    // Attacker builds an engine claiming victim_keys' Nostr pubkey with a forged/wrong 0x8009 proof.
    let mut forged_attacker = MarmotEngine::new(victim_keys.public_key().to_hex()).unwrap();
    let fake_req = forged_attacker.account_identity_proof_request(now).unwrap();
    // Sign with attacker_keys instead of victim_keys, then stuff wrong pubkey bytes.
    let attacker_sig = sign_unsigned(
        EventBuilder::new(Kind::Custom(KIND_ACCOUNT_IDENTITY_PROOF), "fake")
            .finalize_unsigned(attacker_keys.public_key()),
        &attacker_keys,
    );
    let mut bogus_proof = Vec::with_capacity(104);
    bogus_proof.extend_from_slice(&victim_keys.public_key().to_bytes());
    bogus_proof.extend_from_slice(&now.to_be_bytes());
    bogus_proof.extend_from_slice(&attacker_sig.sig.to_bytes());
    let _ = fake_req;
    forged_attacker.account_identity_proof_v2 = Some(bogus_proof);

    let group = forged_attacker
        .create_group(
            "Impersonated".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();
    let (bob_kp_b, _) = bob.create_key_package_event("default", now + 1).unwrap();
    let bob_kp_ev = sign_builder(bob_kp_b, &bob_keys);
    let bundle = forged_attacker
        .add_member(&group.mls_group_id_hex, &bob_kp_ev, now + 2)
        .unwrap();

    let err = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap_err();
    assert!(
        err.contains("0x8009"),
        "expected 0x8009 rejection on forged Welcome, got: {err}"
    );
    assert!(bob.list_groups().is_empty());
}

#[test]
fn self_remove_commits_cleanly_and_unblocks_messaging_while_admin_self_remove_rejected() {
    let now = 1_770_002_000u64;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);

    let group = alice
        .create_group(
            "SelfRemove Group".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();

    // Admin cannot SelfRemove without demoting first.
    let admin_err = alice
        .create_self_remove(&group.mls_group_id_hex, now + 1)
        .unwrap_err();
    assert!(
        admin_err.contains("admin") || admin_err.contains("Admin"),
        "expected admin SelfRemove rejection, got: {admin_err}"
    );

    // Add Bob, then Bob leaves via SelfRemove.
    let (bob_kp_b, _) = bob.create_and_rotate_key_package_event(now + 2).unwrap();
    let bob_kp_ev = sign_builder(bob_kp_b, &bob_keys);
    let bundle = alice
        .add_member(&group.mls_group_id_hex, &bob_kp_ev, now + 3)
        .unwrap();
    bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();

    let bob_sr = bob
        .create_self_remove(&group.mls_group_id_hex, now + 4)
        .unwrap();
    match alice.process_group_event(&bob_sr).unwrap() {
        MarmotProcessedEvent::ProposalQueued { .. } => {}
        other => panic!("expected ProposalQueued, got {other:?}"),
    }
    assert!(alice.has_committable_pending_proposals(&group.mls_group_id_hex));

    // Pure self_update must NOT sweep queued proposals!
    let (_su_ev, _) = alice
        .stage_self_update(&group.mls_group_id_hex, now + 5)
        .unwrap();
    alice.abort_pending_commit(&group.mls_group_id_hex).unwrap();
    assert!(
        alice.has_committable_pending_proposals(&group.mls_group_id_hex),
        "stage_self_update must leave queued proposals untouched"
    );

    // Flushing committable pending proposals removes Bob and unblocks create_message.
    let (_commit_ev, new_epoch) = alice
        .stage_commit_pending_proposals(&group.mls_group_id_hex, now + 6)
        .unwrap()
        .expect("should produce a commit for Bob's SelfRemove");
    let summary = alice.commit_pending(&group.mls_group_id_hex).unwrap();
    assert_eq!(summary.epoch, new_epoch);
    assert!(!summary.members.contains(&bob_keys.public_key().to_hex()));
    assert!(!alice.has_committable_pending_proposals(&group.mls_group_id_hex));
    // Sending an application message succeeds immediately after flush.
    assert!(alice
        .encrypt_group_message(&group.mls_group_id_hex, "After departure", now + 7)
        .is_ok());
}

#[test]
fn last_resort_concurrent_welcomes_work_replay_rejected_and_retired_kp_pruned() {
    let now = 1_770_003_000u64;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let charlie_keys = Keys::generate();
    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);
    let mut charlie = init_signed_engine(&charlie_keys, now);

    // Per-device random kp_slot_id differs across devices.
    assert_ne!(alice.kp_slot_id(), bob.kp_slot_id());

    // Bob publishes one last_resort KeyPackage; both Alice and Charlie invite him concurrently.
    let (bob_kp_b1, kp_ref_1) = bob.create_and_rotate_key_package_event(now + 1).unwrap();
    let bob_kp_ev1 = sign_builder(bob_kp_b1, &bob_keys);

    let g1 = alice
        .create_group(
            "Group 1".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();
    let g2 = charlie
        .create_group(
            "Group 2".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();

    let b1 = alice.add_member(&g1.mls_group_id_hex, &bob_kp_ev1, now + 2).unwrap();
    let b2 = charlie.add_member(&g2.mls_group_id_hex, &bob_kp_ev1, now + 3).unwrap();

    // Both concurrent Welcomes succeed because KP stays `last_resort`.
    bob.join_from_welcome(&b1.welcome_rumor_444).unwrap();
    bob.join_from_welcome(&b2.welcome_rumor_444).unwrap();
    assert_eq!(bob.list_groups().len(), 2);

    // Replaying Welcome #1 for an already-joined group MUST fail without mutating state.
    let replay_err = bob.join_from_welcome(&b1.welcome_rumor_444).unwrap_err();
    assert!(
        replay_err.contains("already joined") || replay_err.contains("GroupAlreadyExists"),
        "expected already-joined replay error, got: {replay_err}"
    );

    // Rotate KP: kp_ref_1 stays decryptable during the 24h grace window, then gets pruned.
    let (_bob_kp_b2, kp_ref_2) = bob.create_and_rotate_key_package_event(now + 10).unwrap();
    assert_ne!(kp_ref_1, kp_ref_2);
    assert_eq!(bob.prune_retired_key_packages(now + 100), 0);
    assert_eq!(
        bob.prune_retired_key_packages(now + 10 + RETIRED_KP_GRACE_SECS + 1),
        1
    );

    // After pruning kp_ref_1, a new Welcome using kp_ref_1 must fail to decrypt.
    let g3 = alice
        .create_group(
            "Group 3".to_string(),
            String::new(),
            vec!["wss://relay.damus.io".to_string()],
            vec![],
        )
        .unwrap();
    let b3 = alice.add_member(&g3.mls_group_id_hex, &bob_kp_ev1, now + 20).unwrap();
    assert!(
        bob.join_from_welcome(&b3.welcome_rumor_444).is_err(),
        "retired & pruned KeyPackage must no longer decrypt Welcomes"
    );

    // Handled Welcome IDs persist across snapshot round-trip.
    bob.mark_welcome_handled("wrap_abc".to_string());
    let snap = bob.export_snapshot().unwrap();
    let restored = MarmotEngine::import_snapshot(&snap).unwrap();
    assert!(restored.is_welcome_handled("wrap_abc"));
    assert_eq!(restored.kp_slot_id(), bob.kp_slot_id());
}

#[test]
fn mdk_interop_components_atomic_disband_and_0x8004_rotation() {
    let now = 1_770_005_000u64;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);

    let (bob_kp_builder, _) = bob.create_key_package_event("slot-bob", now).unwrap();
    let bob_kp_event = sign_builder(bob_kp_builder, &bob_keys);

    // 1. Current-profile group MUST NOT list 0x800b in GroupContext 0x0001 and MUST include
    //    0x0001 + 0x0002 in leaf AppDataDictionary.
    let group = alice
        .create_group(
            "MDK Interop".to_string(),
            "Spec test".to_string(),
            vec!["wss://relay.example".to_string()],
            vec![],
        )
        .unwrap();
    assert!(group.encrypted_media_v2);
    assert!(!REQUIRED_GROUP_APP_COMPONENTS.contains(&COMP_ENCRYPTED_MEDIA_V2));
    assert!(SUPPORTED_PRIVATE_APP_COMPONENTS.contains(&COMP_ENCRYPTED_MEDIA_V2));

    let mls_group = alice
        .load_group(&group.mls_group_id_hex)
        .expect("load group");
    let group_dict = mls_group
        .extensions()
        .app_data_dictionary()
        .expect("group 0x0006 extension");
    let group_components = decode_components_list(
        group_dict
            .dictionary()
            .get(&COMP_APP_COMPONENTS)
            .expect("group 0x0001"),
    )
    .unwrap();
    assert!(!group_components.contains(&COMP_ENCRYPTED_MEDIA_V2));

    let own_leaf = mls_group.own_leaf().expect("own leaf");
    let leaf_dict = own_leaf
        .extensions()
        .app_data_dictionary()
        .expect("leaf 0x0006 extension");
    let leaf_components = decode_components_list(
        leaf_dict
            .dictionary()
            .get(&COMP_APP_COMPONENTS)
            .expect("leaf 0x0001"),
    )
    .unwrap();
    assert!(leaf_components.contains(&COMP_APP_COMPONENTS));
    assert!(!leaf_components.contains(&COMP_SAFE_AAD));
    assert!(leaf_components.contains(&COMP_ACCOUNT_IDENTITY_PROOF_V2));
    assert!(decode_components_list(
        leaf_dict
            .dictionary()
            .get(&COMP_SAFE_AAD)
            .expect("leaf 0x0002 empty SafeAAD entry"),
    )
    .unwrap()
    .is_empty());

    // 2. Add Bob and verify 0x8004 nostr_group_id rotation keeps previous epoch route deliverable.
    let bundle = alice
        .add_member(&group.mls_group_id_hex, &bob_kp_event, now + 1)
        .unwrap();
    let bob_group = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();
    let old_h = bob_group.nostr_group_id_hex.clone();

    // Alice encrypts a delayed message under epoch 1 (old_h) before rotating 0x8004.
    let (delayed_old_route_msg, local_msg) = alice
        .encrypt_group_message(&group.mls_group_id_hex, "Before route rotation", now + 2)
        .unwrap();

    // Admin rotates 0x8004 nostr_group_id manually via an AppDataUpdate commit.
    let new_nostr_gid = [0x99u8; 32];
    let new_h = hex::encode(new_nostr_gid);
    let mut g_for_rot = alice.load_group(&group.mls_group_id_hex).unwrap();
    let old_exporter = alice.export_group_event_key(&g_for_rot).unwrap();
    let rot_payload = encode_nostr_routing_v1(
        new_nostr_gid,
        &["wss://relay.example".to_string()],
    )
    .unwrap();
    let rot_proposal = openmls::prelude::Proposal::AppDataUpdate(Box::new(
        openmls::prelude::AppDataUpdateProposal::update(COMP_NOSTR_ROUTING, rot_payload.clone()),
    ));
    let mut rot_builder = g_for_rot
        .commit_builder()
        .add_proposals(vec![rot_proposal])
        .load_psks(alice.provider.storage())
        .unwrap();
    let mut rot_updater = rot_builder.app_data_dictionary_updater();
    rot_updater.set(openmls::component::ComponentData::from_parts(
        COMP_NOSTR_ROUTING,
        rot_payload.into(),
    ));
    let rot_changes = rot_updater.changes();
    rot_builder.with_app_data_dictionary_updates(rot_changes);
    let commit_bundle = rot_builder
        .build(
            alice.provider.rand(),
            alice.provider.crypto(),
            &alice.signer,
            |_| true,
        )
        .unwrap()
        .stage_commit(&alice.provider)
        .unwrap();
    let commit_bytes = commit_bundle
        .into_commit()
        .tls_serialize_detached()
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    let rot_event = alice
        .seal_kind_445(&old_h, &old_exporter, &commit_bytes, now + 3)
        .unwrap();

    // Bob processes admin's 0x8004 rotation commit and transitions to new_h.
    match bob.process_group_event(&rot_event).unwrap() {
        MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 2),
        other => panic!("expected EpochAdvanced on 0x8004 rotation, got {other:?}"),
    }
    assert_eq!(
        bob.group_summary(&group.mls_group_id_hex)
            .unwrap()
            .nostr_group_id_hex,
        new_h
    );

    // Delayed epoch-1 message addressed to old_h STILL decrypts via retained past_nostr_routes!
    match bob.process_group_event(&delayed_old_route_msg).unwrap() {
        MarmotProcessedEvent::ApplicationMessage(dec) => {
            assert_eq!(dec.event_id, local_msg.event_id);
            assert_eq!(dec.content, "Before route rotation");
        }
        other => panic!("expected delayed ApplicationMessage via past route, got {other:?}"),
    }

    // 3. Disband rejects bundling metadata edits, and atomically removes Bob & narrows 0x8003 to [alice].
    let bundled_err = alice
        .stage_update_group_metadata(
            &group.mls_group_id_hex,
            Some("Should Fail".to_string()),
            None,
            None,
            None,
            true,
            now + 4,
        )
        .unwrap_err();
    assert!(bundled_err.contains("must not bundle"));

    let (disband_commit, _) = alice
        .stage_update_group_metadata(
            &group.mls_group_id_hex,
            None,
            None,
            None,
            None,
            true,
            now + 5,
        )
        .unwrap();
    let disbanded_alice = alice.commit_pending(&group.mls_group_id_hex).unwrap();
    assert_eq!(disbanded_alice.lifecycle, GroupLifecycle::Disbanded);
    assert_eq!(disbanded_alice.members, vec![alice_keys.public_key().to_hex()]);
    assert_eq!(
        disbanded_alice.admin_pubkeys,
        vec![alice_keys.public_key().to_hex()]
    );

    // Bob processes the atomic Disband commit without error.
    let bob_disband = bob.process_group_event(&disband_commit).unwrap();
    assert!(matches!(
        bob_disband,
        MarmotProcessedEvent::EpochAdvanced { .. }
    ));
}

#[test]
fn live_commit_convergence_reorg_and_peel_deferred_and_collision_rejection() {
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let now = 1_770_010_000;

    let mut alice = init_signed_engine(&alice_keys, now);
    let mut bob = init_signed_engine(&bob_keys, now);

    let (bob_kp_builder, _) = bob.stage_key_package_event(now).unwrap();
    let bob_kp = sign_builder(bob_kp_builder, &bob_keys);

    let group = alice
        .create_group(
            "Convergence Room".to_string(),
            "Fork resolution test".to_string(),
            vec!["wss://relay.example".to_string()],
            vec![],
        )
        .unwrap();
    let bundle = alice
        .stage_add_member(&group.mls_group_id_hex, &bob_kp, now + 1)
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();

    // 1. Both Alice (admin, Privileged AppDataUpdate) and Bob (non-admin, Ordinary SelfUpdate)
    //    commit concurrently from epoch 1 -> competing epoch-2 branches!
    let (bob_self_update, _) = bob
        .stage_self_update(&group.mls_group_id_hex, now + 2)
        .unwrap();
    bob.commit_pending(&group.mls_group_id_hex).unwrap();
    assert_eq!(bob.group_summary(&group.mls_group_id_hex).unwrap().epoch, 2);

    let (alice_meta_commit, _) = alice
        .stage_update_group_metadata(
            &group.mls_group_id_hex,
            Some("Admin Wins Fork".to_string()),
            None,
            None,
            None,
            false,
            now + 2,
        )
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();

    // 2. When Bob receives Alice's competing epoch-1->2 Privileged commit while already at epoch 2
    //    via his own Ordinary SelfUpdate, MDK 6-rule convergence MUST rewind & adopt Alice's commit
    //    AND arm `needs_replay_rotation` because Bob crossed his OwnCommit!
    match bob.process_group_event(&alice_meta_commit).unwrap() {
        MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 2),
        other => panic!("expected EpochAdvanced on winning reorg, got {other:?}"),
    }
    assert_eq!(
        bob.group_summary(&group.mls_group_id_hex).unwrap().name,
        "Admin Wins Fork"
    );
    assert!(bob.needs_replay_rotation(&group.mls_group_id_hex));
    assert!(bob
        .encrypt_group_message(&group.mls_group_id_hex, "blocked before self-update", now + 3)
        .is_err());

    // After executing a fresh SelfUpdate, Bob can send again cleanly!
    let (bob_post_reorg_rot, _) = bob
        .stage_self_update(&group.mls_group_id_hex, now + 4)
        .unwrap();
    bob.commit_pending(&group.mls_group_id_hex).unwrap();
    assert!(!bob.needs_replay_rotation(&group.mls_group_id_hex));
    assert!(bob
        .encrypt_group_message(&group.mls_group_id_hex, "unblocked after self-update", now + 5)
        .is_ok());

    // 3. Meanwhile, Alice receives Bob's losing competing epoch-1->2 Ordinary commit:
    //    Alice stays on her Privileged branch (Ignored) and later advances cleanly on bob_post_reorg_rot!
    assert_eq!(
        alice.process_group_event(&bob_self_update).unwrap(),
        MarmotProcessedEvent::Ignored
    );
    assert_eq!(
        alice.group_summary(&group.mls_group_id_hex).unwrap().name,
        "Admin Wins Fork"
    );
    match alice.process_group_event(&bob_post_reorg_rot).unwrap() {
        MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 3),
        other => panic!("expected Alice to advance to epoch 3, got {other:?}"),
    }

    // 4. Future-epoch event that cannot be peeled returns `PeelDeferred`, NOT `Err`.
    let (alice_ep4, _) = alice
        .stage_self_update(&group.mls_group_id_hex, now + 6)
        .unwrap();
    alice.commit_pending(&group.mls_group_id_hex).unwrap();
    let (future_msg, _) = alice
        .encrypt_group_message(&group.mls_group_id_hex, "epoch 4 message", now + 7)
        .unwrap();
    assert!(matches!(
        bob.process_group_event(&future_msg).unwrap(),
        MarmotProcessedEvent::PeelDeferred { .. }
    ));
    assert!(bob.has_nostr_group_id(&group.nostr_group_id_hex));
    let _ = alice_ep4;
}
