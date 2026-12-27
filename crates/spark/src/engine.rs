//! Core [`SparkWalletEngine`] facade wrapping `breez_sdk_spark::BreezSdk`
//! with unified encrypted `SparkStoreEngine`, `EncryptedSessionStore`,
//! event listener mapping, and proxy hygiene.

use std::sync::Arc;

use breez_sdk_spark::{
    AutoOptimizationEvent, BreezSdk, EventListener, FeePolicy, GetInfoRequest, ListPaymentsRequest,
    Network, OptimizationMode, OptimizeLeavesRequest, SdkBuilder, SdkEvent, Seed,
    SyncWalletRequest, UpdateUserSettingsRequest,
};

use crate::error::{SparkError, SparkResult};
use crate::lightning_address;
use crate::models::{
    SparkEventSummary, SparkInitConfig, SparkLightningAddress, SparkNetwork, SparkOnchainSpeed,
    SparkParsedInput, SparkPayOutcome, SparkPaymentRow, SparkSendPreview, SparkTokenHolding,
    SparkTransferAuth, SparkUnclaimedDeposit, SparkWalletSnapshot, SparkWithdrawOutcome,
    SparkWithdrawQuote,
};
use crate::onchain::{self, deposit_to_ui};
use crate::payments::{self, payment_to_row};
pub use crate::seed::{derive_seed_64, spark_seed_fingerprint_8hex};
use crate::session_crypto::EncryptedSessionStore;
use crate::storage::{SparkBlobStore, SparkStoreEngine};
use crate::tokens::format_token_amount;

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

/// High-level connected Spark wallet engine.
#[derive(Clone)]
pub struct SparkWalletEngine {
    sdk: BreezSdk,
}

impl SparkWalletEngine {
    /// Connect to Spark via `SdkBuilder::with_storage_backend(custom_storage(...))`
    /// and `with_session_store(encrypted_session_store)`.
    ///
    /// Never calls `breez_sdk_spark::init_logging()` so `nostr.blue`'s `tracing -> log`
    /// bridge remains undisturbed.
    pub async fn connect<P: SparkBlobStore + 'static>(
        init: SparkInitConfig,
        storage_key: String,
        blob_store: Arc<P>,
    ) -> SparkResult<Self> {
        let seed_64 = derive_seed_64(&init.mnemonic)?;

        let mut cfg = breez_sdk_spark::default_config(init.network.into());
        cfg.prefer_spark_over_lightning = false;
        cfg.private_enabled_default = init.private_enabled_default;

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
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
        {
            cfg.lnurl_domain = Some(domain);
        }

        // SOCKS5 proxy is strictly native-only (`grpc_client_wasm.rs` rejects `Some` on WASM).
        #[cfg(not(target_arch = "wasm32"))]
        {
            cfg.proxy = init.proxy.map(|p| breez_sdk_spark::ProxyConfig {
                host: p.host,
                port: p.port,
                username: p.username,
                password: p.password,
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            cfg.proxy = None;
        }

        let storage = Arc::new(
            SparkStoreEngine::open(seed_64.clone(), storage_key.clone(), blob_store.clone())
                .await?,
        );
        let session_store = Arc::new(
            EncryptedSessionStore::open(
                seed_64,
                format!("{storage_key}_sessions"),
                blob_store,
            )
            .await?,
        );

        let seed = Seed::Mnemonic {
            mnemonic: init.mnemonic.to_string(),
            passphrase: None,
        };

        let sdk = SdkBuilder::new(cfg, seed)
            .with_storage_backend(breez_sdk_spark::custom_storage(storage))
            .with_session_store(session_store)
            .build()
            .await?;

        Ok(Self { sdk })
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

    /// Gracefully stop all SDK background tasks and clear listeners.
    /// MUST be awaited before reconnecting under a new account or seed.
    pub async fn disconnect(&self) -> SparkResult<()> {
        self.sdk.disconnect().await?;
        Ok(())
    }

    /// Trigger an explicit full wallet sync with Spark operators & deposits.
    pub async fn sync_wallet(&self) -> SparkResult<()> {
        self.sdk.sync_wallet(SyncWalletRequest {}).await?;
        Ok(())
    }

    /// Build a complete UI-ready wallet snapshot.
    pub async fn snapshot(&self, ensure_synced: bool) -> SparkResult<SparkWalletSnapshot> {
        let info = self
            .sdk
            .get_info(GetInfoRequest {
                ensure_synced: Some(ensure_synced),
            })
            .await?;

        let payments_resp = self
            .sdk
            .list_payments(ListPaymentsRequest {
                offset: Some(0),
                limit: Some(100),
                sort_ascending: Some(false),
                ..Default::default()
            })
            .await?;
        let payments: Vec<SparkPaymentRow> = payments_resp
            .payments
            .iter()
            .map(payment_to_row)
            .collect();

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
            payments,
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
        payments::preview_send(&self.sdk, input, amount_sats, comment, policy).await
    }

    pub async fn execute_send(
        &self,
        input: &str,
        amount_sats: Option<u64>,
        comment: Option<String>,
        speed: SparkOnchainSpeed,
        fees_included: bool,
    ) -> SparkResult<SparkPaymentRow> {
        let policy = if fees_included {
            FeePolicy::FeesIncluded
        } else {
            FeePolicy::FeesExcluded
        };
        payments::execute_send(&self.sdk, input, amount_sats, comment, speed, policy).await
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

    pub async fn claim_deposit(
        &self,
        txid: &str,
        vout: u32,
        leeway_sat_per_vbyte: u64,
    ) -> SparkResult<String> {
        onchain::claim_deposit(&self.sdk, txid, vout, leeway_sat_per_vbyte).await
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

    pub async fn export_unilateral_exit_state(&self) -> SparkResult<String> {
        let resp = self.sdk.export_unilateral_exit_state().await?;
        Ok(resp.exit_state)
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
}
