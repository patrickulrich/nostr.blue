//! Core [`SparkWalletEngine`] facade wrapping `breez_sdk_spark::BreezSdk`
//! with unified encrypted `SparkStoreEngine`, `EncryptedSparkTreeStore`,
//! `EncryptedSessionStore`, event listener mapping, and proxy hygiene.

use std::future::Future;
use std::sync::Arc;

use breez_sdk_spark::{
    AutoOptimizationEvent, BreezSdk, EventListener, FeePolicy, GetInfoRequest,
    ImportUnilateralExitStateRequest, Network, OptimizationMode, OptimizeLeavesRequest,
    PrebuiltBackend, SdkBuilder, SdkEvent, Seed, SyncWalletRequest, UpdateUserSettingsRequest,
};
use tokio::sync::Mutex;

use crate::error::{SparkError, SparkResult};
use crate::lightning_address;
use crate::models::{
    SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkDepositMaxFee, SparkEventSummary,
    SparkExitStateExport, SparkExitStateImportResult, SparkInitConfig, SparkLightningAddress,
    SparkNetwork, SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow,
    SparkPaymentsPage, SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult,
    SparkRecoverFundsResult, SparkRecoverySelection, SparkSendPreview, SparkTokenHolding,
    SparkTransferAuth, SparkUnclaimedDeposit, SparkWalletSnapshot, SparkWithdrawOutcome,
    SparkWithdrawQuote, SPARK_INITIAL_PAYMENTS_PAGE_SIZE,
};
use crate::onchain::{self, deposit_to_ui, exit_state_blob_key};
use crate::payments::{self, payment_to_row, SendQuoteCache};
pub use crate::seed::{derive_seed_64, spark_seed_fingerprint_8hex};
use crate::session_crypto::EncryptedSessionStore;
use crate::storage::{SparkBlobStore, SparkStoreEngine};
use crate::tokens::format_token_amount;
use crate::tree_store::{tree_store_blob_key, EncryptedSparkTreeStore};

/// Derive the Spark compressed identity public key hex locally without connecting
/// to the network (useful for authorizing Lightning Address transfers to a target key).
pub fn derive_identity_pubkey_hex(mnemonic: &str, network: SparkNetwork) -> SparkResult<String> {
    let seed = derive_seed_64(mnemonic)?;
    let breez_net: Network = network.into();
    let pk = breez_sdk_spark::identity_public_key(seed.as_ref(), breez_net.into(), None)
        .map_err(|e| SparkError::Sdk(e.to_string()))?;
    Ok(pk.to_string())
}

