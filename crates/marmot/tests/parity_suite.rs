//! End-to-end MDK protocol parity suite covering Phases 0–5:
//! - Symmetric 1:1 DM co-admin founding (`P0-8`)
//! - MIP-05 `marmot-push-v2` (`446–449`) announce (`have: []` always serialized),
//!   leaf-bound verification, hidden from timelines, `8 + 1` anonymous trigger
//!   construction, and `kind 449` departure removal (`P1-1`)
//! - `0x800b` per-group Blossom server editor validation & commit (`P2-5`)
//! - `kind 478` account PQ seed wire format & validation (`P0-4`)
//! - `kind 475`/`476` small-state CRDT merge rules (`P1-5`)

use nostr::event::{FinalizeEvent, SignEvent};
use nostr::key::Keys;
use nostr::prelude::Event;
use nostrblue_marmot::facade::pq_seed::{
    decode_account_pq_seed_payload, encode_account_pq_seed_payload,
};
use nostrblue_marmot::facade::small_state::{
    SMALL_STATE_BROADCAST_REQUEST_JSON, small_state_item_wins,
};
use nostrblue_marmot::mdk_facade::MdkAccountSession;
use nostrblue_marmot::mdk_storage::partitions::StoredSmallStateItem;
use nostrblue_marmot::push_v2::{
    MIP05_V2_VERSION_TAG, PushTokenAnnouncePayloadV2, PushTokenGossipPayloadV2,
    derive_server_key_id, generate_xwing_server_keypair,
};
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_PQ_0X0020, LoadedMarmotPartitions, MarmotOutboundWelcome,
};

fn init_ready_session(keys: &Keys, now: u64) -> MdkAccountSession {
    let pk_hex = keys.public_key().to_hex();
    let (mut session, init) =
        MdkAccountSession::init(&pk_hex, &LoadedMarmotPartitions::default(), now)
            .expect("init session");
    let signed: Vec<Event> = init
        .needs_proofs
        .into_iter()
        .map(|u| SignEvent::sign_event(keys, u).expect("sign proof"))
        .collect();
    let res = session
        .supply_signed_proofs(signed, init.proof_created_at)
        .expect("supply proofs");
    assert!(res.ready, "session must be ready after signing proofs");
    session
}

