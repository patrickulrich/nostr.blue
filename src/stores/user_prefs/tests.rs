//! Wire-format + merge-helper tests for the unified preference blobs.
//!
//! Validates pinned-chatroom sync properties and a whole-blob round-trip.

use nostr::key::Keys;
use nostr::nips::nip44::{self, Version};

use crate::stores::user_prefs::blob::UserPrefsBlob;
#[cfg(feature = "mostro")]
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
use crate::stores::user_prefs::{MAX_RECENT_TRADES, PREFS_D_TAG};

// ─── Whole-blob round-trip ──────────────────────────────────────────────

#[test]
fn user_prefs_blob_round_trip() {
    let blob = UserPrefsBlob {
        version: 1,
        settings: crate::stores::ui::settings_store::AppSettings::default(),
        sidebar: crate::stores::ui::sidebar_store::SidebarPreferencesData::default(),
        reactions: vec![],
        ai_credentials: Default::default(),
        notifications_checked_at: 1700000000,
        cashu_terms_accepted: Some(1),
        p2p_terms_accepted: Some(3),
        mostro_mnemonic: None,
        ..Default::default()
    };
    let json = serde_json::to_string(&blob).expect("serialize");
    let decoded: UserPrefsBlob = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(blob, decoded);
}

#[test]
fn mostro_mnemonic_survives_blob_round_trip() {
    // The mnemonic is backed up in the main blob so the Mostro identity
    // survives a localStorage wipe and syncs across devices. Verify it
    // round-trips through serde (it's encrypted at the blob level by the
    // main signer, so this is the plaintext-within-blob serialization).
    let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let blob = UserPrefsBlob {
        mostro_mnemonic: Some(crate::utils::zeroize_string::ZeroizeString::from(mnemonic)),
        ..Default::default()
    };
    let json = serde_json::to_string(&blob).expect("serialize");
    let decoded: UserPrefsBlob = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.mostro_mnemonic.as_deref(), Some(mnemonic));
}

#[test]
fn mostro_mnemonic_defaults_none_for_legacy_blobs() {
    // Forward compat: a blob written before the mnemonic field existed
    // (missing the field) must deserialize with mostro_mnemonic = None.
    // Build a full valid blob, serialize, strip the field, re-deserialize.
    let blob = UserPrefsBlob::default();
    let json = serde_json::to_string(&blob).expect("serialize");
    let stripped = json.replace("\"mostro_mnemonic\":null,", "");
    // Sanity: the field really was removed.
    assert!(!stripped.contains("mostro_mnemonic"));
    let decoded: UserPrefsBlob = serde_json::from_str(&stripped).expect("deserialize legacy");
    assert_eq!(decoded.mostro_mnemonic, None);
}

#[cfg(feature = "mostro")]
#[test]
fn mostro_prefs_blob_round_trip() {
    let blob = MostroPrefsBlob {
        version: 1,
        settings: crate::stores::ui::p2p_settings::MostroSettings::default(),
        node_config: None,
        recent_trades: vec![],
        archive_cursor: None,
        creation_ledger: vec![],
        notifications: vec![],
        identity_epoch: 0,
        identity_epoch_seq: 0,
        last_trade_index: 0,
        node_config_cleared: false,
    };
    let json = serde_json::to_string(&blob).expect("serialize");
    let decoded: MostroPrefsBlob = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(blob, decoded);
}

// ─── Forward-compat: missing fields default ─────────────────────────────

#[test]
fn empty_json_defaults_all_fields() {
    // A `{}` blob (written before any fields existed) should parse with
    // all defaults.
    let decoded: UserPrefsBlob = serde_json::from_str("{}").expect("empty blob should parse");
    assert_eq!(decoded.version, 1);
    assert_eq!(decoded.notifications_checked_at, 0);
    assert!(decoded.cashu_terms_accepted.is_none());
    assert!(decoded.p2p_terms_accepted.is_none());
}

#[test]
fn blob_missing_version_defaults_to_v1() {
    // If the `version` field is absent, it defaults to 1.
    let json = r#"{"notifications_checked_at": 42}"#;
    let decoded: UserPrefsBlob = serde_json::from_str(json).expect("partial blob should parse");
    assert_eq!(decoded.version, 1);
    assert_eq!(decoded.notifications_checked_at, 42);
}

// ─── NIP-44 encrypt/decrypt round-trip ──────────────────────────────────