/// Map a raw `breez_sdk_spark::SdkEvent` into an SDK-free [`SparkEventSummary`].
pub fn map_sdk_event(event: SdkEvent) -> Option<SparkEventSummary> {
    match event {
        SdkEvent::Synced => Some(SparkEventSummary::Synced),
        SdkEvent::PaymentSucceeded { payment } => {
            Some(SparkEventSummary::PaymentSucceeded(payment_to_row(&payment)))
        }
        SdkEvent::PaymentPending { payment } => {
            Some(SparkEventSummary::PaymentPending(payment_to_row(&payment)))
        }
        SdkEvent::PaymentFailed { payment } => {
            Some(SparkEventSummary::PaymentFailed(payment_to_row(&payment)))
        }
        SdkEvent::PaymentMetadataUpdated { payment } => Some(
            SparkEventSummary::PaymentMetadataUpdated(payment_to_row(&payment)),
        ),
        SdkEvent::UnclaimedDeposits { unclaimed_deposits } => Some(
            SparkEventSummary::UnclaimedDeposits(unclaimed_deposits.iter().map(deposit_to_ui).collect()),
        ),
        SdkEvent::ClaimedDeposits { claimed_deposits } => Some(
            SparkEventSummary::ClaimedDeposits(claimed_deposits.iter().map(deposit_to_ui).collect()),
        ),
        SdkEvent::NewDeposits { new_deposits } => {
            Some(SparkEventSummary::NewDeposits(new_deposits.iter().map(deposit_to_ui).collect()))
        }
        SdkEvent::LightningAddressChanged { lightning_address } => Some(
            SparkEventSummary::LightningAddressChanged(lightning_address.map(SparkLightningAddress::from)),
        ),
        SdkEvent::UnilateralExitStateChanged => Some(SparkEventSummary::UnilateralExitStateChanged),
        SdkEvent::RecoverableFunds {
            recoverable_funds_sats,
        } => Some(SparkEventSummary::RecoverableFunds(recoverable_funds_sats)),
        SdkEvent::AutoOptimization { optimization_event } => {
            let (message, running) = match optimization_event {
                AutoOptimizationEvent::Started { total_rounds } => {
                    (format!("Optimizing leaves ({total_rounds} rounds)…"), true)
                }
                AutoOptimizationEvent::RoundCompleted {
                    current_round,
                    total_rounds,
                } => (
                    format!("Optimizing leaves ({current_round}/{total_rounds})…"),
                    true,
                ),
                AutoOptimizationEvent::Completed => ("Leaf optimization completed".into(), false),
                AutoOptimizationEvent::Cancelled => ("Leaf optimization paused".into(), false),
                AutoOptimizationEvent::Failed { error } => {
                    (format!("Leaf optimization error: {error}"), false)
                }
                AutoOptimizationEvent::Skipped => ("Leaves already optimal".into(), false),
            };
            Some(SparkEventSummary::AutoOptimization { message, running })
        }
        SdkEvent::StableBalanceConversionFailed { .. } => None,
    }
}

struct ClosureEventListener {
    callback: Arc<dyn Fn(SparkEventSummary) + Send + Sync>,
}

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl EventListener for ClosureEventListener {
    async fn on_event(&self, event: SdkEvent) {
        if let Some(summary) = map_sdk_event(event) {
            (self.callback)(summary);
        }
    }
}

/// One-time migration from Wave 1's `{storage_key}_exit_state` auto-backup blob
/// into [`EncryptedSparkTreeStore`].
///
/// - Fresh upgrade (`!tree_loaded_from_disk`): decrypt legacy blob (if present) and
///   run `import_fn` (`sdk.import_unilateral_exit_state`), deleting the legacy blob
///   ONLY after import succeeds so leaves & ancestor chains are durably saved first.
/// - Already upgraded (`tree_loaded_from_disk`): best-effort delete any obsolete
///   `{storage_key}_exit_state` blob without touching the live tree store.
pub(crate) async fn migrate_legacy_exit_state_blob<P, F, Fut>(
    seed_64: &[u8; 64],
    storage_key: &str,
    blob_store: &P,
    tree_loaded_from_disk: bool,
    import_fn: F,
) where
    P: SparkBlobStore,
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = SparkResult<()>>,
{
    let legacy_key = exit_state_blob_key(storage_key);
    if tree_loaded_from_disk {
        if let Err(e) = blob_store.delete_blob(&legacy_key).await {
            log::warn!("spark: failed cleaning up legacy exit state blob {legacy_key}: {e}");
        }
        return;
    }

    match onchain::load_legacy_exit_state_blob(seed_64, &legacy_key, blob_store).await {
        Ok(Some(exit_state)) => match import_fn(exit_state).await {
            Ok(()) => {
                if let Err(e) = blob_store.delete_blob(&legacy_key).await {
                    log::warn!(
                        "spark: migrated legacy exit state into TreeStore but failed deleting {legacy_key}: {e}"
                    );
                }
            }
            Err(e) => {
                log::warn!(
                    "spark: failed migrating legacy unilateral exit state into TreeStore (preserving legacy blob): {e}"
                );
            }
        },
        Ok(None) => {}
        Err(e) => {
            log::warn!(
                "spark: failed decrypting legacy unilateral exit state blob (continuing): {e}"
            );
        }
    }
}