#[test]
fn p0_8_and_p1_1_symmetric_dm_co_admins_and_mip05_push_v2_gossip_lifecycle() {
    let now = 1_745_000_000u64;
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let server_keys = Keys::generate();

    let mut alice = init_ready_session(&alice_keys, now);
    let mut bob = init_ready_session(&bob_keys, now);

    // Bob generates & signs dual-suite (PQ + classical) KeyPackages.
    let (bob_staged, _) = bob.generate_key_packages(None, now + 1).expect("bob kps");
    let bob_kp_events: Vec<Event> = bob_staged
        .into_iter()
        .map(|st| {
            st.into_event_builder()
                .expect("kp builder")
                .finalize(&bob_keys)
                .expect("sign kp")
        })
        .collect();

    // Alice creates a 1:1 DM with Bob (both Alice and Bob are initial co-admins — P0-8).
    let created = alice
        .create_group(
            "Direct Chat".to_string(),
            String::new(),
            vec!["wss://relay.example.com".to_string()],
            vec![bob_keys.public_key().to_hex()],
            bob_kp_events,
            Vec::new(),
            None,
            None,
            vec!["https://blossom.example.com".to_string()],
            now + 2,
        )
        .expect("create 1:1 group");

    assert_eq!(created.summary.ciphersuite, CIPHERSUITE_PQ_0X0020);
    assert!(created.summary.is_post_quantum);
    let alice_pk = alice_keys.public_key().to_hex();
    let bob_pk = bob_keys.public_key().to_hex();
    assert!(
        created
            .summary
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&alice_pk))
    );
    assert!(
        created
            .summary
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&bob_pk)),
        "1:1 DM peer must be a symmetric co-admin"
    );

    // Deliver the PQ kind-442 Welcome to Bob (host unwraps outer NIP-59 layers first).
    let welcome_ev = match created.welcomes.first().expect("outbound welcome") {
        MarmotOutboundWelcome::PreWrapped { gift_wrap_event, .. } => gift_wrap_event.clone(),
        other => panic!("expected PreWrapped PQ Welcome, got {other:?}"),
    };
    let seal_json = nostr::nips::nip44::decrypt(
        bob_keys.secret_key(),
        &welcome_ev.pubkey,
        &welcome_ev.content,
    )
    .expect("decrypt outer gift wrap");
    let seal_ev: Event = serde_json::from_str(&seal_json).expect("parse seal event");
    let rumor_json = nostr::nips::nip44::decrypt(
        bob_keys.secret_key(),
        &seal_ev.pubkey,
        &seal_ev.content,
    )
    .expect("decrypt seal content");
    let welcome_json = serde_json::to_string(&welcome_ev).expect("welcome json");
    let ingest_res = bob
        .ingest_inbox_gift_wrap(&welcome_json, &seal_json, &rumor_json, now + 3)
        .expect("bob ingests PQ welcome");
    assert_eq!(ingest_res.outcome, "joined");
    let gid_hex = created.summary.mls_group_id_hex.clone();

    // Before accepting, MIP-05 push token gossip MUST be refused (zero-fetch privacy wall).
    assert!(
        !bob.can_gossip_push_tokens_for_group(&gid_hex)
            .expect("check policy"),
        "pending_confirmation group must block MIP-05 gossip"
    );

    // Bob accepts the pending invitation -> emits initial `kind 447` announce/repair-ask.
    let accept_res = bob
        .accept_pending_group_invitation(&gid_hex, now + 4)
        .expect("bob accepts invitation");
    assert!(
        !accept_res.effects.auto_app_messages.is_empty(),
        "accepting invitation must emit kind 447 announce/repair-ask"
    );
    assert!(
        bob.can_gossip_push_tokens_for_group(&gid_hex)
            .expect("check policy after accept")
    );

    // Per MDK `leaf-instance-v1.md`, KeyPackage leaves never carry `0x8013`
    // (to avoid linkable public IDs). After accepting the Welcome, Bob runs
    // his post-join `SelfUpdate` so his group leaf acquires a fresh CSPRNG
    // `LeafNode[0x8013]`, then configures push-v2.
    let staged_su = bob
        .stage_self_update(&gid_hex, now + 5)
        .expect("bob stages post-join SelfUpdate");
    let su_commit = staged_su.commit_event.expect("SelfUpdate commit event");
    let su_ref = staged_su.pending_ref.expect("SelfUpdate pending_ref");
    bob.confirm_published(&gid_hex, su_ref)
        .expect("bob confirms post-join SelfUpdate");
    let proc_su = alice
        .process_group_event(&su_commit)
        .expect("alice processes bob post-join SelfUpdate");
    if proc_su
        .effects
        .pending_convergence_groups
        .contains(&gid_hex)
    {
        if let (Some(ms), _) = alice
            .prepare_convergence_delay(&gid_hex)
            .expect("prepare convergence")
        {
            std::thread::sleep(std::time::Duration::from_millis(ms.saturating_add(50)));
        }
        let _ = alice
            .advance_convergence(Some(&gid_hex))
            .expect("advance convergence on alice");
    }

    // Bob configures a local FCM push device with a fresh X-Wing server keypair.
    let (_server_kem_sk, server_kem_pk) =
        generate_xwing_server_keypair().expect("xwing keygen");
    let server_kem_pk_hex = hex::encode(&server_kem_pk);
    let server_pk_hex = server_keys.public_key().to_hex();
    let _key_id = derive_server_key_id(&server_kem_pk).expect("server key id");

    let cfg_res = bob
        .push_v2_set_local_device_config(
            true,
            "fcm".to_string(),
            "fcm-token-demo-0123456789".to_string(),
            server_pk_hex.clone(),
            server_kem_pk_hex,
            Some("wss://push.example.com".to_string()),
            now + 6,
        )
        .expect("bob sets push v2 config");
    assert!(
        !cfg_res.effects.auto_app_messages.is_empty(),
        "setting local push v2 config must emit kind 447 announce"
    );
    let bob_status = cfg_res
        .effects
        .push_gossip_statuses
        .iter()
        .find(|s| s.mls_group_id_hex == gid_hex)
        .expect("bob push status");
    assert!(
        bob_status.own_announced,
        "bob must have signed & announced own push token: {bob_status:?}"
    );

    // Alice ingests Bob's kind 447 MLS application message.
    let (bob_announce_ev, _) = cfg_res.effects.auto_app_messages[0].clone();
    let alice_proc = alice
        .process_group_event(&bob_announce_ev)
        .expect("alice processes bob kind 447");
    assert!(
        alice_proc.effects.messages.is_empty(),
        "MIP-05 kind 447 gossip MUST stay completely hidden from chat timelines"
    );
    let alice_push_status = alice_proc
        .effects
        .push_gossip_statuses
        .iter()
        .find(|s| s.mls_group_id_hex == gid_hex)
        .expect("alice surfaced push_gossip_statuses");
    assert_eq!(alice_push_status.active_peer_tokens, 1);

    // Alice builds anonymous `8 + 1` padded `kind 446` trigger gift wraps for Bob.
    let batches = alice
        .push_v2_build_group_triggers(&gid_hex, now + 7)
        .expect("alice builds triggers");
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].server_pubkey_hex, server_pk_hex);
    assert_eq!(
        batches[0].relay_hint.as_deref(),
        Some("wss://push.example.com")
    );
    assert_eq!(batches[0].gift_wrap_events.len(), 1);
    assert_eq!(batches[0].gift_wrap_events[0].kind.as_u16(), 1059);

    // Bob prepares pre-departure `kind 449` removal and Alice ingests it.
    let rem_res = bob
        .push_v2_prepare_departure_removals(Some(&gid_hex), now + 8)
        .expect("bob departure removal");
    assert!(!rem_res.effects.auto_app_messages.is_empty());
    let (bob_rem_ev, _) = rem_res.effects.auto_app_messages[0].clone();
    let alice_after_rem = alice
        .process_group_event(&bob_rem_ev)
        .expect("alice processes kind 449 removal");
    assert!(alice_after_rem.effects.messages.is_empty());
    let after_status = alice_after_rem
        .effects
        .push_gossip_statuses
        .iter()
        .find(|s| s.mls_group_id_hex == gid_hex)
        .expect("updated status after removal");
    assert_eq!(after_status.active_peer_tokens, 0);
    assert!(
        alice
            .push_v2_build_group_triggers(&gid_hex, now + 10)
            .expect("triggers after removal")
            .is_empty()
    );
}

