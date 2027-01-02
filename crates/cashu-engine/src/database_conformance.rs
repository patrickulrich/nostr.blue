//! WalletDatabase conformance suite (cdk-common's public test harness).
//!
//! Runs the generic conformance functions from
//! `cdk_common::database::wallet::test` against **`PreservingRedbDatabase`**
//! (wrapping `cdk-redb`) — the exact backend desktop & FOSS Android wallets
//! persist ecash to (`wallet.redb`). The harness helpers
//! use fixed test IDs, so every function gets a fresh database (matching
//! how cdk's own CI drives the suite). The custom wasm IndexedDB backend
//! (`crate::stores::indexeddb_database`) is browser-bound by design (its
//! native stub errors loudly on every method), so running the same harness
//! against it requires a wasm/browser test runner — tracked as separate
//! infrastructure, not smuggled in here.
//!
//! Runs under `cargo test --no-default-features --features desktop`
//! (the CI native test pass); `cashu_native` gates the cdk-redb dependency.
//! cdk-common's `test` feature (the harness module gate) comes from our
//! `[dev-dependencies]` — cdk-redb stopped leaking it as a regular dep in
//! 0.18. All 56 harness functions are driven directly (the upstream
//! `wallet_db_test!` macro list covers 51 of them).

async fn fresh_db(tag: &str) -> (crate::localstore::PreservingRedbDatabase, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "nostrblue-conf-{tag}-{}.redb",
        uuid::Uuid::new_v4()
    ));
    let raw = cdk_redb::WalletRedbDatabase::new(&path).expect("open redb wallet database");
    (crate::localstore::PreservingRedbDatabase::new(raw), path)
}

fn cleanup(path: std::path::PathBuf) {
    if let Err(e) = std::fs::remove_file(&path) {
        // Best-effort cleanup of the temp database.
        log::debug!("conformance cleanup: {e}");
    }
}

/// Run one harness function against a fresh database.
macro_rules! conformance {
    ($tag:literal, $fn_name:path) => {{
        let (db, path) = fresh_db($tag).await;
        $fn_name(db).await;
        cleanup(path);
    }};
}

#[tokio::test]
async fn redb_passes_wallet_database_conformance() {
    use cdk_common::database::wallet::test;

    // Mints
    conformance!("mint_add_get", test::add_and_get_mint);
    conformance!("mint_no_info", test::add_mint_without_info);
    conformance!("mint_remove", test::remove_mint);
    conformance!("mint_update_url", test::update_mint_url);
    // Keysets & keys
    conformance!("keysets", test::add_and_get_keysets);
    conformance!("keyset_in_txn", test::get_keyset_by_id_in_transaction);
    conformance!("keys_add_get", test::add_and_get_keys);
    conformance!("keys_in_txn", test::get_keys_in_transaction);
    conformance!("keys_remove", test::remove_keys);
    conformance!("keyset_counter", test::increment_keyset_counter);
    conformance!("keyset_counter_isolation", test::keyset_counter_isolation);
    // Derivation counters (cdk 0.18; IndexedDB schema v9)
    conformance!(
        "derivation_counter",
        test::increment_derivation_counter
    );
    conformance!(
        "derivation_counter_independent",
        test::derivation_counters_are_independent
    );
    conformance!(
        "derivation_counter_atomic",
        test::derivation_counter_is_atomic
    );
    // Mint quotes
    conformance!("mint_quote", test::add_and_get_mint_quote);
    conformance!("mint_quote_txn", test::get_mint_quote_in_transaction);
    conformance!("mint_quote_rm", test::remove_mint_quote);
    conformance!(
        "mint_quote_lock",
        test::add_mint_quote_optimistic_locking
    );
    // Melt quotes
    conformance!("melt_quote", test::add_and_get_melt_quote);
    conformance!("melt_quote_txn", test::get_melt_quote_in_transaction);
    conformance!("melt_quote_rm", test::remove_melt_quote);
    conformance!(
        "melt_quote_lock",
        test::add_melt_quote_optimistic_locking
    );
    // Proofs
    conformance!("proofs_add_get", test::add_and_get_proofs);
    conformance!("proofs_txn", test::get_proofs_in_transaction);
    conformance!("proofs_update", test::update_proofs);
    conformance!("proofs_state", test::update_proofs_state);
    conformance!("proofs_by_unit", test::filter_proofs_by_unit);
    conformance!("proofs_by_state", test::filter_proofs_by_state);
    conformance!("balance", test::get_balance);
    conformance!("balance_by_state", test::get_balance_by_state);
    conformance!("reserve", test::reserve_proofs);
    conformance!("release", test::release_proofs);
    conformance!("reserved_get", test::get_reserved_proofs);
    conformance!(
        "reserve_twice",
        test::reserve_proofs_already_reserved
    );
    // Transactions
    conformance!("txn_add_get", test::add_and_get_transaction);
    conformance!("txn_list", test::list_transactions);
    conformance!("txn_by_mint", test::filter_transactions_by_mint);
    conformance!("txn_rm", test::remove_transaction);
    // Generic KV store
    conformance!("kv_write_read", test::kvstore_write_and_read);
    conformance!("kv_list", test::kvstore_list);
    conformance!("kv_update", test::kvstore_update);
    conformance!("kv_remove", test::kvstore_remove);
    conformance!("kv_namespace", test::kvstore_namespace_isolation);
    // P2PK signing keys
    conformance!("p2pk_add_get", test::add_and_get_p2pk_key);
    conformance!("p2pk_list_empty", test::list_p2pk_keys_empty);
    conformance!(
        "p2pk_list_multi",
        test::list_p2pk_keys_multiple
    );
    conformance!("p2pk_latest_empty", test::latest_p2pk_empty);
    conformance!("p2pk_latest", test::latest_p2pk_with_keys);
    // Wallet sagas
    conformance!("saga_add_get", test::add_and_get_saga);
    conformance!("saga_lock", test::update_saga_optimistic_locking);
    conformance!("saga_delete", test::delete_saga);
    conformance!("sagas_incomplete", test::get_incomplete_sagas);
    // Transaction lifecycle & proof reservations (cdk 0.18)
    conformance!(
        "transaction_status_update",
        test::update_transaction_status
    );
    conformance!(
        "same_proofs_different_sagas",
        test::same_proofs_in_different_sagas
    );
    conformance!(
        "release_proofs_preserves_spent",
        test::release_proofs_preserves_spent
    );
    conformance!(
        "reserve_proofs_atomic",
        test::reserve_proofs_is_atomic
    );
}

