//! Browser conformance suite for the wasm IndexedDB `WalletDatabase`.
//!
//! Runs the same cdk-common harness functions as the redb suite
//! (`database_conformance.rs`) against `IndexedDbDatabase` inside a real
//! browser (`cargo test --target wasm32-unknown-unknown`; the runner is
//! registered in `.cargo/config.toml`, CI drives it in a headless chromium).
//! This is the gate that proves the IndexedDB saga/transaction/reservation
//! implementation before recovery flows depend on it — the implementation is
//! browser-bound, so compilation alone never exercised it before.
//!
//! Every case opens a uniquely-named database (harness fixtures use fixed
//! IDs) and deletes it afterwards, so cases cannot leak state even though
//! IndexedDB persists between test runs.

#![cfg(all(test, target_arch = "wasm32", feature = "web", not(feature = "native")))]

use cdk_common::database::wallet::test;
use indexed_db_futures::database::Database;
use wasm_bindgen_test::wasm_bindgen_test;

use crate::stores::indexeddb_database::IndexedDbDatabase;

async fn fresh_db(tag: &str) -> (IndexedDbDatabase, String) {
    let name = format!("cashu-conf-{}-{}", tag, uuid::Uuid::new_v4());
    let db = IndexedDbDatabase::new_with_name(&name)
        .await
        .expect("open fresh IndexedDB wallet database");
    (db, name)
}

/// Best-effort `deleteDatabase` after closing the connection — a failure
/// here never fails a case (unique names make leftovers inert).
async fn cleanup(db: IndexedDbDatabase, name: &str) {
    db.close();
    if let Ok(req) = Database::delete_by_name(name) {
        let _ = req.await;
    }
}