#[test]
fn mip05_announce_always_serializes_have_and_gossip_omits_have() {
    let announce = PushTokenAnnouncePayloadV2 {
        v: MIP05_V2_VERSION_TAG.to_string(),
        tokens: Vec::new(),
        have: Vec::new(),
    };
    let announce_json = serde_json::to_string(&announce).expect("serialize announce");
    assert!(
        announce_json.contains(r#""have":[]"#),
        "kind 447 announce MUST always serialize empty `have` array: {announce_json}"
    );

    let snapshot = PushTokenGossipPayloadV2 {
        v: MIP05_V2_VERSION_TAG.to_string(),
        tokens: Vec::new(),
    };
    let snapshot_json = serde_json::to_string(&snapshot).expect("serialize snapshot");
    assert!(
        !snapshot_json.contains("have"),
        "kind 448 snapshot MUST NOT carry a `have` field: {snapshot_json}"
    );
}

#[test]
fn p0_4_kind_478_pq_seed_wire_roundtrip_and_strict_validation() {
    let slot = [0xab_u8; 32];
    let seed = [0x42_u8; 32];
    let encoded = encode_account_pq_seed_payload(&slot, &seed);
    let (dec_slot, dec_seed) =
        decode_account_pq_seed_payload(encoded.as_str()).expect("decode kind 478");
    assert_eq!(dec_slot, slot);
    assert_eq!(*dec_seed, seed);

    // Reject unknown fields, wrong version, and uppercase/short hex.
    assert!(decode_account_pq_seed_payload(r#"{"v":2,"to":"aa","seed":"bb"}"#).is_err());
    assert!(
        decode_account_pq_seed_payload(&format!(
            r#"{{"v":1,"to":"{}","seed":"{}","extra":1}}"#,
            "aa".repeat(32),
            "bb".repeat(32)
        ))
        .is_err()
    );
    assert!(
        decode_account_pq_seed_payload(&format!(
            r#"{{"v":1,"to":"{}","seed":"{}"}}"#,
            "AA".repeat(32),
            "bb".repeat(32)
        ))
        .is_err()
    );
}

#[test]
fn p1_5_small_state_crdt_merge_and_wire_constants() {
    assert_eq!(SMALL_STATE_BROADCAST_REQUEST_JSON, r#"{"v":1}"#);

    let cur_read = StoredSmallStateItem {
        chat: "aa".repeat(32),
        item: "read".to_string(),
        version: 10,
        change_id: "01".repeat(16),
        encoded_value: r#"{"at":1000,"id":"aa"}"#.to_string(),
        owed: false,
    };
    let newer_read = StoredSmallStateItem {
        encoded_value: r#"{"at":1005,"id":"01"}"#.to_string(),
        version: 1, // read merges monotonically by (at, id), ignoring smaller version
        ..cur_read.clone()
    };
    let older_read = StoredSmallStateItem {
        encoded_value: r#"{"at":999,"id":"ff"}"#.to_string(),
        version: 99,
        ..cur_read.clone()
    };
    assert!(small_state_item_wins(&cur_read, &newer_read));
    assert!(!small_state_item_wins(&cur_read, &older_read));

    let cur_pin = StoredSmallStateItem {
        chat: "aa".repeat(32),
        item: "pin".to_string(),
        version: 5,
        change_id: "10".repeat(16),
        encoded_value: "false".to_string(),
        owed: false,
    };
    let tie_higher_id = StoredSmallStateItem {
        change_id: "20".repeat(16),
        encoded_value: "true".to_string(),
        ..cur_pin.clone()
    };
    assert!(small_state_item_wins(&cur_pin, &tie_higher_id));
    assert!(!small_state_item_wins(&tie_higher_id, &cur_pin));
}

#[test]
fn p2_5_update_group_blossom_endpoints_validates_and_stages_commit() {
    let now = 1_745_000_000u64;
    let alice_keys = Keys::generate();
    let mut alice = init_ready_session(&alice_keys, now);
    let created = alice
        .create_group(
            "Solo".to_string(),
            String::new(),
            vec!["wss://relay.example.com".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            Vec::new(),
            now + 1,
        )
        .expect("create solo group");
    let gid = created.summary.mls_group_id_hex;

    // Non-HTTPS or private-IP Blossom endpoints must be rejected.
    assert!(
        alice
            .stage_update_group_metadata_with_blossom(
                &gid,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(vec!["http://insecure.example.com".to_string()]),
                false,
                now + 2,
            )
            .is_err()
    );
    assert!(
        alice
            .stage_update_group_metadata_with_blossom(
                &gid,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(vec!["https://127.0.0.1".to_string()]),
                false,
                now + 2,
            )
            .is_err()
    );

    // Valid public HTTPS endpoints stage a clean 0x800b commit.
    let staged = alice
        .stage_update_group_metadata_with_blossom(
            &gid,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(vec!["https://blossom.example.org/".to_string()]),
            false,
            now + 3,
        )
        .expect("stage valid 0x800b endpoints");
    assert!(staged.commit_event.is_some());
}