#[tokio::test]
async fn preserving_redb_melt_quote_preserves_payment_proof_and_optimistic_locking() {
    use cdk_common::database::{self, WalletDatabase};
    use cdk_common::mint_url::MintUrl;
    use cdk_common::nuts::{CurrencyUnit, MeltQuoteState, PaymentMethod};
    use cdk_common::wallet::MeltQuote;
    use cdk_common::Amount;

    let (db, path) = fresh_db("preserving_melt_proof").await;
    let mint: MintUrl = "https://mint.example".parse().unwrap();
    let proof_a = "aa".repeat(32);
    let proof_b = "bb".repeat(32);
    let proof_c = "cc".repeat(32);

    let mut quote = MeltQuote {
        id: "melt-preserve-1".to_string(),
        mint_url: Some(mint),
        unit: CurrencyUnit::Sat,
        amount: Amount::from(500),
        request: "lnbc500n1test".to_string(),
        fee_reserve: Amount::from(10),
        state: MeltQuoteState::Paid,
        expiry: 0,
        payment_proof: Some(proof_a.clone()),
        payment_method: PaymentMethod::BOLT11,
        used_by_operation: None,
        version: 0,
        fee_index: None,
        estimated_blocks: None,
    };

    // Initial insert stores version 0 with payment_proof.
    db.add_melt_quote(quote.clone()).await.unwrap();
    let stored = db.get_melt_quote(&quote.id).await.unwrap().unwrap();
    assert_eq!(stored.version, 0);
    assert_eq!(stored.payment_proof.as_deref(), Some(proof_a.as_str()));

    // (a) Update with payment_proof: None and matching version 0 preserves existing payment_proof
    //     and increments version to 1.
    quote.payment_proof = None;
    quote.version = 0;
    db.add_melt_quote(quote.clone()).await.unwrap();
    let after_none = db.get_melt_quote(&quote.id).await.unwrap().unwrap();
    assert_eq!(after_none.version, 1);
    assert_eq!(after_none.payment_proof.as_deref(), Some(proof_a.as_str()));

    // (b) Stale version (0 != 1) still fails with ConcurrentUpdate and leaves DB intact.
    let mut stale = quote.clone();
    stale.version = 0;
    stale.payment_proof = None;
    assert!(matches!(
        db.add_melt_quote(stale).await,
        Err(database::Error::ConcurrentUpdate)
    ));
    let mut stale_overwrite = quote.clone();
    stale_overwrite.version = 0;
    stale_overwrite.payment_proof = Some(proof_b);
    assert!(matches!(
        db.add_melt_quote(stale_overwrite).await,
        Err(database::Error::ConcurrentUpdate)
    ));
    let after_stale = db.get_melt_quote(&quote.id).await.unwrap().unwrap();
    assert_eq!(after_stale.version, 1);
    assert_eq!(after_stale.payment_proof.as_deref(), Some(proof_a.as_str()));

    // (c) Explicit Some(new_proof) with matching version 1 overwrites cleanly and bumps version to 2.
    let mut overwrite = after_stale;
    overwrite.payment_proof = Some(proof_c.clone());
    db.add_melt_quote(overwrite).await.unwrap();
    let after_overwrite = db.get_melt_quote(&quote.id).await.unwrap().unwrap();
    assert_eq!(after_overwrite.version, 2);
    assert_eq!(
        after_overwrite.payment_proof.as_deref(),
        Some(proof_c.as_str())
    );

    cleanup(path);
}

