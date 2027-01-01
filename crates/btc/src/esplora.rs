//! Trait-based Esplora REST client (`EsploraHttpTransport` + `EsploraClient`) with
//! BIP-84 gap-limit-20 discovery across BOTH external (`0`) and change (`1`) chains,
//! NIP-BC Taproot address scanning, fee estimation, failover + ambiguous-broadcast
//! classification, and on-chain zap verification.
//!
//! Never constructs an unproxied HTTP client inside this crate: native callers inject
//! `nostrblue_platform::http::http_client()` via [`ReqwestEsploraTransport::new`],
//! obeying Tor / SOCKS5h proxy settings (including `.onion` custom Esplora servers).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hd::{Bip84Chain, Bip84WalletKeys, DEFAULT_GAP_LIMIT};
use crate::taproot::NipBcTaprootWatchOnly;
use crate::tx::{BtcUtxo, UtxoDerivation};
use crate::{BtcError, BtcResult};

/// Default mainnet public Esplora REST API endpoints (used with automatic failover ONLY
/// when no custom user Esplora URL is configured).
pub const DEFAULT_ESPLORA_ENDPOINTS: &[&str] = &[
    "https://mempool.space/api",
    "https://blockstream.info/api",
];

/// Platform-agnostic HTTP transport for Esplora REST requests.
///
/// - Native Desktop / Mobile: inject `nostrblue_platform::http::http_client()` into
///   [`ReqwestEsploraTransport::new`] so Tor / SOCKS5h proxies are always honored.
/// - Web Worker WASM (`/btc-worker.js`): inject a JS `fetch()` bridge adapter.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait EsploraHttpTransport: Send + Sync {
    async fn get_text(&self, url: &str) -> BtcResult<String>;
    async fn post_text(&self, url: &str, body: &str) -> BtcResult<String>;
}

/// Native [`EsploraHttpTransport`] adapter wrapping an externally-configured `reqwest::Client`.
///
/// Never constructs a bare `reqwest::Client` internally so proxy/Tor routing is guaranteed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct ReqwestEsploraTransport {
    client: reqwest::Client,
}

#[cfg(not(target_arch = "wasm32"))]
impl ReqwestEsploraTransport {
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[async_trait::async_trait]
impl EsploraHttpTransport for ReqwestEsploraTransport {
    async fn get_text(&self, url: &str) -> BtcResult<String> {
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| BtcError::Transport(format!("GET {url} failed: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BtcError::Transport(format!("reading response body from {url}: {e}")))?;
        if status.as_u16() == 404 {
            return Err(BtcError::NotFound(format!(
                "GET {url} returned HTTP 404: {}",
                text.trim()
            )));
        }
        if !status.is_success() {
            return Err(BtcError::Transport(format!(
                "GET {url} returned HTTP {}: {}",
                status.as_u16(),
                text.trim()
            )));
        }
        Ok(text)
    }

    async fn post_text(&self, url: &str, body: &str) -> BtcResult<String> {
        let resp = self
            .client
            .post(url)
            .header("content-type", "text/plain")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| BtcError::Transport(format!("POST {url} failed: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BtcError::Transport(format!("reading POST body from {url}: {e}")))?;
        if status.is_success() {
            return Ok(text);
        }
        if status.as_u16() == 400 {
            return Err(BtcError::BroadcastRejected(text.trim().to_string()));
        }
        Err(BtcError::Transport(format!(
            "POST {url} returned HTTP {}: {}",
            status.as_u16(),
            text.trim()
        )))
    }
}

/// Esplora transaction confirmation metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraTxStatus {
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub block_height: Option<u64>,
    #[serde(default)]
    pub block_hash: Option<String>,
    #[serde(default)]
    pub block_time: Option<u64>,
}

/// Esplora `/address/:addr/utxo` item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraUtxo {
    pub txid: String,
    pub vout: u32,
    #[serde(default)]
    pub status: EsploraTxStatus,
    pub value: u64,
}

/// Esplora transaction output entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraTxVout {
    #[serde(default)]
    pub scriptpubkey: String,
    #[serde(default)]
    pub scriptpubkey_address: Option<String>,
    #[serde(default)]
    pub value: u64,
}

/// Esplora transaction input entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraTxVin {
    #[serde(default)]
    pub txid: String,
    #[serde(default)]
    pub vout: u32,
    #[serde(default)]
    pub prevout: Option<EsploraTxVout>,
    #[serde(default)]
    pub sequence: u32,
}

/// Esplora `/tx/:txid` or `/address/:addr/txs` record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraTx {
    pub txid: String,
    #[serde(default)]
    pub version: i32,
    #[serde(default)]
    pub locktime: u32,
    #[serde(default)]
    pub vin: Vec<EsploraTxVin>,
    #[serde(default)]
    pub vout: Vec<EsploraTxVout>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub weight: u64,
    #[serde(default)]
    pub fee: u64,
    #[serde(default)]
    pub status: EsploraTxStatus,
}