#[test]
fn nip44_encrypt_decrypt_round_trip() {
    let keys = Keys::generate();
    let sk = keys.secret_key();
    let pk = keys.public_key();
    let blob = UserPrefsBlob::default();
    let json = serde_json::to_string(&blob).expect("serialize");

    let encrypted = nip44::encrypt(sk, &pk, json.as_bytes(), Version::V2).expect("encrypt");

    // The ciphertext must NOT contain the plaintext.
    assert!(!encrypted.contains("nostr.blue"));
    assert!(!encrypted.contains("notifications_checked_at"));

    // Round-trip: decrypt should recover the blob.
    let plaintext = nip44::decrypt(sk, &pk, &encrypted).expect("decrypt");
    let recovered: UserPrefsBlob = serde_json::from_str(&plaintext).expect("parse");
    assert_eq!(blob, recovered);
}

#[test]
fn legacy_plaintext_still_parses() {
    // Events published before encryption was added are plaintext JSON.
    let blob = UserPrefsBlob::default();
    let plaintext = serde_json::to_string(&blob).expect("serialize");

    // Simulate decrypt-from-self-or-legacy on plaintext content.
    // The NIP-44 decrypt will fail (it's not base64 ciphertext), so the
    // legacy fallback should parse the plaintext JSON directly.
    let keys = Keys::generate();
    let result: Result<UserPrefsBlob, String> = match nip44::decrypt(
        keys.secret_key(),
        &keys.public_key(),
        &plaintext,
    ) {
        Ok(_) => Err("Should have failed NIP-44 on plaintext".to_string()),
        Err(_) => serde_json::from_str::<UserPrefsBlob>(&plaintext)
            .map_err(|e| format!("plaintext parse: {e}")),
    };
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), blob);
}

#[test]
fn wrong_key_cannot_decrypt() {
    let keys_a = Keys::generate();
    let keys_b = Keys::generate();
    let json = r#"{"version":1}"#;
    let encrypted = nip44::encrypt(
        keys_a.secret_key(),
        &keys_a.public_key(),
        json.as_bytes(),
        Version::V2,
    )
    .expect("encrypt");

    // Decrypt with keys_b should fail.
    let result = nip44::decrypt(keys_b.secret_key(), &keys_b.public_key(), &encrypted);
    assert!(result.is_err(), "decryption with wrong key must fail");
}

// ─── Trade bounding + merge ─────────────────────────────────────────────

/// Create a Trade with the given order_id and updated_at, using serde
/// default for all other fields (Trade has `#[serde(default)]` on all fields).
#[cfg(feature = "mostro")]
fn test_trade(order_id: &str, updated_at: i64) -> crate::stores::mostro::trade_store::Trade {
    let d_tag = format!("d-{order_id}");
    let json = format!(
        r#"{{"order_id":"{order_id}","d_tag":"{d_tag}","maker_pubkey":"abc","role":"maker","kind":"sell","fiat_amount":"100","fiat_code":"USD","premium":0.0,"payment_methods":["SEPA"],"status":"pending","created_at":0,"updated_at":{updated_at}}}"#
    );
    serde_json::from_str(&json).unwrap_or_else(|e| panic!("test_trade serde: {e}"))
}

#[cfg(feature = "mostro")]
#[test]
fn bound_trades_keeps_newest_50() {
    let mut blob = MostroPrefsBlob::default();
    for i in 0..60i64 {
        blob.recent_trades.push(test_trade(&format!("order-{i}"), i));
    }
    let spillover = blob.bound_trades();
    assert_eq!(blob.recent_trades.len(), MAX_RECENT_TRADES);
    assert_eq!(spillover.len(), 10);
    // The newest (i=59) should be at index 0 (descending sort).
    assert_eq!(blob.recent_trades[0].order_id, "order-59");
    // The oldest (i=0) should be in the spillover.
    assert_eq!(spillover.last().unwrap().order_id, "order-0");
}

#[cfg(feature = "mostro")]
#[test]
fn merge_trades_unions_by_order_id() {
    use crate::stores::mostro::trade_store::Trade;
    let local: Vec<Trade> = vec![
        test_trade("A", 100),
        test_trade("B", 200),
    ];
    let remote: Vec<Trade> = vec![
        test_trade("B", 300),
        test_trade("C", 50),
    ];
    let merged = MostroPrefsBlob::merge_trades(&local, &remote);
    // Union: A, B, C
    assert_eq!(merged.len(), 3);
    // B should have the remote (newer) updated_at.
    let b = merged.iter().find(|t| t.order_id == "B").unwrap();
    assert_eq!(b.updated_at, 300);
}

