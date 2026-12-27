//! Unified pure-Rust encrypted `breez_sdk_spark::Storage` implementation
//! backed by a single `SparkBlobStore` abstraction (`NBS1` ChaCha20-Poly1305 AEAD).
//!
//! Implementing all 34 `breez_sdk_spark::Storage` methods once here eliminates
//! the `rusqlite 0.32` vs `rusqlite 0.38` conflict and guarantees identical
//! behavior across Web WASM (`IdbKvDb`), Linux Desktop, and FOSS Android.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use breez_sdk_spark::sync_storage::{
    IncomingChange, OutgoingChange, Record, RecordChange, RecordId, UnversionedRecordChange,
};
use breez_sdk_spark::{
    AssetFilter, ChainTransaction, Contact, ConversionDetails, ConversionFilter, ConversionInfo,
    ConversionStatus, DepositInfo, LeafRecovery, ListContactsRequest, LnurlReceiveMetadata,
    Payment, PaymentDetails, PaymentMetadata, PaymentMethod, SetLnurlMetadataItem,
    SparkHtlcStatus, Storage, StorageError, StorageListPaymentsRequest,
    StoragePaymentDetailsFilter, StoredCrossChainSwap, StoredWatchtowerExitOutput,
    UpdateDepositPayload, UpdateLeafRecovery, UpdateWatchedAddressPayload, WatchedDepositAddress,
    WatchtowerExitRecovery,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use zeroize::Zeroizing;

pub use crate::blob_store::{InMemorySparkBlobStore, SparkBlobStore};
use crate::crypto_envelope::{open_json, seal_json};
use crate::error::SparkResult;

const STORAGE_DOMAIN_TAG: &str = "spark_storage_v1";

// ── Serde mirror types for SDK structs that do not derive Serialize/Deserialize ──

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredWatchedAddress {
    address: String,
    issued_at: u64,
    seen: bool,
}

impl From<&StoredWatchedAddress> for WatchedDepositAddress {
    fn from(v: &StoredWatchedAddress) -> Self {
        Self {
            address: v.address.clone(),
            issued_at: v.issued_at,
            seen: v.seen,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredExitOutput {
    txid: String,
    vout: u32,
    amount_sats: u64,
    script_pubkey: String,
    block_height: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredExitRecovery {
    txid: String,
    transaction_hex: String,
    output_amount_sats: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredChainTx {
    txid: String,
    block_height: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredLeafRecoveryRow {
    leaf_id: String,
    chain_checked_at: Option<u64>,
    watchtower_exit_output: Option<StoredExitOutput>,
    /// Keyed by recovery txid so listing is deterministically sorted by txid.
    watchtower_exit_recoveries: BTreeMap<String, StoredExitRecovery>,
    watchtower_exit_spend: Option<StoredChainTx>,
    unilateral_exit_sweep: Option<StoredChainTx>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredRecord {
    id: RecordId,
    revision: u64,
    schema_version: String,
    data: HashMap<String, String>,
}

impl From<Record> for StoredRecord {
    fn from(r: Record) -> Self {
        Self {
            id: r.id,
            revision: r.revision,
            schema_version: r.schema_version,
            data: r.data,
        }
    }
}

impl From<&StoredRecord> for Record {
    fn from(r: &StoredRecord) -> Self {
        Self {
            id: r.id.clone(),
            revision: r.revision,
            schema_version: r.schema_version.clone(),
            data: r.data.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredRecordChange {
    id: RecordId,
    schema_version: String,
    updated_fields: HashMap<String, String>,
    local_revision: u64,
}

impl From<&StoredRecordChange> for RecordChange {
    fn from(c: &StoredRecordChange) -> Self {
        Self {
            id: c.id.clone(),
            schema_version: c.schema_version.clone(),
            updated_fields: c.updated_fields.clone(),
            local_revision: c.local_revision,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct PersistedSparkDb {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    cache: BTreeMap<String, String>,
    #[serde(default)]
    payments: BTreeMap<String, Payment>,
    #[serde(default)]
    payment_metadata: BTreeMap<String, PaymentMetadata>,
    #[serde(default)]
    lnurl_metadata: BTreeMap<String, LnurlReceiveMetadata>,
    #[serde(default)]
    deposits: BTreeMap<String, DepositInfo>,
    #[serde(default)]
    watched_deposit_addresses: BTreeMap<String, StoredWatchedAddress>,
    #[serde(default)]
    leaf_recoveries: BTreeMap<String, StoredLeafRecoveryRow>,
    #[serde(default)]
    tx_block_heights: BTreeMap<String, u32>,
    #[serde(default)]
    contacts: BTreeMap<String, Contact>,
    #[serde(default)]
    cross_chain_swaps: BTreeMap<String, StoredCrossChainSwap>,
    #[serde(default)]
    sync_next_outgoing_id: u64,
    #[serde(default)]
    sync_last_revision: u64,
    #[serde(default)]
    sync_outgoing: BTreeMap<u64, StoredRecordChange>,
    #[serde(default)]
    sync_state: BTreeMap<String, StoredRecord>,
    #[serde(default)]
    sync_incoming: Vec<StoredRecord>,
}

fn deposit_key(txid: &str, vout: u32) -> String {
    format!("{txid}:{vout}")
}

fn swap_key(provider: &str, id: &str) -> String {
    format!("{provider}\x1f{id}")
}

fn record_state_key(id: &RecordId) -> String {
    format!("{}\x1f{}", id.r#type, id.data_id)
}

/// Unified encrypted `breez_sdk_spark::Storage` implementation.
pub struct SparkStoreEngine<P: SparkBlobStore> {
    master_seed: Zeroizing<[u8; 64]>,
    storage_key: String,
    backend: Arc<P>,
    db: RwLock<PersistedSparkDb>,
    flush_lock: Mutex<()>,
}

impl<P: SparkBlobStore> SparkStoreEngine<P> {
    /// Open existing encrypted storage or initialize a fresh empty vault.
    pub async fn open(
        master_seed: Zeroizing<[u8; 64]>,
        storage_key: String,
        backend: Arc<P>,
    ) -> SparkResult<Self> {
        let db = match backend.load_blob(&storage_key).await? {
            Some(blob) if !blob.is_empty() => {
                match open_json::<PersistedSparkDb>(&master_seed, STORAGE_DOMAIN_TAG, &blob) {
                    Ok(loaded) => loaded,
                    Err(err) => {
                        // A key switch on the same account key would fail AEAD verification;
                        // surface error rather than silently clobbering, unless callers scope
                        // storage_key by seed fingerprint.
                        return Err(err);
                    }
                }
            }
            _ => PersistedSparkDb {
                version: 1,
                ..PersistedSparkDb::default()
            },
        };
        Ok(Self {
            master_seed,
            storage_key,
            backend,
            db: RwLock::new(db),
            flush_lock: Mutex::new(()),
        })
    }

    async fn flush(&self) -> Result<(), StorageError> {
        let _guard = self.flush_lock.lock().await;
        let snapshot = {
            let db = self.db.read().await;
            seal_json(&self.master_seed, STORAGE_DOMAIN_TAG, &*db)
                .map_err(|e| StorageError::Serialization(e.to_string()))?
        };
        self.backend
            .save_blob(&self.storage_key, &snapshot)
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))
    }

    fn hydrate_payment(db: &PersistedSparkDb, stored: &Payment) -> Payment {
        let mut payment = stored.clone();
        payment.conversion_details = None;

        if let Some(meta) = db.payment_metadata.get(&payment.id) {
            if let Some(status) = &meta.conversion_status {
                payment.conversion_details = Some(ConversionDetails {
                    status: status.clone(),
                    conversions: Vec::new(),
                });
            }
            match &mut payment.details {
                Some(PaymentDetails::Spark {
                    conversion_info, ..
                }) => {
                    if let Some(ci) = &meta.conversion_info {
                        *conversion_info = Some(ci.clone());
                    }
                }
                Some(PaymentDetails::Token {
                    conversion_info, ..
                }) => {
                    if let Some(ci) = &meta.conversion_info {
                        *conversion_info = Some(ci.clone());
                    }
                }
                Some(PaymentDetails::Lightning {
                    description,
                    lnurl_pay_info,
                    lnurl_withdraw_info,
                    conversion_info,
                    ..
                }) => {
                    if let Some(pay_info) = &meta.lnurl_pay_info {
                        *lnurl_pay_info = Some(pay_info.clone());
                    }
                    if let Some(withdraw_info) = &meta.lnurl_withdraw_info {
                        *lnurl_withdraw_info = Some(withdraw_info.clone());
                    }
                    if description.is_none()
                        && let Some(desc) = &meta.lnurl_description
                    {
                        *description = Some(desc.clone());
                    }
                    if let Some(ci) = &meta.conversion_info {
                        *conversion_info = Some(ci.clone());
                    }
                }
                _ => {}
            }
        }

        if let Some(PaymentDetails::Lightning {
            htlc_details,
            lnurl_receive_metadata,
            ..
        }) = &mut payment.details
            && let Some(meta) = db.lnurl_metadata.get(&htlc_details.payment_hash)
        {
            *lnurl_receive_metadata = Some(meta.clone());
        }

        payment
    }

    fn matches_conversion_filter(
        conv_info: Option<&ConversionInfo>,
        filter: &ConversionFilter,
    ) -> bool {
        matches!(
            (filter, conv_info),
            (
                ConversionFilter::AmmRefundNeeded,
                Some(ConversionInfo::Amm {
                    status: ConversionStatus::RefundNeeded,
                    ..
                }),
            ) | (
                ConversionFilter::OrchestraPending,
                Some(ConversionInfo::Orchestra {
                    status: ConversionStatus::Pending,
                    ..
                }),
            ) | (
                ConversionFilter::AmmUnsettled,
                Some(ConversionInfo::Amm {
                    status: ConversionStatus::Pending | ConversionStatus::RefundNeeded,
                    ..
                }),
            )
        )
    }

    fn matches_details_filter(payment: &Payment, filter: &StoragePaymentDetailsFilter) -> bool {
        match (filter, &payment.details) {
            (
                StoragePaymentDetailsFilter::Spark {
                    htlc_status,
                    conversion_filter,
                },
                Some(PaymentDetails::Spark {
                    htlc_details,
                    conversion_info,
                    ..
                }),
            ) => {
                if let Some(statuses) = htlc_status
                    && !statuses.is_empty()
                {
                    let Some(htlc) = htlc_details else {
                        return false;
                    };
                    if !statuses.contains(&htlc.status) {
                        return false;
                    }
                }
                if let Some(cf) = conversion_filter
                    && !Self::matches_conversion_filter(conversion_info.as_ref(), cf)
                {
                    return false;
                }
                true
            }
            (
                StoragePaymentDetailsFilter::Token {
                    conversion_filter,
                    tx_hash,
                    tx_type,
                },
                Some(PaymentDetails::Token {
                    tx_hash: p_tx_hash,
                    tx_type: p_tx_type,
                    conversion_info,
                    ..
                }),
            ) => {
                if let Some(expected_hash) = tx_hash
                    && p_tx_hash != expected_hash
                {
                    return false;
                }
                if let Some(expected_type) = tx_type
                    && p_tx_type != expected_type
                {
                    return false;
                }
                if let Some(cf) = conversion_filter
                    && !Self::matches_conversion_filter(conversion_info.as_ref(), cf)
                {
                    return false;
                }
                true
            }
            (
                StoragePaymentDetailsFilter::Lightning {
                    htlc_status,
                    conversion_filter,
                },
                Some(PaymentDetails::Lightning {
                    htlc_details,
                    conversion_info,
                    ..
                }),
            ) => {
                if let Some(statuses) = htlc_status
                    && !statuses.is_empty()
                    && !statuses.contains(&htlc_details.status)
                {
                    return false;
                }
                if let Some(cf) = conversion_filter
                    && !Self::matches_conversion_filter(conversion_info.as_ref(), cf)
                {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    fn request_includes_nested(req: &StorageListPaymentsRequest) -> bool {
        req.payment_details_filter.iter().flatten().any(|f| {
            matches!(
                f,
                StoragePaymentDetailsFilter::Spark {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                } | StoragePaymentDetailsFilter::Token {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                } | StoragePaymentDetailsFilter::Lightning {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                }
            )
        })
    }

    fn matches_asset_filter(payment: &Payment, asset: &AssetFilter) -> bool {
        match asset {
            AssetFilter::Bitcoin => {
                payment.method != PaymentMethod::Token
                    && !matches!(payment.details, Some(PaymentDetails::Token { .. }))
            }
            AssetFilter::Token { token_identifier } => match &payment.details {
                Some(PaymentDetails::Token { metadata, .. }) => match token_identifier {
                    Some(id) => metadata.identifier == *id,
                    None => true,
                },
                _ => false,
            },
        }
    }

    fn payment_matches_invoice(payment: &Payment, target_invoice: &str) -> bool {
        match &payment.details {
            Some(PaymentDetails::Lightning { invoice, .. }) => invoice == target_invoice,
            Some(PaymentDetails::Spark {
                invoice_details: Some(inv),
                ..
            })
            | Some(PaymentDetails::Token {
                invoice_details: Some(inv),
                ..
            }) => inv.invoice == target_invoice,
            _ => false,
        }
    }

    fn resolve_leaf_recovery(
        db: &PersistedSparkDb,
        row: &StoredLeafRecoveryRow,
    ) -> LeafRecovery {
        let resolve_height = |txid: &str, fallback: u32| -> u32 {
            db.tx_block_heights.get(txid).copied().unwrap_or(fallback)
        };
        LeafRecovery {
            leaf_id: row.leaf_id.clone(),
            chain_checked_at: row.chain_checked_at,
            watchtower_exit_output: row.watchtower_exit_output.as_ref().map(|o| {
                StoredWatchtowerExitOutput {
                    txid: o.txid.clone(),
                    vout: o.vout,
                    amount_sats: o.amount_sats,
                    script_pubkey: o.script_pubkey.clone(),
                    block_height: resolve_height(&o.txid, o.block_height),
                }
            }),
            watchtower_exit_recoveries: row
                .watchtower_exit_recoveries
                .values()
                .map(|r| WatchtowerExitRecovery {
                    txid: r.txid.clone(),
                    transaction_hex: r.transaction_hex.clone(),
                    output_amount_sats: r.output_amount_sats,
                })
                .collect(),
            watchtower_exit_spend: row.watchtower_exit_spend.as_ref().map(|t| {
                ChainTransaction {
                    txid: t.txid.clone(),
                    block_height: resolve_height(&t.txid, t.block_height),
                }
            }),
            unilateral_exit_sweep: row.unilateral_exit_sweep.as_ref().map(|t| {
                ChainTransaction {
                    txid: t.txid.clone(),
                    block_height: resolve_height(&t.txid, t.block_height),
                }
            }),
        }
    }
}

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl<P: SparkBlobStore + 'static> Storage for SparkStoreEngine<P> {
    async fn delete_cached_item(&self, key: String) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.cache.remove(&key);
        }
        self.flush().await
    }

    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError> {
        let db = self.db.read().await;
        Ok(db.cache.get(&key).cloned())
    }

    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.cache.insert(key, value);
        }
        self.flush().await
    }

    async fn list_payments(
        &self,
        request: StorageListPaymentsRequest,
    ) -> Result<Vec<Payment>, StorageError> {
        let db = self.db.read().await;
        let include_nested = Self::request_includes_nested(&request);

        let mut rows: Vec<Payment> = db
            .payments
            .values()
            .filter(|raw| {
                include_nested
                    || db
                        .payment_metadata
                        .get(&raw.id)
                        .and_then(|m| m.parent_payment_id.as_ref())
                        .is_none()
            })
            .map(|raw| Self::hydrate_payment(&db, raw))
            .filter(|p| {
                if let Some(ref types) = request.type_filter
                    && !types.is_empty()
                    && !types.contains(&p.payment_type)
                {
                    return false;
                }
                if let Some(ref statuses) = request.status_filter
                    && !statuses.is_empty()
                    && !statuses.contains(&p.status)
                {
                    return false;
                }
                if let Some(ref asset) = request.asset_filter
                    && !Self::matches_asset_filter(p, asset)
                {
                    return false;
                }
                if let Some(ref details_filters) = request.payment_details_filter
                    && !details_filters.is_empty()
                    && !details_filters
                        .iter()
                        .any(|df| Self::matches_details_filter(p, df))
                {
                    return false;
                }
                if let Some(ref conv_statuses) = request.conversion_status_filter
                    && !conv_statuses.is_empty()
                {
                    let Some(status) = db
                        .payment_metadata
                        .get(&p.id)
                        .and_then(|m| m.conversion_status.as_ref())
                    else {
                        return false;
                    };
                    if !conv_statuses.contains(status) {
                        return false;
                    }
                }
                if let Some(from) = request.from_timestamp
                    && p.timestamp < from
                {
                    return false;
                }
                if let Some(to) = request.to_timestamp
                    && p.timestamp >= to
                {
                    return false;
                }
                true
            })
            .collect();

        if request.sort_ascending.unwrap_or(false) {
            rows.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
        } else {
            rows.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
        }

        let offset = request.offset.unwrap_or(0) as usize;
        if offset >= rows.len() {
            return Ok(Vec::new());
        }
        let sliced = rows.into_iter().skip(offset);
        let result = match request.limit {
            Some(limit) => sliced.take(limit as usize).collect(),
            None => sliced.collect(),
        };
        Ok(result)
    }

    async fn apply_payment_update(&self, payment: Payment) -> Result<bool, StorageError> {
        let (should_write, should_emit) = {
            let mut db = self.db.write().await;
            let stored_status = db.payments.get(&payment.id).map(|p| p.status);
            match stored_status {
                Some(s) if s == payment.status => {
                    db.payments.insert(payment.id.clone(), payment);
                    (true, false)
                }
                Some(s) if s.is_final() => (false, false),
                None | Some(_) => {
                    db.payments.insert(payment.id.clone(), payment);
                    (true, true)
                }
            }
        };
        if should_write {
            self.flush().await?;
        }
        Ok(should_emit)
    }

    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            let entry = db.payment_metadata.entry(payment_id).or_default();
            if metadata.parent_payment_id.is_some() {
                entry.parent_payment_id = metadata.parent_payment_id;
            }
            if metadata.lnurl_pay_info.is_some() {
                entry.lnurl_pay_info = metadata.lnurl_pay_info;
            }
            if metadata.lnurl_withdraw_info.is_some() {
                entry.lnurl_withdraw_info = metadata.lnurl_withdraw_info;
            }
            if metadata.lnurl_description.is_some() {
                entry.lnurl_description = metadata.lnurl_description;
            }
            if metadata.conversion_info.is_some() {
                entry.conversion_info = metadata.conversion_info;
            }
            if metadata.conversion_status.is_some() {
                entry.conversion_status = metadata.conversion_status;
            }
        }
        self.flush().await
    }

    async fn get_payment_by_id(&self, id: String) -> Result<Payment, StorageError> {
        let db = self.db.read().await;
        let raw = db.payments.get(&id).ok_or(StorageError::NotFound)?;
        Ok(Self::hydrate_payment(&db, raw))
    }

    async fn get_payment_by_invoice(
        &self,
        invoice: String,
    ) -> Result<Option<Payment>, StorageError> {
        let db = self.db.read().await;
        let found = db
            .payments
            .values()
            .find(|p| Self::payment_matches_invoice(p, &invoice))
            .map(|p| Self::hydrate_payment(&db, p));
        Ok(found)
    }

    async fn get_payments_by_parent_ids(
        &self,
        parent_payment_ids: Vec<String>,
    ) -> Result<HashMap<String, Vec<Payment>>, StorageError> {
        let db = self.db.read().await;
        let mut out: HashMap<String, Vec<Payment>> = HashMap::new();
        for raw in db.payments.values() {
            if let Some(parent_id) = db
                .payment_metadata
                .get(&raw.id)
                .and_then(|m| m.parent_payment_id.as_ref())
                && parent_payment_ids.contains(parent_id)
            {
                out.entry(parent_id.clone())
                    .or_default()
                    .push(Self::hydrate_payment(&db, raw));
            }
        }
        for children in out.values_mut() {
            children.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
        }
        Ok(out)
    }

    async fn add_deposit(
        &self,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            let key = deposit_key(&txid, vout);
            match db.deposits.get_mut(&key) {
                Some(existing) => {
                    existing.amount_sats = amount_sats;
                    existing.is_mature = is_mature;
                }
                None => {
                    db.deposits.insert(
                        key,
                        DepositInfo {
                            txid,
                            vout,
                            amount_sats,
                            is_mature,
                            refund_tx: None,
                            refund_tx_id: None,
                            refund_state: None,
                            claim_error: None,
                            instant_claim_status: None,
                            max_claim_fee: None,
                        },
                    );
                }
            }
        }
        self.flush().await
    }

    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.deposits.remove(&deposit_key(&txid, vout));
        }
        self.flush().await
    }

    async fn list_deposits(&self) -> Result<Vec<DepositInfo>, StorageError> {
        let db = self.db.read().await;
        Ok(db.deposits.values().cloned().collect())
    }

    async fn update_deposit(
        &self,
        txid: String,
        vout: u32,
        payload: UpdateDepositPayload,
    ) -> Result<(), StorageError> {
        let mut changed = false;
        {
            let mut db = self.db.write().await;
            if let Some(dep) = db.deposits.get_mut(&deposit_key(&txid, vout)) {
                match payload {
                    UpdateDepositPayload::ClaimError { error } => {
                        dep.claim_error = Some(error);
                        changed = true;
                    }
                    UpdateDepositPayload::Refund {
                        refund_txid,
                        refund_tx,
                        state,
                    } => {
                        dep.refund_tx_id = Some(refund_txid);
                        dep.refund_tx = Some(refund_tx);
                        dep.refund_state = Some(state);
                        dep.claim_error = None;
                        changed = true;
                    }
                    UpdateDepositPayload::InstantClaim { status } => {
                        dep.instant_claim_status = Some(status);
                        changed = true;
                    }
                    UpdateDepositPayload::RefundBroadcastState { refund_txid, state } => {
                        if dep.refund_tx_id.as_deref() == Some(refund_txid.as_str()) {
                            dep.refund_state = Some(state);
                            changed = true;
                        }
                    }
                    UpdateDepositPayload::MaxClaimFee { max_fee } => {
                        dep.max_claim_fee = max_fee;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.flush().await?;
        }
        Ok(())
    }

    async fn list_watched_deposit_addresses(
        &self,
    ) -> Result<Vec<WatchedDepositAddress>, StorageError> {
        let db = self.db.read().await;
        let mut list: Vec<WatchedDepositAddress> = db
            .watched_deposit_addresses
            .values()
            .map(WatchedDepositAddress::from)
            .collect();
        list.sort_by(|a, b| {
            b.issued_at
                .cmp(&a.issued_at)
                .then_with(|| a.address.cmp(&b.address))
        });
        Ok(list)
    }

    async fn update_watched_deposit_address(
        &self,
        address: String,
        payload: UpdateWatchedAddressPayload,
    ) -> Result<(), StorageError> {
        let mut changed = false;
        {
            let mut db = self.db.write().await;
            match payload {
                UpdateWatchedAddressPayload::Watch { issued_at } => {
                    db.watched_deposit_addresses.insert(
                        address.clone(),
                        StoredWatchedAddress {
                            address,
                            issued_at,
                            seen: false,
                        },
                    );
                    changed = true;
                }
                UpdateWatchedAddressPayload::Seen => {
                    if let Some(entry) = db.watched_deposit_addresses.get_mut(&address) {
                        entry.seen = true;
                        changed = true;
                    }
                }
                UpdateWatchedAddressPayload::Unwatch { issued_at } => {
                    let matches = db
                        .watched_deposit_addresses
                        .get(&address)
                        .is_some_and(|e| e.issued_at == issued_at);
                    if matches {
                        db.watched_deposit_addresses.remove(&address);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.flush().await?;
        }
        Ok(())
    }

    async fn list_leaf_recoveries(&self) -> Result<Vec<LeafRecovery>, StorageError> {
        let db = self.db.read().await;
        Ok(db
            .leaf_recoveries
            .values()
            .map(|row| Self::resolve_leaf_recovery(&db, row))
            .collect())
    }

    async fn update_leaf_recovery(&self, update: UpdateLeafRecovery) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            if let Some(ref output) = update.watchtower_exit_output {
                db.tx_block_heights
                    .insert(output.txid.clone(), output.block_height);
            }
            if let Some(ref spend) = update.watchtower_exit_spend {
                db.tx_block_heights
                    .insert(spend.txid.clone(), spend.block_height);
            }
            if let Some(ref sweep) = update.unilateral_exit_sweep {
                db.tx_block_heights
                    .insert(sweep.txid.clone(), sweep.block_height);
            }

            let row = db
                .leaf_recoveries
                .entry(update.leaf_id.clone())
                .or_insert_with(|| StoredLeafRecoveryRow {
                    leaf_id: update.leaf_id.clone(),
                    ..StoredLeafRecoveryRow::default()
                });

            if let Some(checked_at) = update.chain_checked_at {
                row.chain_checked_at = Some(
                    row.chain_checked_at
                        .map_or(checked_at, |prev| prev.max(checked_at)),
                );
            }

            if let Some(output) = update.watchtower_exit_output {
                let replaced_outpoint = row
                    .watchtower_exit_output
                    .as_ref()
                    .is_some_and(|prev| prev.txid != output.txid || prev.vout != output.vout);
                if replaced_outpoint {
                    row.watchtower_exit_recoveries.clear();
                    row.watchtower_exit_spend = None;
                }
                row.watchtower_exit_output = Some(StoredExitOutput {
                    txid: output.txid,
                    vout: output.vout,
                    amount_sats: output.amount_sats,
                    script_pubkey: output.script_pubkey,
                    block_height: output.block_height,
                });
            }

            if let Some(recovery) = update.watchtower_exit_recovery {
                row.watchtower_exit_recoveries
                    .entry(recovery.txid.clone())
                    .or_insert(StoredExitRecovery {
                        txid: recovery.txid,
                        transaction_hex: recovery.transaction_hex,
                        output_amount_sats: recovery.output_amount_sats,
                    });
            }

            if let Some(spend) = update.watchtower_exit_spend {
                row.watchtower_exit_spend = Some(StoredChainTx {
                    txid: spend.txid,
                    block_height: spend.block_height,
                });
            }

            if let Some(sweep) = update.unilateral_exit_sweep {
                row.unilateral_exit_sweep = Some(StoredChainTx {
                    txid: sweep.txid,
                    block_height: sweep.block_height,
                });
            }
        }
        self.flush().await
    }

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<SetLnurlMetadataItem>,
    ) -> Result<(), StorageError> {
        if metadata.is_empty() {
            return Ok(());
        }
        {
            let mut db = self.db.write().await;
            for item in metadata {
                db.lnurl_metadata.insert(
                    item.payment_hash,
                    LnurlReceiveMetadata {
                        nostr_zap_request: item.nostr_zap_request,
                        nostr_zap_receipt: item.nostr_zap_receipt,
                        sender_comment: item.sender_comment,
                        lightning_address: item.lightning_address,
                    },
                );
            }
        }
        self.flush().await
    }

    async fn list_contacts(
        &self,
        request: ListContactsRequest,
    ) -> Result<Vec<Contact>, StorageError> {
        let db = self.db.read().await;
        let mut contacts: Vec<Contact> = db.contacts.values().cloned().collect();
        contacts.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let offset = request.offset.unwrap_or(0) as usize;
        if offset >= contacts.len() {
            return Ok(Vec::new());
        }
        let sliced = contacts.into_iter().skip(offset);
        let result = match request.limit {
            Some(limit) => sliced.take(limit as usize).collect(),
            None => sliced.collect(),
        };
        Ok(result)
    }

    async fn get_contact(&self, id: String) -> Result<Contact, StorageError> {
        let db = self.db.read().await;
        db.contacts.get(&id).cloned().ok_or(StorageError::NotFound)
    }

    async fn insert_contact(&self, contact: Contact) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            let mut next = contact;
            if let Some(existing) = db.contacts.get(&next.id) {
                next.created_at = existing.created_at;
            }
            db.contacts.insert(next.id.clone(), next);
        }
        self.flush().await
    }

    async fn delete_contact(&self, id: String) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.contacts.remove(&id);
        }
        self.flush().await
    }

    async fn set_cross_chain_swap(&self, swap: StoredCrossChainSwap) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.cross_chain_swaps
                .insert(swap_key(&swap.provider, &swap.id), swap);
        }
        self.flush().await
    }

    async fn get_cross_chain_swap(
        &self,
        provider: String,
        id: String,
    ) -> Result<Option<StoredCrossChainSwap>, StorageError> {
        let db = self.db.read().await;
        Ok(db.cross_chain_swaps.get(&swap_key(&provider, &id)).cloned())
    }

    async fn list_active_cross_chain_swaps(
        &self,
        provider: String,
    ) -> Result<Vec<StoredCrossChainSwap>, StorageError> {
        let db = self.db.read().await;
        Ok(db
            .cross_chain_swaps
            .values()
            .filter(|s| s.provider == provider && !s.is_terminal)
            .cloned()
            .collect())
    }

    // ── Real-Time Sync Storage Methods ──

    async fn add_outgoing_change(
        &self,
        record: UnversionedRecordChange,
    ) -> Result<u64, StorageError> {
        let local_rev = {
            let mut db = self.db.write().await;
            db.sync_next_outgoing_id = db.sync_next_outgoing_id.saturating_add(1);
            let rev = db.sync_next_outgoing_id;
            db.sync_outgoing.insert(
                rev,
                StoredRecordChange {
                    id: record.id,
                    schema_version: record.schema_version,
                    updated_fields: record.updated_fields,
                    local_revision: rev,
                },
            );
            rev
        };
        self.flush().await?;
        Ok(local_rev)
    }

    async fn complete_outgoing_sync(
        &self,
        record: Record,
        local_revision: u64,
    ) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.sync_outgoing.remove(&local_revision);
            let rev = record.revision;
            let key = record_state_key(&record.id);
            db.sync_state.insert(key, StoredRecord::from(record));
            db.sync_last_revision = db.sync_last_revision.max(rev);
        }
        self.flush().await
    }

    async fn get_pending_outgoing_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<OutgoingChange>, StorageError> {
        let db = self.db.read().await;
        Ok(db
            .sync_outgoing
            .values()
            .take(limit as usize)
            .map(|c| {
                let parent = db.sync_state.get(&record_state_key(&c.id)).map(Record::from);
                OutgoingChange {
                    change: RecordChange::from(c),
                    parent,
                }
            })
            .collect())
    }

    async fn get_last_revision(&self) -> Result<u64, StorageError> {
        let db = self.db.read().await;
        Ok(db.sync_last_revision)
    }

    async fn insert_incoming_records(&self, records: Vec<Record>) -> Result<(), StorageError> {
        if records.is_empty() {
            return Ok(());
        }
        {
            let mut db = self.db.write().await;
            for rec in records {
                let stored = StoredRecord::from(rec);
                if let Some(existing) = db.sync_incoming.iter_mut().find(|r| {
                    r.id.r#type == stored.id.r#type
                        && r.id.data_id == stored.id.data_id
                        && r.revision == stored.revision
                }) {
                    *existing = stored;
                } else {
                    db.sync_incoming.push(stored);
                }
            }
            db.sync_incoming.sort_by(|a, b| {
                a.revision
                    .cmp(&b.revision)
                    .then_with(|| a.id.r#type.cmp(&b.id.r#type))
                    .then_with(|| a.id.data_id.cmp(&b.id.data_id))
            });
        }
        self.flush().await
    }

    async fn delete_incoming_record(&self, record: Record) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            db.sync_incoming.retain(|r| {
                !(r.id.r#type == record.id.r#type
                    && r.id.data_id == record.id.data_id
                    && r.revision == record.revision)
            });
        }
        self.flush().await
    }

    async fn get_incoming_records(&self, limit: u32) -> Result<Vec<IncomingChange>, StorageError> {
        let db = self.db.read().await;
        Ok(db
            .sync_incoming
            .iter()
            .take(limit as usize)
            .map(|r| {
                let old_state = db.sync_state.get(&record_state_key(&r.id)).map(Record::from);
                IncomingChange {
                    new_state: Record::from(r),
                    old_state,
                }
            })
            .collect())
    }

    async fn get_latest_outgoing_change(&self) -> Result<Option<OutgoingChange>, StorageError> {
        let db = self.db.read().await;
        Ok(db.sync_outgoing.values().next_back().map(|c| {
            let parent = db.sync_state.get(&record_state_key(&c.id)).map(Record::from);
            OutgoingChange {
                change: RecordChange::from(c),
                parent,
            }
        }))
    }

    async fn update_record_from_incoming(&self, record: Record) -> Result<(), StorageError> {
        {
            let mut db = self.db.write().await;
            let rev = record.revision;
            let key = record_state_key(&record.id);
            db.sync_state.insert(key, StoredRecord::from(record));
            db.sync_last_revision = db.sync_last_revision.max(rev);
        }
        self.flush().await
    }
}

/// Silence unused import warning for `SparkHtlcStatus` while keeping full match coverage.
const _: Option<SparkHtlcStatus> = None;

#[cfg(test)]
mod tests {
    use super::*;
    use breez_sdk_spark::storage_tests;

    async fn fresh_storage() -> Box<dyn Storage> {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let engine = SparkStoreEngine::open(
            Zeroizing::new([0x42u8; 64]),
            "test_spark_wallet".to_string(),
            backend,
        )
        .await
        .unwrap();
        Box::new(engine)
    }

    #[tokio::test]
    async fn passes_breez_official_storage_conformance_suite() {
        storage_tests::test_sync_storage(fresh_storage().await).await;
        storage_tests::test_storage(fresh_storage().await).await;
        storage_tests::test_watched_deposit_addresses(fresh_storage().await).await;
        storage_tests::test_unclaimed_deposits_crud(fresh_storage().await).await;
        storage_tests::test_deposit_refunds(fresh_storage().await).await;
        storage_tests::test_instant_claim_status(fresh_storage().await).await;
        storage_tests::test_deposit_max_claim_fee(fresh_storage().await).await;
        storage_tests::test_payment_type_filtering(fresh_storage().await).await;
        storage_tests::test_payment_status_filtering(fresh_storage().await).await;
        storage_tests::test_asset_filtering(fresh_storage().await).await;
        storage_tests::test_spark_htlc_status_filtering(fresh_storage().await).await;
        storage_tests::test_conversion_filtering(fresh_storage().await).await;
        storage_tests::test_token_transaction_type_filtering(fresh_storage().await).await;
        storage_tests::test_timestamp_filtering(fresh_storage().await).await;
        storage_tests::test_combined_filters(fresh_storage().await).await;
        storage_tests::test_sort_order(fresh_storage().await).await;
        storage_tests::test_payment_metadata(fresh_storage().await).await;
        storage_tests::test_payment_details_update_persistence(fresh_storage().await).await;
        storage_tests::test_withdraw_details(fresh_storage().await).await;
        storage_tests::test_payment_terminal_status_is_not_replaced(fresh_storage().await).await;
        storage_tests::test_payment_metadata_merge(fresh_storage().await).await;
        storage_tests::test_lightning_htlc_details_and_status_filtering(fresh_storage().await)
            .await;
        storage_tests::test_contacts_crud(fresh_storage().await).await;
        storage_tests::test_cross_chain_swaps_crud(fresh_storage().await).await;
        storage_tests::test_conversion_status_persistence(fresh_storage().await).await;
        storage_tests::test_insert_boltz_conversion_info(fresh_storage().await).await;
        storage_tests::test_update_boltz_status_to_completed(fresh_storage().await).await;
        storage_tests::test_leaf_recoveries(fresh_storage().await).await;
    }

    #[tokio::test]
    async fn persists_and_reloads_encrypted_nbs1_blob_and_rejects_wrong_seed() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed_a = Zeroizing::new([0x11u8; 64]);
        let seed_b = Zeroizing::new([0x22u8; 64]);

        {
            let engine = SparkStoreEngine::open(seed_a.clone(), "acct_a".into(), backend.clone())
                .await
                .unwrap();
            engine
                .set_cached_item("lightning_address".into(), "alice@breez.tips".into())
                .await
                .unwrap();
        }

        let raw = backend.raw_blob("acct_a").expect("blob written");
        assert_eq!(&raw[..4], b"NBS1");
        assert!(
            !String::from_utf8_lossy(&raw).contains("alice@breez.tips"),
            "plaintext must never appear in persisted blob"
        );

        let reloaded = SparkStoreEngine::open(seed_a, "acct_a".into(), backend.clone())
            .await
            .unwrap();
        assert_eq!(
            reloaded
                .get_cached_item("lightning_address".into())
                .await
                .unwrap()
                .as_deref(),
            Some("alice@breez.tips")
        );

        assert!(
            SparkStoreEngine::open(seed_b, "acct_a".into(), backend)
                .await
                .is_err()
        );
    }
}