/// High-level connected Spark wallet engine.
#[derive(Clone)]
pub struct SparkWalletEngine {
    sdk: BreezSdk,
    quote_cache: Arc<Mutex<SendQuoteCache>>,
}

fn build_sdk_config(init: &SparkInitConfig) -> SparkResult<breez_sdk_spark::Config> {
    let mut cfg = breez_sdk_spark::default_config(init.network.into());
    cfg.prefer_spark_over_lightning = false;
    cfg.private_enabled_default = init.private_enabled_default;

    // NB-M2: Explicit configurable auto-claim ceiling (safe default instead of SDK's 1 sat/vB).
    cfg.max_deposit_claim_fee = init
        .max_deposit_claim_fee
        .unwrap_or_default()
        .into_sdk_max_fee();

    // NB-M5: Privacy-first default — keep Breez cloud real-time sync disabled unless explicitly opted in.
    if !init.real_time_sync_enabled {
        cfg.real_time_sync_server_url = None;
    }

    let api_key = init
        .api_key
        .as_ref()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty());
    if init.network == SparkNetwork::Mainnet && api_key.is_none() {
        return Err(SparkError::MissingApiKey);
    }
    cfg.api_key = api_key;

    if let Some(domain) = init
        .lnurl_domain
        .as_deref()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
    {
        cfg.lnurl_domain = Some(domain);
    }

    // SOCKS5 proxy is strictly native-only (`grpc_client_wasm.rs` rejects `Some` on WASM).
    #[cfg(not(target_arch = "wasm32"))]
    {
        cfg.proxy = init.proxy.as_ref().map(|p| breez_sdk_spark::ProxyConfig {
            host: p.host.clone(),
            port: p.port,
            username: p.username.clone(),
            password: p.password.clone(),
        });
    }
    #[cfg(target_arch = "wasm32")]
    {
        cfg.proxy = None;
    }

    Ok(cfg)
}