/// Esplora `/tx/:txid/merkle-proof` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsploraMerkleProof {
    pub block_height: u64,
    pub merkle: Vec<String>,
    pub pos: u64,
}

#[derive(Deserialize)]
struct EsploraBlockHeaderSummary {
    merkle_root: String,
}

/// Normalized Slow / Normal / Fast fee rate tiers in sat/vB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeeRateEstimates {
    /// ~6-block economy confirmation target (sat/vB).
    pub slow_sat_vb: f64,
    /// ~3-block standard confirmation target (sat/vB).
    pub normal_sat_vb: f64,
    /// Next-block priority confirmation target (sat/vB).
    pub fast_sat_vb: f64,
    /// Minimum relay floor (always >= 1.0 sat/vB).
    pub minimum_sat_vb: f64,
}

impl Default for FeeRateEstimates {
    fn default() -> Self {
        Self {
            slow_sat_vb: 2.0,
            normal_sat_vb: 5.0,
            fast_sat_vb: 12.0,
            minimum_sat_vb: 1.0,
        }
    }
}

/// Classified result of broadcasting a raw Bitcoin transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BroadcastOutcome {
    /// Transaction accepted by Esplora (or already known in mempool / chain).
    ConfirmedBroadcast { txid: String, endpoint: String },
    /// Network timeout / 5xx prevented confirmation; spend locks MUST remain held until reconciled!
    Ambiguous { txid: String, reason: String },
}

/// Result of probing Esplora `GET /tx/{txid}` for spend-lock reconciliation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TxLookupStatus {
    /// Transaction is confirmed in a block.
    Confirmed { block_height: Option<u64> },
    /// Transaction is currently present in the Esplora mempool (unconfirmed).
    InMempool,
    /// Every configured Esplora endpoint definitively returned HTTP 404 (not in mempool or chain).
    NotFound,
}

fn is_valid_txid_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Output of a full BIP-84 gap-limit-20 wallet discovery scan across both external and change chains.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryScanResult {
    pub utxos: Vec<BtcUtxo>,
    pub txs: Vec<EsploraTx>,
    pub next_receive_index: u32,
    pub next_change_index: u32,
    pub used_indices: BTreeSet<(u32, u32)>,
    pub spent_indices: BTreeSet<(u32, u32)>,
    pub tip_height: u64,
}

/// On-chain verification outcome for a NIP-BC `kind:8333` zap transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnchainZapVerification {
    pub txid: String,
    pub paid_sats: u64,
    pub meets_min_sats: bool,
    pub confirmed: bool,
    pub confirmations: u64,
    pub block_height: Option<u64>,
    pub spv_verified: bool,
}

/// Esplora REST client supporting custom endpoint isolation (`.onion` / self-hosted) and
/// automatic public failover (`mempool.space/api` -> `blockstream.info/api`).
pub struct EsploraClient<T: EsploraHttpTransport> {
    transport: T,
    endpoints: Vec<String>,
}