#[cfg(feature = "mostro")]
#[test]
fn bound_trades_prioritizes_active_disputes_and_unpaid_bonds_over_newer_terminal_trades() {
    use crate::stores::mostro::trade_store::TradeStatus;
    let mut blob = MostroPrefsBlob::default();
    let mut old_dispute = test_trade("old-dispute", 10);
    old_dispute.status = TradeStatus::Dispute;
    let mut old_bond_claim = test_trade("old-bond", 20);
    old_bond_claim.status = TradeStatus::CanceledByAdmin;
    old_bond_claim.needs_bond_payout = true;
    old_bond_claim.bond_payout_accepted = true;
    old_bond_claim.bond_payout_completed = false;
    old_bond_claim.bond_payout_deadline = Some(2_000_000_000);
    blob.recent_trades.push(old_dispute);
    blob.recent_trades.push(old_bond_claim);

    for i in 100..155i64 {
        let mut t = test_trade(&format!("done-{i}"), i);
        t.status = TradeStatus::Success;
        blob.recent_trades.push(t);
    }

    let spillover = blob.bound_trades_at(1_700_000_000);
    assert_eq!(blob.recent_trades.len(), MAX_RECENT_TRADES);
    assert_eq!(spillover.len(), 7);
    assert!(
        blob.recent_trades.iter().any(|t| t.order_id == "old-dispute"),
        "old open dispute must never be evicted by newer completed trades"
    );
    assert!(
        blob.recent_trades.iter().any(|t| t.order_id == "old-bond"),
        "unsettled slashed-bond payout claim must never be evicted by newer completed trades"
    );
}

#[cfg(feature = "mostro")]
#[test]
fn merge_trades_preserves_cashu_escrow_and_payout_proof_when_remote_is_newer() {
    use crate::stores::mostro::trade_store::PayoutProofRecord;
    let mut local = test_trade("order-cashu", 100);
    local.cashu_escrow_token = Some("cashuBlocal-locked-token".to_string());
    local.cashu_pm_signatures = vec!["sig1".to_string()];
    local.cashu_mint_url = Some("https://mint.example.com".to_string());
    local.daemon_relays = vec!["wss://relay.mostro.network".to_string()];
    local.payout_proof = Some(PayoutProofRecord {
        payment_request: "lnbc500u1test".to_string(),
        preimage: "aa".repeat(32),
        amount: 50_000,
    });
    local.bond_payout_completed = true;

    let remote = test_trade("order-cashu", 500);
    let merged = MostroPrefsBlob::merge_trades(&[local], &[remote]);
    assert_eq!(merged.len(), 1);
    let m = &merged[0];
    assert_eq!(m.cashu_escrow_token.as_deref(), Some("cashuBlocal-locked-token"));
    assert_eq!(m.cashu_pm_signatures, vec!["sig1".to_string()]);
    assert_eq!(m.cashu_mint_url.as_deref(), Some("https://mint.example.com"));
    assert_eq!(m.daemon_relays, vec!["wss://relay.mostro.network".to_string()]);
    assert!(m.payout_proof.is_some());
    assert!(m.bond_payout_completed);
}

// ─── d-tag constants ────────────────────────────────────────────────────

#[test]
fn d_tag_constants_are_stable() {
    // These values MUST NOT change — they are the wire-format identifier
    // that relays use to group replaceable events.
    assert_eq!(PREFS_D_TAG, "nostr.blue/prefs");
    assert_eq!(
        crate::stores::user_prefs::MOSTRO_PREFS_D_TAG,
        "nostr.blue/p2p"
    );
    assert_eq!(MAX_RECENT_TRADES, 50);
}

#[test]
fn user_prefs_blob_migrates_legacy_wallet_ids_to_wallet_hub_on_roundtrip() {
    let legacy_json = r#"{
        "version": 1,
        "sidebar": {
            "items_order": ["home", "wallet", "explore", "spark_wallet", "bch_wallet"],
            "items_per_page": 8,
            "version": 2
        },
        "fast_pass": {
            "items": ["photos", "wallet", "music", "cashu"],
            "max_slots": 8
        }
    }"#;
    let mut blob: UserPrefsBlob =
        serde_json::from_str(legacy_json).expect("legacy UserPrefsBlob deserializes");
    assert_eq!(
        blob.sidebar.items_order[1],
        crate::stores::ui::sidebar_store::SidebarItem::WalletHub
    );
    blob.sidebar = blob.sidebar.migrate_to_latest();
    blob.fast_pass = blob.fast_pass.migrate_legacy_ids();

    assert_eq!(blob.sidebar.version, crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION);
    assert_eq!(blob.fast_pass.items, vec!["photos", "wallet_hub", "music"]);
    let reserialized = serde_json::to_string(&blob).expect("serialize migrated blob");
    assert!(!reserialized.contains("\"wallet\""));
    assert!(!reserialized.contains("\"cashu\""));
    assert!(reserialized.contains("\"wallet_hub\""));
}