impl SparkWalletEngine {
    /// Connect to Spark via `SdkBuilder::with_storage_backend(PrebuiltBackend)`
    /// (persisting both `SparkStoreEngine` and `EncryptedSparkTreeStore`) and
    /// `with_session_store(encrypted_session_store)`.
    ///
    /// Never calls `breez_sdk_spark::init_logging()` so `nostr.blue`'s `tracing -> log`
    /// bridge remains undisturbed.
    pub async fn connect<P: SparkBlobStore + 'static>(
        init: SparkInitConfig,
        storage_key: String,
        blob_store: Arc<P>,
    ) -> SparkResult<Self> {
        let seed_64 = derive_seed_64(&init.mnemonic)?;
        let cfg = build_sdk_config(&init)?;

        let storage = Arc::new(
            SparkStoreEngine::open(seed_64.clone(), storage_key.clone(), blob_store.clone())
                .await?,
        );
        let tree_store = Arc::new(
            EncryptedSparkTreeStore::open(
                seed_64.clone(),
                tree_store_blob_key(&storage_key),
                blob_store.clone(),
            )
            .await?,
        );
        let session_store = Arc::new(
            EncryptedSessionStore::open(
                seed_64.clone(),
                format!("{storage_key}_sessions"),
                blob_store.clone(),
            )
            .await?,
        );

        let seed = Seed::Mnemonic {
            mnemonic: init.mnemonic.to_string(),
            passphrase: None,
        };

        // Wire encrypted `SparkStoreEngine` + `EncryptedSparkTreeStore` via `PrebuiltBackend`
        // (keeping `token_output_store = None` to match upstream `SqliteBackend`), while
        // keeping `.with_session_store(session_store)` untouched (different `SessionStore` trait
        // adapted automatically by `SdkBuilder::with_session_store`).
        let tree_store_dyn: Arc<dyn spark_wallet::TreeStore> = tree_store.clone();
        let backend: Arc<dyn breez_sdk_spark::StorageBackend> = Arc::new(PrebuiltBackend::new(
            storage,
            Some(tree_store_dyn),
            None,
            None,
        ));

        let sdk = SdkBuilder::new(cfg, seed)
            .with_storage_backend(backend)
            .with_session_store(session_store)
            .build()
            .await?;

        // One-time migration from Wave 1 `{storage_key}_exit_state` auto-backup into
        // `EncryptedSparkTreeStore`, followed by cleanup of the legacy blob.
        let sdk_for_migration = sdk.clone();
        migrate_legacy_exit_state_blob(
            &seed_64,
            &storage_key,
            blob_store.as_ref(),
            tree_store.was_loaded_from_disk(),
            |exit_state| async move {
                let resp = sdk_for_migration
                    .import_unilateral_exit_state(ImportUnilateralExitStateRequest { exit_state })
                    .await?;
                log::info!(
                    "spark: migrated legacy unilateral exit state into encrypted TreeStore (imported={}, skipped_foreign={}, skipped_conflicting={}, skipped_chains={})",
                    resp.imported_leaves,
                    resp.skipped_foreign_leaves,
                    resp.skipped_conflicting_leaves,
                    resp.skipped_chains,
                );
                Ok(())
            },
        )
        .await;

        Ok(Self {
            sdk,
            quote_cache: Arc::new(Mutex::new(SendQuoteCache::default())),
        })
    }

    /// Access the underlying `BreezSdk` instance.
    pub fn sdk(&self) -> &BreezSdk {
        &self.sdk
    }

    /// Register a callback listener for live SDK events, returning the listener ID.
    pub async fn add_listener(
        &self,
        callback: Arc<dyn Fn(SparkEventSummary) + Send + Sync>,
    ) -> String {
        self.sdk
            .add_event_listener(Box::new(ClosureEventListener { callback }))
            .await
    }

    /// Remove a previously registered event listener by ID.
    pub async fn remove_listener(&self, id: &str) -> bool {
        self.sdk.remove_event_listener(id).await
    }

    /// Gracefully stop all SDK background tasks and clear cached quotes.
    /// MUST be awaited before reconnecting under a new account or seed.
    pub async fn disconnect(&self) -> SparkResult<()> {
        self.quote_cache.lock().await.clear();
        self.sdk.disconnect().await?;
        Ok(())
    }

    /// Trigger an explicit full wallet sync with Spark operators & deposits.
    pub async fn sync_wallet(&self) -> SparkResult<()> {
        self.sdk.sync_wallet(SyncWalletRequest {}).await?;
        Ok(())
    }

    /// Fetch one local page of Spark payments using an exact `limit + 1` probe.
    pub async fn list_payments_page(
        &self,
        query: SparkPaymentsPageQuery,
    ) -> SparkResult<SparkPaymentsPage> {
        payments::list_payments_page(&self.sdk, query).await
    }

    /// Build a complete UI-ready wallet snapshot (head 50 payments + exact `payments_has_more`).
    pub async fn snapshot(&self, ensure_synced: bool) -> SparkResult<SparkWalletSnapshot> {
        let info = self
            .sdk
            .get_info(GetInfoRequest {
                ensure_synced: Some(ensure_synced),
            })
            .await?;

        let first_page = self
            .list_payments_page(SparkPaymentsPageQuery {
                offset: 0,
                limit: SPARK_INITIAL_PAYMENTS_PAGE_SIZE,
                ..Default::default()
            })
            .await?;

        let unclaimed_deposits = onchain::list_unclaimed_deposits(&self.sdk)
            .await
            .unwrap_or_default();
        let spark_address = payments::get_spark_address(&self.sdk).await.ok();
        let lightning_address = lightning_address::get_lightning_address(&self.sdk)
            .await
            .ok()
            .flatten();
        let private_mode_enabled = self
            .sdk
            .get_user_settings()
            .await
            .map(|s| s.spark_private_mode_enabled)
            .unwrap_or(true);

        let mut tokens: Vec<SparkTokenHolding> = info
            .token_balances
            .into_values()
            .map(|tb| SparkTokenHolding {
                token_identifier: tb.token_metadata.identifier,
                name: tb.token_metadata.name,
                ticker: tb.token_metadata.ticker,
                decimals: tb.token_metadata.decimals,
                raw_balance_str: tb.balance.to_string(),
                formatted_balance: format_token_amount(tb.balance, tb.token_metadata.decimals),
            })
            .collect();
        tokens.sort_by(|a, b| a.ticker.cmp(&b.ticker).then_with(|| a.name.cmp(&b.name)));

        let last_sync_error = info.last_sync_error.map(|e| format!("{e:?}"));

        Ok(SparkWalletSnapshot {
            identity_pubkey: info.identity_pubkey,
            balance_sats: info.balance_sats,
            recoverable_funds_sats: info.recoverable_funds_sats,
            spark_address,
            lightning_address,
            tokens,
            payments: first_page.payments,
            payments_has_more: first_page.has_more,
            unclaimed_deposits,
            private_mode_enabled,
            last_synced_at: info.last_synced_at,
            last_sync_error,
        })
    }

    // ── Payments ──

    pub async fn pay_bolt11_verified(
        &self,
        bolt11: &str,
        amount_sats_override: Option<u64>,
        idempotency_key: Option<String>,
        timeout_secs: Option<u32>,
    ) -> SparkPayOutcome {
        payments::pay_bolt11_verified(
            &self.sdk,
            bolt11,
            amount_sats_override,
            idempotency_key,
            timeout_secs,
        )
        .await
    }

    pub async fn parse_input(&self, raw: &str) -> SparkResult<SparkParsedInput> {
        payments::parse_input(&self.sdk, raw).await
    }

    pub async fn preview_send(
        &self,
        input: &str,
        amount_sats: Option<u64>,
        comment: Option<String>,
        fees_included: bool,
    ) -> SparkResult<SparkSendPreview> {
        let policy = if fees_included {
            FeePolicy::FeesIncluded
        } else {
            FeePolicy::FeesExcluded
        };
        payments::preview_send(
            &self.sdk,
            &self.quote_cache,
            input,
            amount_sats,
            comment,
            policy,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_send(
        &self,
        input: &str,
        amount_sats: Option<u64>,
        comment: Option<String>,
        speed: SparkOnchainSpeed,
        fees_included: bool,
        quote_id: Option<String>,
        idempotency_key: Option<String>,
    ) -> SparkResult<SparkPaymentRow> {
        let policy = if fees_included {
            FeePolicy::FeesIncluded
        } else {
            FeePolicy::FeesExcluded
        };
        payments::execute_send(
            &self.sdk,
            &self.quote_cache,
            input,
            amount_sats,
            comment,
            speed,
            policy,
            quote_id,
            idempotency_key,
        )
        .await
    }

    pub async fn get_payment(&self, payment_id: &str) -> SparkResult<Option<SparkPaymentRow>> {
        payments::get_payment(&self.sdk, payment_id).await
    }

    pub async fn claim_lnurl_withdraw(
        &self,
        lnurl_input: &str,
        amount_sats: u64,
    ) -> SparkResult<Option<SparkPaymentRow>> {
        payments::claim_lnurl_withdraw(&self.sdk, lnurl_input, amount_sats).await
    }

    pub async fn create_bolt11_invoice(
        &self,
        amount_sats: Option<u64>,
        description: Option<String>,
        expiry_secs: Option<u32>,
    ) -> SparkResult<String> {
        payments::create_bolt11_invoice(&self.sdk, amount_sats, description, expiry_secs).await
    }

    pub async fn create_spark_invoice(
        &self,
        amount_sats: Option<u64>,
        description: Option<String>,
        expiry_time: Option<u64>,
    ) -> SparkResult<String> {
        payments::create_spark_invoice(&self.sdk, amount_sats, description, expiry_time).await
    }

    pub async fn get_spark_address(&self) -> SparkResult<String> {
        payments::get_spark_address(&self.sdk).await
    }

    // ── Hosted Lightning Addresses ──

    pub async fn get_lightning_address(&self) -> SparkResult<Option<SparkLightningAddress>> {
        lightning_address::get_lightning_address(&self.sdk).await
    }

    pub async fn check_lightning_address_available(&self, username: &str) -> SparkResult<bool> {
        lightning_address::check_available(&self.sdk, username).await
    }

    pub async fn register_lightning_address(
        &self,
        username: &str,
        description: Option<String>,
    ) -> SparkResult<SparkLightningAddress> {
        lightning_address::register_lightning_address(&self.sdk, username, description).await
    }

    pub async fn delete_lightning_address(&self) -> SparkResult<()> {
        lightning_address::delete_lightning_address(&self.sdk).await
    }

    pub async fn authorize_lightning_address_transfer(
        &self,
        transferee_pubkey: &str,
    ) -> SparkResult<SparkTransferAuth> {
        lightning_address::authorize_transfer(&self.sdk, transferee_pubkey).await
    }

    pub async fn claim_lightning_address_transfer(
        &self,
        authorization: SparkTransferAuth,
        description: Option<String>,
    ) -> SparkResult<SparkLightningAddress> {
        lightning_address::claim_transfer(&self.sdk, authorization, description).await
    }

    // ── On-Chain L1 Deposits & Exits ──

    pub async fn get_bitcoin_deposit_address(&self, new_address: bool) -> SparkResult<String> {
        onchain::get_bitcoin_deposit_address(&self.sdk, new_address).await
    }

    pub async fn list_unclaimed_deposits(&self) -> SparkResult<Vec<SparkUnclaimedDeposit>> {
        onchain::list_unclaimed_deposits(&self.sdk).await
    }

    pub async fn fetch_claim_deposit_quote(
        &self,
        txid: &str,
        vout: u32,
    ) -> SparkResult<SparkClaimDepositQuote> {
        onchain::fetch_claim_deposit_quote(&self.sdk, txid, vout).await
    }

    pub async fn claim_deposit(
        &self,
        txid: &str,
        vout: u32,
        max_fee: SparkDepositMaxFee,
    ) -> SparkResult<String> {
        onchain::claim_deposit(&self.sdk, txid, vout, max_fee).await
    }

    pub async fn refund_deposit(
        &self,
        txid: &str,
        vout: u32,
        destination_address: &str,
        fee_sat_per_vbyte: u64,
    ) -> SparkResult<String> {
        onchain::refund_deposit(&self.sdk, txid, vout, destination_address, fee_sat_per_vbyte).await
    }

    pub async fn quote_full_drain_withdraw(
        &self,
        destination_address: &str,
        speed: SparkOnchainSpeed,
    ) -> SparkResult<SparkWithdrawQuote> {
        onchain::quote_full_drain_withdraw(&self.sdk, destination_address, speed).await
    }

    pub async fn execute_quoted_withdraw(
        &self,
        confirmed: &SparkWithdrawQuote,
    ) -> SparkResult<SparkWithdrawOutcome> {
        onchain::execute_quoted_withdraw(&self.sdk, confirmed).await
    }

    // ── Maintenance, Privacy & Unilateral Exit ──

    pub async fn optimize_leaves(&self) -> SparkResult<u32> {
        let resp = self
            .sdk
            .optimize_leaves(OptimizeLeavesRequest {
                mode: OptimizationMode::Full,
            })
            .await?;
        let rounds = match resp.outcome {
            breez_sdk_spark::OptimizationOutcome::Completed { rounds_executed } => rounds_executed,
            breez_sdk_spark::OptimizationOutcome::InProgress => 1,
        };
        Ok(rounds)
    }

    pub async fn set_private_mode(&self, enabled: bool) -> SparkResult<()> {
        self.sdk
            .update_user_settings(UpdateUserSettingsRequest {
                spark_private_mode_enabled: Some(enabled),
                stable_balance_active_label: None,
                spark_master_identity_public_key: None,
            })
            .await?;
        Ok(())
    }

    pub async fn export_unilateral_exit_state(&self) -> SparkResult<SparkExitStateExport> {
        onchain::export_unilateral_exit_state(&self.sdk).await
    }

    pub async fn import_unilateral_exit_state(
        &self,
        exit_state: &str,
    ) -> SparkResult<SparkExitStateImportResult> {
        onchain::import_unilateral_exit_state(&self.sdk, exit_state).await
    }

    pub async fn prepare_recover_funds(
        &self,
        destination: &str,
        fee_rate_sat_per_vbyte: u64,
        selection: SparkRecoverySelection,
    ) -> SparkResult<SparkPrepareRecoverFundsResult> {
        onchain::prepare_recover_funds(&self.sdk, destination, fee_rate_sat_per_vbyte, selection)
            .await
    }

    pub async fn recover_funds(
        &self,
        prepared_json: &str,
        cooperative_only: bool,
    ) -> SparkResult<SparkRecoverFundsResult> {
        onchain::recover_funds(&self.sdk, prepared_json, cooperative_only).await
    }

    pub async fn check_recover_funds(
        &self,
        recovery_json: &str,
    ) -> SparkResult<SparkCheckRecoverFundsResult> {
        onchain::check_recover_funds(&self.sdk, recovery_json).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MNEMONIC_12: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn derives_deterministic_mainnet_identity_pubkey_and_fingerprint() {
        let pk1 = derive_identity_pubkey_hex(TEST_MNEMONIC_12, SparkNetwork::Mainnet).unwrap();
        let pk2 = derive_identity_pubkey_hex(TEST_MNEMONIC_12, SparkNetwork::Mainnet).unwrap();
        assert_eq!(pk1, pk2);
        assert_eq!(pk1.len(), 66);
        assert!(pk1.starts_with("02") || pk1.starts_with("03"));

        // Regtest uses account 0' whereas Mainnet uses account 1', so pubkeys must differ.
        let pk_regtest =
            derive_identity_pubkey_hex(TEST_MNEMONIC_12, SparkNetwork::Regtest).unwrap();
        assert_ne!(pk1, pk_regtest);

        let fp = spark_seed_fingerprint_8hex(TEST_MNEMONIC_12).unwrap();
        assert_eq!(fp.len(), 8);
    }

    #[test]
    fn rejects_invalid_mnemonic_word_count_and_checksum() {
        assert!(derive_seed_64("abandon abandon abandon").is_err());
        assert!(
            derive_seed_64(
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon"
            )
            .is_err()
        );
    }

    #[test]
    fn sdk_config_defaults_realtime_sync_off_and_applies_deposit_claim_ceiling() {
        use zeroize::Zeroizing;

        let base_init = SparkInitConfig {
            mnemonic: Zeroizing::new(TEST_MNEMONIC_12.to_string()),
            api_key: Some(Zeroizing::new("test-key".to_string())),
            network: SparkNetwork::Mainnet,
            lnurl_domain: None,
            proxy: None,
            private_enabled_default: true,
            max_deposit_claim_fee: None,
            real_time_sync_enabled: false,
        };

        // Default: real-time sync OFF, auto-claim ceiling uses safe 10 sat/vB default.
        let cfg_default = build_sdk_config(&base_init).unwrap();
        assert_eq!(cfg_default.real_time_sync_server_url, None);
        assert_eq!(
            cfg_default.max_deposit_claim_fee,
            Some(breez_sdk_spark::MaxFee {
                onchain: breez_sdk_spark::MaxOnchainFee::Rate {
                    sat_per_vbyte: crate::DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE,
                },
                proportional_ppm: Some(crate::DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM),
                fixed_sats: None,
            })
        );

        // Opt-in real-time sync restores Breez's default sync URL; Disabled turns auto-claim off.
        let mut opt_in = base_init.clone();
        opt_in.real_time_sync_enabled = true;
        opt_in.max_deposit_claim_fee = Some(SparkDepositMaxFee::Disabled);
        let cfg_opt_in = build_sdk_config(&opt_in).unwrap();
        assert!(cfg_opt_in.real_time_sync_server_url.is_some());
        assert_eq!(cfg_opt_in.max_deposit_claim_fee, None);

        // FixedSats ceiling has zero proportional_ppm cap.
        let mut fixed_cfg = base_init;
        fixed_cfg.max_deposit_claim_fee = Some(SparkDepositMaxFee::FixedSats { amount: 750 });
        let cfg_fixed = build_sdk_config(&fixed_cfg).unwrap();
        assert_eq!(
            cfg_fixed.max_deposit_claim_fee,
            Some(breez_sdk_spark::MaxFee {
                onchain: breez_sdk_spark::MaxOnchainFee::Fixed { amount: 750 },
                proportional_ppm: None,
                fixed_sats: None,
            })
        );
    }

    #[tokio::test]
    async fn wave1_legacy_exit_state_migration_imports_once_and_cleans_up() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let seed = [0x42u8; 64];
        let storage_key = "spark_wallet_pk_mig01";
        let legacy_key = exit_state_blob_key(storage_key);
        let payload = r#"{"version":2,"pedigrees":[]}"#;
        let sealed = crate::crypto_envelope::seal_bytes(
            &seed,
            onchain::EXIT_STATE_DOMAIN_TAG,
            payload.as_bytes(),
        )
        .unwrap();

        // 1. Fresh upgrade (`tree_loaded_from_disk == false`): imports and deletes legacy blob on Ok.
        let store = crate::storage::InMemorySparkBlobStore::new();
        store.save_blob(&legacy_key, &sealed).await.unwrap();
        let imported = Arc::new(AtomicBool::new(false));
        let imported_flag = imported.clone();
        migrate_legacy_exit_state_blob(&seed, storage_key, &store, false, |json| async move {
            assert_eq!(json, payload);
            imported_flag.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert!(imported.load(Ordering::SeqCst));
        assert!(
            store.raw_blob(&legacy_key).is_none(),
            "legacy exit blob must be deleted after successful migration"
        );

        // 2. Import failure preserves legacy blob so recovery data is never lost.
        let store_fail = crate::storage::InMemorySparkBlobStore::new();
        store_fail.save_blob(&legacy_key, &sealed).await.unwrap();
        migrate_legacy_exit_state_blob(&seed, storage_key, &store_fail, false, |_| async {
            Err(SparkError::Sdk("simulated import failure".into()))
        })
        .await;
        assert!(
            store_fail.raw_blob(&legacy_key).is_some(),
            "legacy exit blob must stay intact if migration import fails"
        );

        // 3. Already upgraded (`tree_loaded_from_disk == true`): cleans up leftover legacy blob
        //    without calling `import_fn`.
        let store_done = crate::storage::InMemorySparkBlobStore::new();
        store_done.save_blob(&legacy_key, &sealed).await.unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let called_flag = called.clone();
        migrate_legacy_exit_state_blob(&seed, storage_key, &store_done, true, |_| async move {
            called_flag.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert!(!called.load(Ordering::SeqCst));
        assert!(
            store_done.raw_blob(&legacy_key).is_none(),
            "obsolete legacy exit blob must be cleaned up once TreeStore exists on disk"
        );
    }
}