impl<T: EsploraHttpTransport> EsploraClient<T> {
    /// Construct an Esplora client.
    ///
    /// **Privacy invariant**: When `custom_endpoint` is `Some(url)` (e.g. self-hosted LAN or
    /// Tor `.onion` Esplora), ONLY `[url]` is queried — NEVER fails over to public clearnet APIs!
    pub fn new(transport: T, custom_endpoint: Option<String>) -> BtcResult<Self> {
        let endpoints = if let Some(custom) = custom_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower = custom.to_ascii_lowercase();
            if !lower.starts_with("https://") && !lower.starts_with("http://") {
                return Err(BtcError::InvalidArgument(
                    "Custom Esplora URL must start with https:// or http://".into(),
                ));
            }
            vec![custom.trim_end_matches('/').to_string()]
        } else {
            DEFAULT_ESPLORA_ENDPOINTS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        };
        Ok(Self {
            transport,
            endpoints,
        })
    }

    pub fn endpoints(&self) -> &[String] {
        &self.endpoints
    }

    async fn get_with_failover(&self, path: &str) -> BtcResult<String> {
        let mut last_err = BtcError::Transport("no Esplora endpoints configured".into());
        for base in &self.endpoints {
            let url = format!("{base}{path}");
            match self.transport.get_text(&url).await {
                Ok(text) => return Ok(text),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    pub async fn fetch_address_utxos(&self, address: &str) -> BtcResult<Vec<EsploraUtxo>> {
        let addr = address.trim();
        let text = self
            .get_with_failover(&format!("/address/{addr}/utxo"))
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid Esplora UTXO JSON: {e}")))
    }

    pub async fn fetch_address_txs(&self, address: &str) -> BtcResult<Vec<EsploraTx>> {
        let addr = address.trim();
        let text = self
            .get_with_failover(&format!("/address/{addr}/txs"))
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid Esplora txs JSON: {e}")))
    }

    pub async fn fetch_tx(&self, txid: &str) -> BtcResult<EsploraTx> {
        let clean = txid.trim().to_ascii_lowercase();
        if !is_valid_txid_hex(&clean) {
            return Err(BtcError::InvalidArgument(
                "txid must be 64 hex characters".into(),
            ));
        }
        let text = self.get_with_failover(&format!("/tx/{clean}")).await?;
        serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid Esplora tx JSON: {e}")))
    }

    /// Probe `GET /tx/{txid}` across configured Esplora endpoints to classify whether a transaction
    /// is confirmed, in the mempool, or definitively absent (`HTTP 404` across every endpoint).
    ///
    /// Fails closed (returns `Err`) if any endpoint returns a transport/parse error while others
    /// returned 404 so transient network issues can never falsely claim `NotFound`.
    pub async fn check_tx_status(&self, txid: &str) -> BtcResult<TxLookupStatus> {
        let clean = txid.trim().to_ascii_lowercase();
        if !is_valid_txid_hex(&clean) {
            return Err(BtcError::InvalidArgument(
                "txid must be 64 hex characters".into(),
            ));
        }
        let mut not_found_count = 0usize;
        let mut last_err: Option<BtcError> = None;

        for base in &self.endpoints {
            let url = format!("{base}/tx/{clean}");
            match self.transport.get_text(&url).await {
                Ok(text) => match serde_json::from_str::<EsploraTx>(&text) {
                    Ok(tx) if tx.txid.trim().eq_ignore_ascii_case(&clean) => {
                        if tx.status.confirmed {
                            return Ok(TxLookupStatus::Confirmed {
                                block_height: tx.status.block_height,
                            });
                        }
                        return Ok(TxLookupStatus::InMempool);
                    }
                    Ok(_) => {
                        last_err = Some(BtcError::Transport(format!(
                            "GET {url} returned mismatched txid"
                        )));
                    }
                    Err(e) => {
                        last_err = Some(BtcError::Transport(format!(
                            "invalid Esplora tx JSON from {url}: {e}"
                        )));
                    }
                },
                Err(BtcError::NotFound(_)) => {
                    not_found_count += 1;
                }
                Err(BtcError::Transport(ref msg)) if msg.contains("HTTP 404") => {
                    not_found_count += 1;
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        if last_err.is_none() && not_found_count == self.endpoints.len() && not_found_count > 0 {
            return Ok(TxLookupStatus::NotFound);
        }
        Err(last_err.unwrap_or_else(|| BtcError::Transport("no Esplora endpoints configured".into())))
    }

    pub async fn fetch_tx_merkle_proof(&self, txid: &str) -> BtcResult<EsploraMerkleProof> {
        let clean = txid.trim().to_ascii_lowercase();
        let text = self
            .get_with_failover(&format!("/tx/{clean}/merkle-proof"))
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid Esplora merkle-proof JSON: {e}")))
    }

    pub async fn fetch_block_merkle_root(&self, block_hash: &str) -> BtcResult<String> {
        let clean = block_hash.trim().to_ascii_lowercase();
        let text = self.get_with_failover(&format!("/block/{clean}")).await?;
        let blk: EsploraBlockHeaderSummary = serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid Esplora block JSON: {e}")))?;
        Ok(blk.merkle_root.trim().to_ascii_lowercase())
    }

    pub async fn fetch_tip_height(&self) -> BtcResult<u64> {
        let text = self.get_with_failover("/blocks/tip/height").await?;
        text.trim()
            .parse::<u64>()
            .map_err(|e| BtcError::Transport(format!("invalid tip height '{}': {e}", text.trim())))
    }

    pub async fn fetch_fee_estimates(&self) -> BtcResult<FeeRateEstimates> {
        let text = self.get_with_failover("/fee-estimates").await?;
        let map: BTreeMap<String, f64> = serde_json::from_str(&text)
            .map_err(|e| BtcError::Transport(format!("invalid fee-estimates JSON: {e}")))?;
        let pick = |keys: &[&str], fallback: f64| -> f64 {
            for k in keys {
                if let Some(&v) = map.get(*k)
                    && v.is_finite()
                    && v >= 1.0
                {
                    return v;
                }
            }
            fallback
        };
        let min_rate = pick(&["144", "504", "1008"], 1.0).max(1.0);
        let slow = pick(&["6", "12", "25"], min_rate).max(1.0);
        let normal = pick(&["3", "4", "6"], slow).max(slow);
        let fast = pick(&["1", "2", "3"], normal).max(normal);
        Ok(FeeRateEstimates {
            slow_sat_vb: slow,
            normal_sat_vb: normal,
            fast_sat_vb: fast,
            minimum_sat_vb: min_rate,
        })
    }

    /// Broadcast a raw signed transaction hex via `POST /tx` with failover and strict
    /// ambiguous-broadcast classification so spend locks are never prematurely released.
    pub async fn broadcast_tx(
        &self,
        raw_tx_hex: &str,
        expected_txid: &str,
    ) -> BtcResult<BroadcastOutcome> {
        let body = raw_tx_hex.trim();
        let norm_txid = expected_txid.trim().to_ascii_lowercase();
        if body.is_empty() || !body.len().is_multiple_of(2) {
            return Err(BtcError::InvalidTransaction("invalid raw tx hex".into()));
        }
        if !is_valid_txid_hex(&norm_txid) {
            return Err(BtcError::InvalidArgument(
                "expected_txid must be 64 hex characters".into(),
            ));
        }

        let mut last_transport_reason: Option<String> = None;
        for base in &self.endpoints {
            let url = format!("{base}/tx");
            match self.transport.post_text(&url, body).await {
                Ok(resp_text) => {
                    let returned = resp_text.trim().to_ascii_lowercase();
                    if is_valid_txid_hex(&returned) && returned == norm_txid {
                        return Ok(BroadcastOutcome::ConfirmedBroadcast {
                            txid: norm_txid,
                            endpoint: base.clone(),
                        });
                    }
                    last_transport_reason = Some(format!(
                        "POST {url} returned HTTP 200 with unexpected response body (expected txid {norm_txid})"
                    ));
                }
                Err(BtcError::BroadcastRejected(msg)) => {
                    let lower = msg.to_ascii_lowercase();
                    if lower.contains("already in block chain")
                        || lower.contains("txn-already-known")
                        || lower.contains("already known")
                    {
                        return Ok(BroadcastOutcome::ConfirmedBroadcast {
                            txid: norm_txid,
                            endpoint: base.clone(),
                        });
                    }
                    return Err(BtcError::BroadcastRejected(msg));
                }
                Err(BtcError::Transport(reason)) => {
                    last_transport_reason = Some(reason);
                }
                Err(other) => return Err(other),
            }
        }

        // Network/5xx or unexpected HTTP 200 ambiguity: probe once whether the tx reached mempool before classifying ambiguous.
        if let Ok(tx) = self.fetch_tx(&norm_txid).await
            && tx.txid.trim().eq_ignore_ascii_case(&norm_txid)
        {
            return Ok(BroadcastOutcome::ConfirmedBroadcast {
                txid: norm_txid,
                endpoint: self.endpoints[0].clone(),
            });
        }

        Ok(BroadcastOutcome::Ambiguous {
            txid: norm_txid,
            reason: last_transport_reason
                .unwrap_or_else(|| "broadcast transport failed without definitive rejection".into()),
        })
    }

    /// Full BIP-84 gap-limit discovery scanning BOTH external (`0`) and change (`1`) chains
    /// until `gap_limit` consecutive unused addresses are observed on each chain.
    pub async fn discover_bip84_wallet(
        &self,
        keys: &Bip84WalletKeys,
        gap_limit: u32,
    ) -> BtcResult<DiscoveryScanResult> {
        let gap = gap_limit.max(1);
        let mut utxos = Vec::new();
        let mut tx_map: BTreeMap<String, EsploraTx> = BTreeMap::new();
        let mut used_indices = BTreeSet::new();
        let mut spent_indices = BTreeSet::new();
        let mut next_receive_index = 0u32;
        let mut next_change_index = 0u32;

        for chain in [Bip84Chain::External, Bip84Chain::Change] {
            let mut idx = 0u32;
            let mut empty_run = 0u32;
            let mut highest_plus_one = 0u32;

            while empty_run < gap {
                let derived = keys.derive_address(chain, idx)?;
                let addr_txs = self.fetch_address_txs(&derived.address).await?;
                let addr_utxos = self.fetch_address_utxos(&derived.address).await?;

                if addr_txs.is_empty() && addr_utxos.is_empty() {
                    empty_run += 1;
                } else {
                    empty_run = 0;
                    highest_plus_one = idx.saturating_add(1);
                    used_indices.insert((chain.as_u32(), idx));

                    let was_spent = addr_txs.iter().any(|tx| {
                        tx.vin.iter().any(|vin| {
                            vin.prevout.as_ref().is_some_and(|p| {
                                p.scriptpubkey
                                    .eq_ignore_ascii_case(&derived.script_pubkey_hex)
                            })
                        })
                    });
                    if was_spent {
                        spent_indices.insert((chain.as_u32(), idx));
                    }

                    for u in addr_utxos {
                        utxos.push(BtcUtxo {
                            txid: u.txid.to_ascii_lowercase(),
                            vout: u.vout,
                            value_sats: u.value,
                            script_pubkey_hex: derived.script_pubkey_hex.clone(),
                            address: derived.address.clone(),
                            confirmed: u.status.confirmed,
                            block_height: u.status.block_height,
                            derivation: UtxoDerivation::Bip84 { chain, index: idx },
                            frozen: false,
                            label: None,
                        });
                    }
                    for tx in addr_txs {
                        tx_map.entry(tx.txid.to_ascii_lowercase()).or_insert(tx);
                    }
                }
                idx = idx.saturating_add(1);
            }

            match chain {
                Bip84Chain::External => next_receive_index = highest_plus_one,
                Bip84Chain::Change => next_change_index = highest_plus_one,
            }
        }

        let tip_height = self.fetch_tip_height().await.unwrap_or(0);
        Ok(DiscoveryScanResult {
            utxos,
            txs: tx_map.into_values().collect(),
            next_receive_index,
            next_change_index,
            used_indices,
            spent_indices,
            tip_height,
        })
    }

    /// Convenience wrapper using [`DEFAULT_GAP_LIMIT`] (`20`).
    pub async fn discover_bip84_wallet_default(
        &self,
        keys: &Bip84WalletKeys,
    ) -> BtcResult<DiscoveryScanResult> {
        self.discover_bip84_wallet(keys, DEFAULT_GAP_LIMIT).await
    }

    /// Scan a deterministic NIP-BC Taproot address (`bc1p…`) for live UTXOs, tx history, and tip height.
    pub async fn scan_nipbc_address(
        &self,
        watch: &NipBcTaprootWatchOnly,
    ) -> BtcResult<(Vec<BtcUtxo>, Vec<EsploraTx>, u64)> {
        let addr = watch.address();
        let spk_hex = hex::encode(watch.script_pubkey().as_bytes());
        let raw_utxos = self.fetch_address_utxos(addr).await?;
        let txs = self.fetch_address_txs(addr).await?;
        let tip_height = self.fetch_tip_height().await.unwrap_or(0);

        let utxos = raw_utxos
            .into_iter()
            .map(|u| BtcUtxo {
                txid: u.txid.to_ascii_lowercase(),
                vout: u.vout,
                value_sats: u.value,
                script_pubkey_hex: spk_hex.clone(),
                address: addr.to_string(),
                confirmed: u.status.confirmed,
                block_height: u.status.block_height,
                derivation: UtxoDerivation::NipBcTaproot,
                frozen: false,
                label: None,
            })
            .collect();
        Ok((utxos, txs, tip_height))
    }

    /// Verify a NIP-BC on-chain zap transaction on Esplora (and cross-check its SPV Merkle proof
    /// against the block header's `merkle_root` when confirmed).
    pub async fn verify_onchain_zap_tx(
        &self,
        txid: &str,
        expected_script_pubkey_hex: &str,
        min_sats: u64,
    ) -> BtcResult<OnchainZapVerification> {
        let norm_txid = txid.trim().to_ascii_lowercase();
        let tx = self.fetch_tx(&norm_txid).await?;
        let paid_sats: u64 = tx
            .vout
            .iter()
            .filter(|o| o.scriptpubkey.eq_ignore_ascii_case(expected_script_pubkey_hex))
            .fold(0u64, |acc, o| acc.saturating_add(o.value));

        let mut confirmations = 0u64;
        let mut spv_verified = false;
        if tx.status.confirmed {
            if let Some(h) = tx.status.block_height {
                if let Ok(tip) = self.fetch_tip_height().await
                    && tip >= h
                {
                    confirmations = tip - h + 1;
                } else {
                    confirmations = 1;
                }
            }
            if let Some(ref block_hash) = tx.status.block_hash
                && let (Ok(proof), Ok(root)) = (
                    self.fetch_tx_merkle_proof(&norm_txid).await,
                    self.fetch_block_merkle_root(block_hash).await,
                )
            {
                spv_verified = verify_merkle_branch(&norm_txid, &root, &proof.merkle, proof.pos);
            }
        }

        Ok(OnchainZapVerification {
            txid: norm_txid,
            paid_sats,
            meets_min_sats: paid_sats >= min_sats,
            confirmed: tx.status.confirmed,
            confirmations,
            block_height: tx.status.block_height,
            spv_verified,
        })
    }
}

fn sha256d_64(buf: &[u8; 64]) -> [u8; 32] {
    let h1 = Sha256::digest(buf);
    let h2 = Sha256::digest(h1);
    let mut out = [0u8; 32];
    out.copy_from_slice(h2.as_slice());
    out
}

fn verify_merkle_branch(
    txid_display: &str,
    merkle_root_display: &str,
    branch: &[String],
    pos: u64,
) -> bool {
    let Ok(mut current) = hex::decode(txid_display.trim()) else {
        return false;
    };
    let Ok(mut expected) = hex::decode(merkle_root_display.trim()) else {
        return false;
    };
    if current.len() != 32 || expected.len() != 32 {
        return false;
    }
    current.reverse();
    expected.reverse();

    let mut cur = [0u8; 32];
    cur.copy_from_slice(&current);
    let mut idx = pos;
    let mut buf = [0u8; 64];
    for sib_hex in branch {
        let Ok(mut sib) = hex::decode(sib_hex.trim()) else {
            return false;
        };
        if sib.len() != 32 {
            return false;
        }
        sib.reverse();
        if (idx & 1) == 1 {
            buf[..32].copy_from_slice(&sib);
            buf[32..].copy_from_slice(&cur);
        } else {
            buf[..32].copy_from_slice(&cur);
            buf[32..].copy_from_slice(&sib);
        }
        cur = sha256d_64(&buf);
        idx >>= 1;
    }
    idx == 0 && cur.as_slice() == expected.as_slice()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct MockEsploraTransport {
        gets: HashMap<String, BtcResult<String>>,
        posts: Mutex<HashMap<String, BtcResult<String>>>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl EsploraHttpTransport for MockEsploraTransport {
        async fn get_text(&self, url: &str) -> BtcResult<String> {
            self.gets
                .get(url)
                .cloned()
                .unwrap_or_else(|| Ok("[]".to_string()))
        }

        async fn post_text(&self, url: &str, _body: &str) -> BtcResult<String> {
            self.posts
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(BtcError::Transport("timeout".into())))
        }
    }

    #[tokio::test]
    async fn discovers_bip84_external_and_change_chains_and_classifies_broadcasts() {
        let keys = Bip84WalletKeys::from_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let ext0 = keys.derive_address(Bip84Chain::External, 0).unwrap();
        let chg1 = keys.derive_address(Bip84Chain::Change, 1).unwrap();
        let base = "https://esplora.example/api";
        let txid_a = "aa".repeat(32);
        let txid_b = "bb".repeat(32);

        let mut gets = HashMap::new();
        gets.insert(format!("{base}/blocks/tip/height"), Ok("890000".into()));
        gets.insert(
            format!("{base}/fee-estimates"),
            Ok(r#"{"1": 18.5, "3": 10.0, "6": 4.5, "144": 1.2}"#.into()),
        );
        gets.insert(
            format!("{base}/address/{}/utxo", ext0.address),
            Ok(format!(
                r#"[{{"txid":"{txid_a}","vout":0,"value":25000,"status":{{"confirmed":true,"block_height":889990}}}}]"#
            )),
        );
        gets.insert(
            format!("{base}/address/{}/txs", ext0.address),
            Ok(format!(
                r#"[{{"txid":"{txid_a}","version":2,"locktime":0,"vin":[],"vout":[{{"scriptpubkey":"{}","value":25000}}],"size":140,"weight":560,"fee":200,"status":{{"confirmed":true,"block_height":889990}}}}]"#,
                ext0.script_pubkey_hex
            )),
        );
        gets.insert(
            format!("{base}/address/{}/utxo", chg1.address),
            Ok(format!(
                r#"[{{"txid":"{txid_b}","vout":1,"value":12000,"status":{{"confirmed":true,"block_height":889995}}}}]"#
            )),
        );
        gets.insert(
            format!("{base}/address/{}/txs", chg1.address),
            Ok(format!(
                r#"[{{"txid":"{txid_b}","version":2,"locktime":0,"vin":[{{"txid":"{txid_a}","vout":0,"prevout":{{"scriptpubkey":"{}","value":12000}},"sequence":4294967293}}],"vout":[],"size":140,"weight":560,"fee":200,"status":{{"confirmed":true,"block_height":889995}}}}]"#,
                chg1.script_pubkey_hex
            )),
        );
        gets.insert(
            format!("{base}/tx/{txid_b}"),
            Err(BtcError::Transport("not found".into())),
        );

        let mut posts = HashMap::new();
        posts.insert(
            format!("{base}/tx"),
            Err(BtcError::Transport("connection reset".into())),
        );

        let client = EsploraClient::new(
            MockEsploraTransport {
                gets,
                posts: Mutex::new(posts),
            },
            Some(base.to_string()),
        )
        .unwrap();

        // Privacy invariant: custom endpoint never falls back to clearnet endpoints
        assert_eq!(client.endpoints(), &[base.to_string()]);

        let disc = client.discover_bip84_wallet(&keys, 3).await.unwrap();
        assert_eq!(disc.next_receive_index, 1);
        assert_eq!(disc.next_change_index, 2);
        assert_eq!(disc.utxos.len(), 2);
        assert!(disc.spent_indices.contains(&(1, 1)));
        assert_eq!(disc.tip_height, 890_000);

        let fees = client.fetch_fee_estimates().await.unwrap();
        assert_eq!(fees.fast_sat_vb, 18.5);
        assert_eq!(fees.normal_sat_vb, 10.0);
        assert_eq!(fees.slow_sat_vb, 4.5);

        let outcome = client.broadcast_tx("02000000", &txid_b).await.unwrap();
        assert!(matches!(outcome, BroadcastOutcome::Ambiguous { .. }));
    }

    #[tokio::test]
    async fn broadcast_tx_rejects_non_matching_http_200_bodies_as_ambiguous() {
        let base = "https://esplora.example/api";
        let expected_txid = "ab".repeat(32);
        let wrong_txid = "cd".repeat(32);

        for bogus_body in [
            "",
            "   ",
            "<html><body>Captive portal login</body></html>",
            &wrong_txid,
            "not-a-txid",
        ] {
            let mut gets = HashMap::new();
            gets.insert(
                format!("{base}/tx/{expected_txid}"),
                Err(BtcError::NotFound("HTTP 404".into())),
            );
            let mut posts = HashMap::new();
            posts.insert(format!("{base}/tx"), Ok(bogus_body.to_string()));

            let client = EsploraClient::new(
                MockEsploraTransport {
                    gets,
                    posts: Mutex::new(posts),
                },
                Some(base.to_string()),
            )
            .unwrap();
            let outcome = client.broadcast_tx("02000000", &expected_txid).await.unwrap();
            assert!(
                matches!(outcome, BroadcastOutcome::Ambiguous { ref txid, .. } if txid == &expected_txid),
                "bogus HTTP 200 body '{bogus_body}' must classify as Ambiguous"
            );
        }

        // Exact matching 64-hex txid (case-insensitive / whitespace-trimmed) confirms cleanly
        let mut posts = HashMap::new();
        posts.insert(
            format!("{base}/tx"),
            Ok(format!("  {} \n", expected_txid.to_ascii_uppercase())),
        );
        let client = EsploraClient::new(
            MockEsploraTransport {
                gets: HashMap::new(),
                posts: Mutex::new(posts),
            },
            Some(base.to_string()),
        )
        .unwrap();
        let ok = client.broadcast_tx("02000000", &expected_txid).await.unwrap();
        assert_eq!(
            ok,
            BroadcastOutcome::ConfirmedBroadcast {
                txid: expected_txid,
                endpoint: base.to_string(),
            }
        );
    }

    #[tokio::test]
    async fn check_tx_status_classifies_confirmed_mempool_not_found_and_errors() {
        let base = "https://esplora.example/api";
        let tx_conf = "11".repeat(32);
        let tx_mem = "22".repeat(32);
        let tx_404 = "33".repeat(32);
        let tx_err = "44".repeat(32);

        let mut gets = HashMap::new();
        gets.insert(
            format!("{base}/tx/{tx_conf}"),
            Ok(format!(
                r#"{{"txid":"{tx_conf}","version":2,"locktime":0,"vin":[],"vout":[],"size":110,"weight":440,"fee":200,"status":{{"confirmed":true,"block_height":890001}}}}"#
            )),
        );
        gets.insert(
            format!("{base}/tx/{tx_mem}"),
            Ok(format!(
                r#"{{"txid":"{tx_mem}","version":2,"locktime":0,"vin":[],"vout":[],"size":110,"weight":440,"fee":200,"status":{{"confirmed":false}}}}"#
            )),
        );
        gets.insert(
            format!("{base}/tx/{tx_404}"),
            Err(BtcError::NotFound("GET returned HTTP 404".into())),
        );
        gets.insert(
            format!("{base}/tx/{tx_err}"),
            Err(BtcError::Transport("503 service unavailable".into())),
        );

        let client = EsploraClient::new(
            MockEsploraTransport {
                gets,
                posts: Mutex::new(HashMap::new()),
            },
            Some(base.to_string()),
        )
        .unwrap();

        assert_eq!(
            client.check_tx_status(&tx_conf).await.unwrap(),
            TxLookupStatus::Confirmed {
                block_height: Some(890_001)
            }
        );
        assert_eq!(
            client.check_tx_status(&tx_mem).await.unwrap(),
            TxLookupStatus::InMempool
        );
        assert_eq!(
            client.check_tx_status(&tx_404).await.unwrap(),
            TxLookupStatus::NotFound
        );
        assert!(client.check_tx_status(&tx_err).await.is_err());
    }
}