#[tokio::test]
async fn preserving_redb_get_unissued_mint_quotes_matches_idb_pr2814() {
    use cdk_common::database::WalletDatabase;
    use cdk_common::mint_url::MintUrl;
    use cdk_common::nut00::KnownMethod;
    use cdk_common::nuts::{CurrencyUnit, PaymentMethod};
    use cdk_common::wallet::MintQuote;
    use cdk_common::Amount;

    let (db, path) = fresh_db("preserving_unissued_quotes").await;
    let mint: MintUrl = "https://mint.example".parse().unwrap();

    // 1. Unpaid BOLT11 -> included
    let unpaid_b11 = MintQuote::new(
        "b11-unpaid".to_string(),
        mint.clone(),
        PaymentMethod::BOLT11,
        Some(Amount::from(100)),
        CurrencyUnit::Sat,
        "lnbc100".to_string(),
        0,
        None,
    );
    db.add_mint_quote(unpaid_b11).await.unwrap();

    // 2. Partially-issued BOLT11 -> included
    let mut partial_b11 = MintQuote::new(
        "b11-partial".to_string(),
        mint.clone(),
        PaymentMethod::BOLT11,
        Some(Amount::from(1000)),
        CurrencyUnit::Sat,
        "lnbc1000".to_string(),
        0,
        None,
    );
    partial_b11.amount_paid = Amount::from(1000);
    partial_b11.amount_issued = Amount::from(400);
    db.add_mint_quote(partial_b11).await.unwrap();

    // 3. Fully-issued BOLT11 -> excluded
    let mut issued_b11 = MintQuote::new(
        "b11-issued".to_string(),
        mint.clone(),
        PaymentMethod::BOLT11,
        Some(Amount::from(500)),
        CurrencyUnit::Sat,
        "lnbc500".to_string(),
        0,
        None,
    );
    issued_b11.amount_paid = Amount::from(500);
    issued_b11.amount_issued = Amount::from(500);
    db.add_mint_quote(issued_b11).await.unwrap();

    // 4. Fully-issued BOLT12 -> included (reusable)
    let mut issued_b12 = MintQuote::new(
        "b12-issued".to_string(),
        mint.clone(),
        PaymentMethod::BOLT12,
        Some(Amount::from(500)),
        CurrencyUnit::Sat,
        "lno1test".to_string(),
        0,
        None,
    );
    issued_b12.amount_paid = Amount::from(500);
    issued_b12.amount_issued = Amount::from(500);
    db.add_mint_quote(issued_b12).await.unwrap();

    // 5. Fully-issued NUT-30 on-chain -> included (reusable)
    let mut issued_onchain = MintQuote::new(
        "onchain-issued".to_string(),
        mint.clone(),
        PaymentMethod::Known(KnownMethod::Onchain),
        Some(Amount::from(1000)),
        CurrencyUnit::Sat,
        "bc1qexample".to_string(),
        0,
        None,
    );
    issued_onchain.amount_paid = Amount::from(1000);
    issued_onchain.amount_issued = Amount::from(1000);
    db.add_mint_quote(issued_onchain).await.unwrap();

    // 6. Partially-issued NUT-30 on-chain -> included
    let mut partial_onchain = MintQuote::new(
        "onchain-partial".to_string(),
        mint,
        PaymentMethod::Known(KnownMethod::Onchain),
        Some(Amount::from(2000)),
        CurrencyUnit::Sat,
        "bc1qexample2".to_string(),
        0,
        None,
    );
    partial_onchain.amount_paid = Amount::from(2000);
    partial_onchain.amount_issued = Amount::from(1000);
    db.add_mint_quote(partial_onchain).await.unwrap();

    let unissued = db.get_unissued_mint_quotes().await.unwrap();
    let ids: std::collections::HashSet<String> = unissued.into_iter().map(|q| q.id).collect();
    assert!(ids.contains("b11-unpaid"));
    assert!(ids.contains("b11-partial"));
    assert!(!ids.contains("b11-issued"));
    assert!(ids.contains("b12-issued"));
    assert!(ids.contains("onchain-issued"));
    assert!(ids.contains("onchain-partial"));

    cleanup(path);
}