/// Run one harness function against a fresh database.
macro_rules! conformance {
    ($tag:literal, $fn_name:path) => {{
        let (db, name) = fresh_db($tag).await;
        $fn_name(db.clone()).await;
        cleanup(db, &name).await;
    }};
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_mints_and_keysets() {
    conformance!("mint_add_get", test::add_and_get_mint);
    conformance!("mint_no_info", test::add_mint_without_info);
    conformance!("mint_remove", test::remove_mint);
    conformance!("mint_update_url", test::update_mint_url);
    conformance!("keysets", test::add_and_get_keysets);
    conformance!("keyset_in_txn", test::get_keyset_by_id_in_transaction);
    conformance!("keys_add_get", test::add_and_get_keys);
    conformance!("keys_in_txn", test::get_keys_in_transaction);
    conformance!("keys_remove", test::remove_keys);
    conformance!("keyset_counter", test::increment_keyset_counter);
    conformance!("keyset_counter_isolation", test::keyset_counter_isolation);
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_derivation_counters() {
    // cdk 0.18 additions backing IndexedDB schema v9
    conformance!("derivation_counter", test::increment_derivation_counter);
    conformance!(
        "derivation_counter_independent",
        test::derivation_counters_are_independent
    );
    conformance!(
        "derivation_counter_atomic",
        test::derivation_counter_is_atomic
    );
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_quotes() {
    conformance!("mint_quote", test::add_and_get_mint_quote);
    conformance!("mint_quote_txn", test::get_mint_quote_in_transaction);
    conformance!("mint_quote_rm", test::remove_mint_quote);
    conformance!("mint_quote_lock", test::add_mint_quote_optimistic_locking);
    conformance!("melt_quote", test::add_and_get_melt_quote);
    conformance!("melt_quote_txn", test::get_melt_quote_in_transaction);
    conformance!("melt_quote_rm", test::remove_melt_quote);
    conformance!("melt_quote_lock", test::add_melt_quote_optimistic_locking);
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_proofs_and_balance() {
    conformance!("proofs_add_get", test::add_and_get_proofs);
    conformance!("proofs_txn", test::get_proofs_in_transaction);
    conformance!("proofs_update", test::update_proofs);
    conformance!("proofs_state", test::update_proofs_state);
    conformance!("proofs_by_unit", test::filter_proofs_by_unit);
    conformance!("proofs_by_state", test::filter_proofs_by_state);
    conformance!("balance", test::get_balance);
    conformance!("balance_by_state", test::get_balance_by_state);
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_reservations() {
    conformance!("reserve", test::reserve_proofs);
    conformance!("release", test::release_proofs);
    conformance!("reserved_get", test::get_reserved_proofs);
    conformance!("reserve_twice", test::reserve_proofs_already_reserved);
    conformance!(
        "release_proofs_preserves_spent",
        test::release_proofs_preserves_spent
    );
    conformance!("reserve_proofs_atomic", test::reserve_proofs_is_atomic);
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_transactions_and_kv() {
    conformance!("txn_add_get", test::add_and_get_transaction);
    conformance!("txn_list", test::list_transactions);
    conformance!("txn_by_mint", test::filter_transactions_by_mint);
    conformance!("txn_rm", test::remove_transaction);
    conformance!("transaction_status_update", test::update_transaction_status);
    conformance!(
        "same_proofs_different_sagas",
        test::same_proofs_in_different_sagas
    );
    conformance!("kv_write_read", test::kvstore_write_and_read);
    conformance!("kv_list", test::kvstore_list);
    conformance!("kv_update", test::kvstore_update);
    conformance!("kv_remove", test::kvstore_remove);
    conformance!("kv_namespace", test::kvstore_namespace_isolation);
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_p2pk_keys() {
    conformance!("p2pk_add_get", test::add_and_get_p2pk_key);
    conformance!("p2pk_list_empty", test::list_p2pk_keys_empty);
    conformance!("p2pk_list_multi", test::list_p2pk_keys_multiple);
    conformance!("p2pk_latest_empty", test::latest_p2pk_empty);
    // `latest_p2pk_with_keys` (native-only) sleeps for 1s via
    // `tokio::time::sleep` to order `created_time` stamps — tokio's clock
    // always panics on wasm32-unknown-unknown (std Instant is unimplemented
    // there, and no feature swaps it). Upstream keeps the p2pk tests out of
    // their default macro list too; the store logic stays covered by the
    // add/get/list/latest-empty cases plus the full native redb run.
}

#[wasm_bindgen_test]
async fn indexeddb_conformance_sagas() {
    conformance!("saga_add_get", test::add_and_get_saga);
    conformance!("saga_lock", test::update_saga_optimistic_locking);
    conformance!("saga_delete", test::delete_saga);
    conformance!("sagas_incomplete", test::get_incomplete_sagas);
}

#[wasm_bindgen_test]
async fn indexeddb_parity_regressions() {
    use bitcoin::bip32::DerivationPath;
    use cdk_common::common::ProofInfo;
    use cdk_common::database::WalletDatabase;
    use cdk_common::mint_url::MintUrl;
    use cdk_common::nut00::KnownMethod;
    use cdk_common::nuts::{
        CurrencyUnit, Id, KeySet, Keys, MeltQuoteState, PaymentMethod, Proof, SecretKey,
        SpendingConditions, State,
    };
    use cdk_common::secret::Secret;
    use cdk_common::wallet::{
        MeltQuote, MintQuote, OperationData, SendOperationData, SendSagaState, WalletSaga,
        WalletSagaState,
    };
    use cdk_common::Amount;
    use std::collections::BTreeMap;
    use std::str::FromStr;

    let (db, name) = fresh_db("parity_regressions").await;
    let mint: MintUrl = "https://mint.example".parse().unwrap();
    let ks_id = Id::from_str("009a1f293253e41e").unwrap();

    // 1. `get_proofs(..., Some(vec![]))` must return bearer-only proofs (parity with cdk-redb)
    let bearer_proof = Proof::new(
        Amount::from(64),
        ks_id,
        Secret::generate(),
        SecretKey::generate().public_key(),
    );
    let p2pk_pk = SecretKey::generate().public_key();
    let p2pk_cond = SpendingConditions::new_p2pk(p2pk_pk, None);
    let p2pk_proof = Proof::new(
        Amount::from(32),
        ks_id,
        Secret::try_from(p2pk_cond.clone()).unwrap(),
        SecretKey::generate().public_key(),
    );
    let bearer_info =
        ProofInfo::new(bearer_proof, mint.clone(), State::Unspent, CurrencyUnit::Sat).unwrap();
    let p2pk_info =
        ProofInfo::new(p2pk_proof, mint.clone(), State::Unspent, CurrencyUnit::Sat).unwrap();
    db.update_proofs(vec![bearer_info.clone(), p2pk_info.clone()], vec![])
        .await
        .expect("insert proofs");

    let bearer_only = db
        .get_proofs(
            Some(mint.clone()),
            Some(CurrencyUnit::Sat),
            Some(vec![State::Unspent]),
            Some(vec![]),
        )
        .await
        .expect("get bearer proofs");
    assert_eq!(bearer_only.len(), 1);
    assert_eq!(bearer_only[0].y, bearer_info.y);

    let p2pk_only = db
        .get_proofs(
            Some(mint.clone()),
            Some(CurrencyUnit::Sat),
            Some(vec![State::Unspent]),
            Some(vec![p2pk_cond]),
        )
        .await
        .expect("get p2pk proofs");
    assert_eq!(p2pk_only.len(), 1);
    assert_eq!(p2pk_only[0].y, p2pk_info.y);

    // 2. `latest_p2pk` tie-breaks by `derivation_index` even within the same second
    let pk0 = SecretKey::generate().public_key();
    let pk1 = SecretKey::generate().public_key();
    db.add_p2pk_key(&pk0, DerivationPath::from_str("m/129372'/0'/0'/0").unwrap(), 0)
        .await
        .unwrap();
    db.add_p2pk_key(&pk1, DerivationPath::from_str("m/129372'/0'/0'/1").unwrap(), 1)
        .await
        .unwrap();
    let latest = db.latest_p2pk().await.unwrap().expect("latest p2pk");
    assert_eq!(latest.derivation_index, 1);
    assert_eq!(latest.pubkey, pk1);

    // 3. Corrupt counters must error instead of silently resetting to 0
    db.put_corrupt_counter_for_test(false, &ks_id.to_string())
        .await
        .unwrap();
    assert!(db.increment_keyset_counter(&ks_id, 1).await.is_err());
    db.put_corrupt_counter_for_test(true, "p2pk").await.unwrap();
    assert!(db.increment_derivation_counter("p2pk", 1).await.is_err());

    // 4. `add_keys` must reject a keyset whose ID does not verify against its keys
    let mut key_map = BTreeMap::new();
    key_map.insert(Amount::from(1), SecretKey::generate().public_key());
    let bad_keyset = KeySet {
        id: ks_id,
        unit: CurrencyUnit::Sat,
        active: Some(true),
        keys: Keys::new(key_map),
        input_fee_ppk: 0,
        final_expiry: None,
    };
    assert!(db.add_keys(bad_keyset).await.is_err());

    // 5. `get_unissued_mint_quotes` retains NUT-30 on-chain and partially-issued BOLT11 quotes
    let mut onchain_quote = MintQuote::new(
        "onchain-q".to_string(),
        mint.clone(),
        PaymentMethod::Known(KnownMethod::Onchain),
        Some(Amount::from(1000)),
        CurrencyUnit::Sat,
        "bc1qexample".to_string(),
        0,
        None,
    );
    onchain_quote.amount_paid = Amount::from(1000);
    onchain_quote.amount_issued = Amount::from(1000);
    db.add_mint_quote(onchain_quote).await.unwrap();

    let mut partial_bolt11 = MintQuote::new(
        "partial-b11".to_string(),
        mint.clone(),
        PaymentMethod::BOLT11,
        Some(Amount::from(1000)),
        CurrencyUnit::Sat,
        "lnbc1000".to_string(),
        0,
        None,
    );
    partial_bolt11.amount_paid = Amount::from(1000);
    partial_bolt11.amount_issued = Amount::from(400);
    db.add_mint_quote(partial_bolt11).await.unwrap();

    let unissued = db.get_unissued_mint_quotes().await.unwrap();
    assert!(unissued.iter().any(|q| q.id == "onchain-q"));
    assert!(unissued.iter().any(|q| q.id == "partial-b11"));

    // 6. `add_melt_quote` preserves `payment_proof` when an update omits it (CDK PR #2831)
    let mut melt_q = MeltQuote {
        id: "melt-q".to_string(),
        mint_url: Some(mint.clone()),
        unit: CurrencyUnit::Sat,
        amount: Amount::from(100),
        request: "lnbc100".to_string(),
        fee_reserve: Amount::from(5),
        state: MeltQuoteState::Paid,
        expiry: 0,
        payment_proof: Some("deadbeef".to_string()),
        payment_method: PaymentMethod::BOLT11,
        used_by_operation: None,
        version: 0,
        fee_index: None,
        estimated_blocks: None,
    };
    db.add_melt_quote(melt_q.clone()).await.unwrap();
    melt_q.payment_proof = None;
    db.add_melt_quote(melt_q).await.unwrap();
    let stored_melt = db.get_melt_quote("melt-q").await.unwrap().unwrap();
    assert_eq!(stored_melt.payment_proof.as_deref(), Some("deadbeef"));

    // 7. `update_mint_url` migrates `STORE_SAGAS`
    let saga_id = uuid::Uuid::new_v4();
    let saga = WalletSaga::new(
        saga_id,
        WalletSagaState::Send(SendSagaState::ProofsReserved),
        Amount::from(64),
        mint.clone(),
        CurrencyUnit::Sat,
        OperationData::Send(SendOperationData {
            amount: Amount::from(64),
            memo: None,
            counter_start: None,
            counter_end: None,
            token: None,
            proofs: None,
        }),
    );
    db.add_saga(saga).await.unwrap();
    let renamed_mint: MintUrl = "https://mint-renamed.example".parse().unwrap();
    db.update_mint_url(mint.clone(), renamed_mint.clone())
        .await
        .unwrap();
    let migrated_saga = db.get_saga(&saga_id).await.unwrap().unwrap();
    assert_eq!(migrated_saga.mint_url, renamed_mint);

    cleanup(db, &name).await;
}
