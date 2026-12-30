//! Unified pure-Rust encrypted `breez_sdk_spark::Storage` implementation
//! backed by a single `SparkBlobStore` abstraction (`NBS2` XChaCha20-Poly1305 AEAD,
//! backward-compatible with legacy `NBS1`).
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

    /// Stage a state mutation against a cloned snapshot under `flush_lock`,
    /// AEAD-seal and persist it via `backend.save_blob`, and commit to `self.db`
    /// ONLY after `save_blob` succeeds so memory and persisted storage never diverge.
    async fn commit_mutation<R, F>(&self, mutate: F) -> Result<R, StorageError>
    where
        F: FnOnce(&mut PersistedSparkDb) -> (bool, R),
    {
        let _guard = self.flush_lock.lock().await;
        let mut staged = self.db.read().await.clone();
        let (changed, result) = mutate(&mut staged);
        if !changed {
            return Ok(result);
        }
        let snapshot = seal_json(&self.master_seed, STORAGE_DOMAIN_TAG, &staged)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        self.backend
            .save_blob(&self.storage_key, &snapshot)
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))?;
        *self.db.write().await = staged;
        Ok(result)
    }

    /// `COALESCE`-style merge matching `breez-sdk-spark`'s SQLite storage upsert rules:
    /// a later update with `details: None` or partial optional fields (`preimage: None`,
    /// `invoice_details: None`, `htlc_details: None`, etc.) never wipes previously
    /// persisted payment details or preimages.
    fn merge_payment_details(existing: &Payment, incoming: &mut Payment) {
        if incoming.conversion_details.is_none() {
            incoming.conversion_details = existing.conversion_details.clone();
        }
        match (&existing.details, &mut incoming.details) {
            (Some(prev), dst @ None) => {
                *dst = Some(prev.clone());
            }
            (
                Some(PaymentDetails::Spark {
                    invoice_details: prev_inv,
                    htlc_details: prev_htlc,
                    conversion_info: prev_conv,
                }),
                Some(PaymentDetails::Spark {
                    invoice_details: next_inv,
                    htlc_details: next_htlc,
                    conversion_info: next_conv,
                }),
            ) => {
                if next_inv.is_none() {
                    *next_inv = prev_inv.clone();
                }
                match (prev_htlc, next_htlc) {
                    (Some(p), dst @ None) => *dst = Some(p.clone()),
                    (Some(p), Some(n)) => {
                        if n.preimage.is_none() {
                            n.preimage = p.preimage.clone();
                        }
                        if n.expiry_time == 0 && p.expiry_time > 0 {
                            n.expiry_time = p.expiry_time;
                        }
                    }
                    _ => {}
                }
                if next_conv.is_none() {
                    *next_conv = prev_conv.clone();
                }
            }
            (
                Some(PaymentDetails::Token {
                    invoice_details: prev_inv,
                    conversion_info: prev_conv,
                    ..
                }),
                Some(PaymentDetails::Token {
                    invoice_details: next_inv,
                    conversion_info: next_conv,
                    ..
                }),
            ) => {
                if next_inv.is_none() {
                    *next_inv = prev_inv.clone();
                }
                if next_conv.is_none() {
                    *next_conv = prev_conv.clone();
                }
            }
            (
                Some(PaymentDetails::Lightning {
                    description: prev_desc,
                    htlc_details: prev_htlc,
                    lnurl_pay_info: prev_pay,
                    lnurl_withdraw_info: prev_wd,
                    lnurl_receive_metadata: prev_recv,
                    conversion_info: prev_conv,
                    ..
                }),
                Some(PaymentDetails::Lightning {
                    description: next_desc,
                    htlc_details: next_htlc,
                    lnurl_pay_info: next_pay,
                    lnurl_withdraw_info: next_wd,
                    lnurl_receive_metadata: next_recv,
                    conversion_info: next_conv,
                    ..
                }),
            ) => {
                if next_desc.is_none() {
                    *next_desc = prev_desc.clone();
                }
                if next_htlc.preimage.is_none() {
                    next_htlc.preimage = prev_htlc.preimage.clone();
                }
                if next_htlc.expiry_time == 0 && prev_htlc.expiry_time > 0 {
                    next_htlc.expiry_time = prev_htlc.expiry_time;
                }
                if next_pay.is_none() {
                    *next_pay = prev_pay.clone();
                }
                if next_wd.is_none() {
                    *next_wd = prev_wd.clone();
                }
                if next_recv.is_none() {
                    *next_recv = prev_recv.clone();
                }
                if next_conv.is_none() {
                    *next_conv = prev_conv.clone();
                }
            }
            _ => {}
        }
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
        self.commit_mutation(|db| (db.cache.remove(&key).is_some(), ()))
            .await
    }

    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError> {
        let db = self.db.read().await;
        Ok(db.cache.get(&key).cloned())
    }

    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError> {
        self.commit_mutation(|db| {
            if db.cache.get(&key).map(String::as_str) == Some(value.as_str()) {
                return (false, ());
            }
            db.cache.insert(key, value);
            (true, ())
        })
        .await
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

    async fn apply_payment_update(&self, mut payment: Payment) -> Result<bool, StorageError> {
        self.commit_mutation(|db| {
            let existing = db.payments.get(&payment.id);
            let stored_status = existing.map(|p| p.status);
            match stored_status {
                Some(s) if s == payment.status => {
                    if let Some(prev) = existing {
                        Self::merge_payment_details(prev, &mut payment);
                    }
                    db.payments.insert(payment.id.clone(), payment);
                    (true, false)
                }
                Some(s) if s.is_final() => (false, false),
                None | Some(_) => {
                    if let Some(prev) = existing {
                        Self::merge_payment_details(prev, &mut payment);
                    }
                    db.payments.insert(payment.id.clone(), payment);
                    (true, true)
                }
            }
        })
        .await
    }

    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<(), StorageError> {
        self.commit_mutation(|db| {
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
            (true, ())
        })
        .await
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
        self.commit_mutation(|db| {
            let key = deposit_key(&txid, vout);
            match db.deposits.get_mut(&key) {
                Some(existing) => {
                    if existing.amount_sats == amount_sats && existing.is_mature == is_mature {
                        return (false, ());
                    }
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
            (true, ())
        })
        .await
    }

    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError> {
        self.commit_mutation(|db| (db.deposits.remove(&deposit_key(&txid, vout)).is_some(), ()))
            .await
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
        self.commit_mutation(|db| {
            let mut changed = false;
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
            (changed, ())
        })
        .await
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
        self.commit_mutation(|db| {
            let mut changed = false;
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
            (changed, ())
        })
        .await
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
        self.commit_mutation(|db| {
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
            (true, ())
        })
        .await
    }

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<SetLnurlMetadataItem>,
    ) -> Result<(), StorageError> {
        if metadata.is_empty() {
            return Ok(());
        }
        self.commit_mutation(|db| {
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
            (true, ())
        })
        .await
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
        self.commit_mutation(|db| {
            let mut next = contact;
            if let Some(existing) = db.contacts.get(&next.id) {
                next.created_at = existing.created_at;
            }
            db.contacts.insert(next.id.clone(), next);
            (true, ())
        })
        .await
    }

    async fn delete_contact(&self, id: String) -> Result<(), StorageError> {
        self.commit_mutation(|db| (db.contacts.remove(&id).is_some(), ()))
            .await
    }

    async fn set_cross_chain_swap(&self, swap: StoredCrossChainSwap) -> Result<(), StorageError> {
        self.commit_mutation(|db| {
            db.cross_chain_swaps
                .insert(swap_key(&swap.provider, &swap.id), swap);
            (true, ())
        })
        .await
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
        self.commit_mutation(|db| {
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
            (true, rev)
        })
        .await
    }

    async fn complete_outgoing_sync(
        &self,
        record: Record,
        local_revision: u64,
    ) -> Result<(), StorageError> {
        self.commit_mutation(|db| {
            db.sync_outgoing.remove(&local_revision);
            let rev = record.revision;
            let key = record_state_key(&record.id);
            db.sync_state.insert(key, StoredRecord::from(record));
            db.sync_last_revision = db.sync_last_revision.max(rev);
            (true, ())
        })
        .await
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
        self.commit_mutation(|db| {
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
            (true, ())
        })
        .await
    }

    async fn delete_incoming_record(&self, record: Record) -> Result<(), StorageError> {
        self.commit_mutation(|db| {
            let before = db.sync_incoming.len();
            db.sync_incoming.retain(|r| {
                !(r.id.r#type == record.id.r#type
                    && r.id.data_id == record.id.data_id
                    && r.revision == record.revision)
            });
            (db.sync_incoming.len() != before, ())
        })
        .await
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
        self.commit_mutation(|db| {
            let rev = record.revision;
            let key = record_state_key(&record.id);
            db.sync_state.insert(key, StoredRecord::from(record));
            db.sync_last_revision = db.sync_last_revision.max(rev);
            (true, ())
        })
        .await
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
    async fn persists_and_reloads_encrypted_nbs2_blob_and_rejects_wrong_seed() {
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
        assert_eq!(&raw[..4], b"NBS2");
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

    struct ToggleFailBlobStore {
        inner: InMemorySparkBlobStore,
        fail_saves: std::sync::atomic::AtomicBool,
    }

    impl ToggleFailBlobStore {
        fn new() -> Self {
            Self {
                inner: InMemorySparkBlobStore::new(),
                fail_saves: std::sync::atomic::AtomicBool::new(false),
            }
        }

        fn set_fail_saves(&self, fail: bool) {
            self.fail_saves
                .store(fail, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl SparkBlobStore for ToggleFailBlobStore {
        async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>> {
            self.inner.load_blob(key).await
        }

        async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()> {
            if self.fail_saves.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(crate::error::SparkError::Storage(
                    "simulated disk full / IDB quota failure".into(),
                ));
            }
            self.inner.save_blob(key, data).await
        }

        async fn delete_blob(&self, key: &str) -> SparkResult<()> {
            self.inner.delete_blob(key).await
        }
    }

    #[tokio::test]
    async fn rolls_back_in_memory_state_when_save_blob_fails() {
        let backend = Arc::new(ToggleFailBlobStore::new());
        let seed = Zeroizing::new([0x77u8; 64]);
        let engine = SparkStoreEngine::open(seed.clone(), "rollback_test".into(), backend.clone())
            .await
            .unwrap();

        engine
            .set_cached_item("k".into(), "initial".into())
            .await
            .unwrap();
        engine
            .add_deposit("tx1".into(), 0, 50_000, false)
            .await
            .unwrap();

        // Simulate persistence failure: every mutation MUST fail and leave in-memory state unchanged.
        backend.set_fail_saves(true);
        assert!(
            engine
                .set_cached_item("k".into(), "mutated".into())
                .await
                .is_err()
        );
        assert_eq!(
            engine.get_cached_item("k".into()).await.unwrap().as_deref(),
            Some("initial")
        );

        assert!(
            engine
                .add_deposit("tx2".into(), 1, 99_000, true)
                .await
                .is_err()
        );
        assert_eq!(engine.list_deposits().await.unwrap().len(), 1);

        let failed_payment = Payment {
            id: "pay_rollback".into(),
            payment_type: breez_sdk_spark::PaymentType::Send,
            status: breez_sdk_spark::PaymentStatus::Pending,
            amount: 1_000,
            fees: 5,
            timestamp: 1_750_000_000,
            method: PaymentMethod::Lightning,
            details: None,
            conversion_details: None,
        };
        assert!(engine.apply_payment_update(failed_payment).await.is_err());
        assert!(engine
            .get_payment_by_id("pay_rollback".into())
            .await
            .is_err());

        // Re-opening from backend matches in-memory state identically.
        let reopened = SparkStoreEngine::open(seed, "rollback_test".into(), backend)
            .await
            .unwrap();
        assert_eq!(
            reopened
                .get_cached_item("k".into())
                .await
                .unwrap()
                .as_deref(),
            Some("initial")
        );
        assert_eq!(reopened.list_deposits().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn coalesce_payment_update_preserves_preimage_and_details() {
        use breez_sdk_spark::{
            PaymentStatus, PaymentTokenMetadata, PaymentType, SparkHtlcDetails,
            SparkInvoicePaymentDetails, TokenTransactionType,
        };

        let storage = fresh_storage().await;

        // 1. Lightning payment: later update with `preimage: None` / `description: None` or `details: None`
        //    must NEVER wipe stored preimage, description, or details.
        let ln_initial = Payment {
            id: "ln_coalesce".into(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Pending,
            amount: 10_000,
            fees: 15,
            timestamp: 1_750_000_000,
            method: PaymentMethod::Lightning,
            details: Some(PaymentDetails::Lightning {
                description: Some("espresso".into()),
                invoice: "lnbc100u1test".into(),
                destination_pubkey: "02abcd".into(),
                htlc_details: SparkHtlcDetails {
                    payment_hash: "aa".repeat(32),
                    preimage: Some("bb".repeat(32)),
                    expiry_time: 1_750_003_600,
                    status: SparkHtlcStatus::PreimageShared,
                },
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(ln_initial).await.unwrap();

        let ln_partial = Payment {
            id: "ln_coalesce".into(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 10_000,
            fees: 15,
            timestamp: 1_750_000_001,
            method: PaymentMethod::Lightning,
            details: Some(PaymentDetails::Lightning {
                description: None,
                invoice: "lnbc100u1test".into(),
                destination_pubkey: "02abcd".into(),
                htlc_details: SparkHtlcDetails {
                    payment_hash: "aa".repeat(32),
                    preimage: None,
                    expiry_time: 0,
                    status: SparkHtlcStatus::PreimageShared,
                },
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(ln_partial).await.unwrap();

        // Another same-status update with `details: None` must still keep full Lightning details.
        let ln_no_details = Payment {
            id: "ln_coalesce".into(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 10_000,
            fees: 15,
            timestamp: 1_750_000_002,
            method: PaymentMethod::Lightning,
            details: None,
            conversion_details: None,
        };
        storage.apply_payment_update(ln_no_details).await.unwrap();

        let loaded = storage.get_payment_by_id("ln_coalesce".into()).await.unwrap();
        match loaded.details {
            Some(PaymentDetails::Lightning {
                description,
                htlc_details,
                ..
            }) => {
                assert_eq!(description.as_deref(), Some("espresso"));
                assert_eq!(htlc_details.preimage.as_deref(), Some("bb".repeat(32).as_str()));
                assert_eq!(htlc_details.expiry_time, 1_750_003_600);
            }
            other => panic!("expected preserved Lightning details, got {other:?}"),
        }

        // 2. Spark payment: `invoice_details` and `htlc_details` preserved on None update.
        let spark_initial = Payment {
            id: "spark_coalesce".into(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 25_000,
            fees: 0,
            timestamp: 1_750_000_010,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: Some(SparkInvoicePaymentDetails {
                    description: Some("rent".into()),
                    invoice: "spark1test".into(),
                }),
                htlc_details: Some(SparkHtlcDetails {
                    payment_hash: "cc".repeat(32),
                    preimage: Some("dd".repeat(32)),
                    expiry_time: 1_750_005_000,
                    status: SparkHtlcStatus::PreimageShared,
                }),
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(spark_initial).await.unwrap();

        let spark_partial = Payment {
            id: "spark_coalesce".into(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 25_000,
            fees: 0,
            timestamp: 1_750_000_011,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(spark_partial).await.unwrap();

        let loaded_spark = storage
            .get_payment_by_id("spark_coalesce".into())
            .await
            .unwrap();
        match loaded_spark.details {
            Some(PaymentDetails::Spark {
                invoice_details,
                htlc_details,
                ..
            }) => {
                assert_eq!(
                    invoice_details.as_ref().and_then(|i| i.description.as_deref()),
                    Some("rent")
                );
                assert_eq!(
                    htlc_details.as_ref().and_then(|h| h.preimage.as_deref()),
                    Some("dd".repeat(32).as_str())
                );
            }
            other => panic!("expected preserved Spark details, got {other:?}"),
        }

        // 3. Token payment: `invoice_details` preserved on None update.
        let tok_meta = PaymentTokenMetadata {
            identifier: "btkn1test".into(),
            issuer_public_key: "02ee".into(),
            name: "USD".into(),
            ticker: "USDB".into(),
            decimals: 6,
            max_supply: 1_000_000,
            is_freezable: false,
        };
        let tok_initial = Payment {
            id: "tok_coalesce".into(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 5_000_000,
            fees: 0,
            timestamp: 1_750_000_020,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: tok_meta.clone(),
                tx_hash: "tokhash".into(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: Some(SparkInvoicePaymentDetails {
                    description: Some("tok-memo".into()),
                    invoice: "spark1tok".into(),
                }),
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(tok_initial).await.unwrap();

        let tok_partial = Payment {
            id: "tok_coalesce".into(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 5_000_000,
            fees: 0,
            timestamp: 1_750_000_021,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: tok_meta,
                tx_hash: "tokhash".into(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };
        storage.apply_payment_update(tok_partial).await.unwrap();

        let loaded_tok = storage
            .get_payment_by_id("tok_coalesce".into())
            .await
            .unwrap();
        match loaded_tok.details {
            Some(PaymentDetails::Token {
                invoice_details, ..
            }) => {
                assert_eq!(
                    invoice_details.as_ref().and_then(|i| i.description.as_deref()),
                    Some("tok-memo")
                );
            }
            other => panic!("expected preserved Token invoice_details, got {other:?}"),
        }
    }
}
