//! Stateless Scruple (`XSL` / `℈`) Electrum JSON-RPC 2.0 client.
//!
//! Works identically across Web (WASM via CORS), Linux Desktop (honoring
//! configured HTTP/SOCKS5 proxy), and Android via `nostrblue_platform::http`.
//!
//! Verified against live `https://electrum.scruple.money/` responses:
//! - `GET /health`
//! - `POST /` JSON-RPC 2.0 `server.features`
//! - `POST /` JSON-RPC 2.0 `blockchain.transaction.get [txid, true]`
//! - `POST /` JSON-RPC 2.0 batch `[blockchain.address.get_history, blockchain.address.get_mempool]`

use nostrblue_platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ADDRESS_DISCOVERY_TXS: usize = 5;

fn is_loopback_electrum_host(host_unbracketed: &str) -> bool {
    host_unbracketed.eq_ignore_ascii_case("localhost")
        || host_unbracketed == "127.0.0.1"
        || host_unbracketed == "::1"
}

/// Validate a Scruple Electrum endpoint URL against SSRF / unsafe schemes (`P1-2`, `P2-11`).
/// - Rejects embedded credentials (`user:pass@host`), non-public IPv4/IPv6 (including
///   IPv4-mapped/compatible, NAT64, 6to4, Teredo, IETF `192.0.0.0/24`, reserved `240.0.0.0/4`),
///   and internal hostnames (`.local`, `.internal`, `.localhost`, `.home.arpa`, single-label hosts).
/// - Permits public `https://`, loopback `http://localhost`/`127.0.0.1`/`[::1]`, and `http://*.onion`
///   when a SOCKS5/Tor proxy is active.
pub fn validate_electrum_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Scruple Electrum URL is empty.".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid Electrum URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Scruple Electrum URL must not contain embedded credentials.".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Scruple Electrum URL must not contain query or fragment components.".to_string());
    }
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| "Electrum URL must include a hostname.".to_string())?;
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    let is_loopback = is_loopback_electrum_host(host_unbracketed);
    let is_onion = host_unbracketed
        .trim_end_matches('.')
        .to_ascii_lowercase()
        .ends_with(".onion");
    match scheme {
        "https" => {
            if !is_loopback {
                if let Ok(ip) = host_unbracketed.parse::<std::net::IpAddr>() {
                    if nostrblue_protocol::validation::is_non_public_ip(ip)
                        || nostrblue_protocol::scruple_types::is_non_public_ip(ip)
                    {
                        return Err(format!(
                            "Scruple Electrum URL host '{host}' resolves to a private or non-public IP address."
                        ));
                    }
                } else if !nostrblue_protocol::validation::is_public_host(&parsed) {
                    return Err(format!(
                        "Scruple Electrum URL host '{host}' is a private or internal hostname."
                    ));
                }
            }
        }
        "http" if is_loopback => {}
        "http" if is_onion && nostrblue_platform::http::is_proxy_active() => {}
        "http" if is_onion => {
            return Err(
                "Tor .onion Electrum URLs require an active SOCKS5/Tor proxy in Network Settings."
                    .to_string(),
            );
        }
        _ => {
            return Err(
                "Scruple Electrum URL must use https:// (or http://localhost for a local node)."
                    .to_string(),
            );
        }
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Build an HTTP client for `base_url` with native DNS resolution & public-IP pinning
/// (defending against DNS-rebinding SSRF on non-loopback clearnet hosts while honoring
/// SOCKS5h/Tor proxy routing without local DNS leaks).
async fn electrum_http_client(base_url: &str) -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let parsed =
            url::Url::parse(base_url).map_err(|e| format!("Invalid Electrum URL: {e}"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "Electrum URL must include a hostname.".to_string())?;
        let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
        let is_onion = host_unbracketed
            .trim_end_matches('.')
            .to_ascii_lowercase()
            .ends_with(".onion");
        if is_loopback_electrum_host(host_unbracketed)
            || is_onion
            || nostrblue_platform::http::is_full_proxy_active()
        {
            return http_client().map_err(|e| format!("HTTP client error: {e}"));
        }
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs = nostrblue_platform::http::resolve_and_validate_public_host(
            host_unbracketed,
            port,
            |ip| {
                nostrblue_protocol::validation::is_non_public_ip(ip)
                    || nostrblue_protocol::scruple_types::is_non_public_ip(ip)
            },
        )
        .await?;
        nostrblue_platform::http::pinned_http_client(
            host_unbracketed,
            &addrs,
            false,
            nostrblue_platform::http::REQUEST_TIMEOUT,
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = base_url;
        http_client().map_err(|e| format!("HTTP client error: {e}"))
    }
}

/// Validate a Scruple Block Explorer base URL (`https://` or loopback `http://`).
pub fn validate_explorer_url(raw: &str) -> Result<String, String> {
    validate_electrum_url(raw)
}

/// Build an explorer link for a Scruple transaction ID.
pub fn tx_explorer_url(base_url: &str, txid: &str) -> Option<String> {
    let clean = validate_explorer_url(base_url).ok()?;
    let txid = txid.trim().to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("{clean}/tx/{txid}"))
}

/// Build an explorer link for a Scruple address.
pub fn address_explorer_url(base_url: &str, address: &str) -> Option<String> {
    let clean = validate_explorer_url(base_url).ok()?;
    let addr = address.trim();
    if addr.is_empty() || addr.contains(['/', '?', '#', ' ']) {
        return None;
    }
    Some(format!("{clean}/address/{addr}"))
}

/// `GET /health` snapshot from `scruple-electrum`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleHealth {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub network: String,
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub node_height: u64,
    #[serde(default)]
    pub synced: bool,
    #[serde(default)]
    pub tip_hash: Option<String>,
    #[serde(default)]
    pub mempool_txs: u64,
}

/// Single output inside verbose `blockchain.transaction.get [txid, true]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleTxOutput {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub amount: u64,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub addr_hash: String,
    #[serde(default)]
    pub addr_version: u8,
}

/// Verbose transaction returned by `blockchain.transaction.get [txid, true]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleTransaction {
    #[serde(default)]
    pub txid: String,
    #[serde(default)]
    pub block_hash: Option<String>,
    #[serde(default)]
    pub block_height: Option<u64>,
    #[serde(default)]
    pub confirmations: u32,
    #[serde(default)]
    pub double_spend_detected: bool,
    #[serde(default)]
    pub fee: Option<u64>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub hex: Option<String>,
    #[serde(default)]
    pub outputs: Vec<ScrupleTxOutput>,
}

/// Server identity & chain parameters returned by `server.features`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleServerFeatures {
    #[serde(default)]
    pub network: String,
    #[serde(default)]
    pub genesis_hash: Option<String>,
}

/// History item returned by `blockchain.address.get_history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleAddressHistoryItem {
    #[serde(default)]
    pub tx_hash: String,
    #[serde(default)]
    pub height: i64,
    #[serde(default)]
    pub fee: Option<u64>,
    #[serde(default)]
    pub net_delta: i64,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub is_coinbase: bool,
    #[serde(default)]
    pub tx_index: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct AddressHistoryResponse {
    #[serde(default)]
    items: Vec<ScrupleAddressHistoryItem>,
}

#[derive(Clone, Debug, Deserialize)]
struct MempoolEntry {
    #[serde(default, alias = "txid")]
    tx_hash: String,
}

/// Batched address activity (`get_history` + `get_mempool`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleAddressActivity {
    pub history: Vec<ScrupleAddressHistoryItem>,
    pub mempool_tx_hashes: Vec<String>,
}

/// Outcome of verifying a Scruple on-chain payment against `scruple-electrum`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScruplePaymentVerification {
    NotFound,
    /// Critical 0-conf DSProof double-spend alert — seller MUST NOT release BTC!
    DoubleSpendDetected {
        txid: String,
        received_grains: u64,
    },
    /// Transaction exists on-chain/mempool, but none of its outputs pay the seller's `addr_hash`.
    WrongAddress {
        txid: String,
    },
    /// Transaction pays the seller's address, but with fewer grains than required.
    Underpaid {
        txid: String,
        received_grains: u64,
        expected_grains: u64,
        confirmations: u32,
    },
    /// Valid unconfirmed mempool transaction with full amount (and no DSProof detected).
    Unconfirmed {
        txid: String,
        received_grains: u64,
    },
    /// Transaction predates the trade/order or is already bound to another trade/order (replay protection).
    StaleOrReplayed {
        txid: String,
        reason: String,
    },
    /// Confirmed on-chain transaction paying `>= expected_grains` to the seller's `addr_hash`.
    Confirmed {
        txid: String,
        received_grains: u64,
        confirmations: u32,
        block_height: Option<u64>,
        timestamp: Option<i64>,
    },
}

/// Optional anti-replay and structural verification constraints for L1 payment evaluation.
#[derive(Clone, Debug, Default)]
pub struct ScrupleVerifyConstraints<'a> {
    /// Expected address witness version (`1` for `xsl1p...` single-sig, `2` for `xsl1z...` multisig).
    pub expected_addr_version: Option<u8>,
    /// Reject transactions whose block timestamp predates this Unix timestamp (minus 10m skew).
    pub min_timestamp_secs: Option<i64>,
    /// TXIDs already bound to other trades/orders (rejected to prevent cross-trade replay).
    pub excluded_txids: &'a [String],
    /// Expected Electrum network string (e.g., `"mainnet"`, `"testnet"`, `"devnet"`).
    pub expected_network: Option<&'a str>,
}

/// Pure evaluator matching a decoded [`ScrupleTransaction`] against expected
/// `addr_hash_hex` and `expected_grains` (`1 XSL = 100,000,000 grains`).
pub fn evaluate_tx_for_payment(
    tx: &ScrupleTransaction,
    expected_addr_hash_hex: &str,
    expected_grains: u64,
) -> ScruplePaymentVerification {
    evaluate_tx_for_payment_with_constraints(
        tx,
        expected_addr_hash_hex,
        expected_grains,
        &ScrupleVerifyConstraints::default(),
    )
}

/// Pure evaluator with strict anti-replay (`min_timestamp_secs`, `excluded_txids`)
/// and `addr_version` enforcement.
pub fn evaluate_tx_for_payment_with_constraints(
    tx: &ScrupleTransaction,
    expected_addr_hash_hex: &str,
    expected_grains: u64,
    constraints: &ScrupleVerifyConstraints<'_>,
) -> ScruplePaymentVerification {
    if expected_grains == 0 {
        return ScruplePaymentVerification::NotFound;
    }
    if constraints
        .excluded_txids
        .iter()
        .any(|seen| seen.trim().eq_ignore_ascii_case(tx.txid.trim()))
    {
        return ScruplePaymentVerification::StaleOrReplayed {
            txid: tx.txid.clone(),
            reason: "Transaction ID is already linked to another trade or order".to_string(),
        };
    }
    if let Some(min_ts) = constraints.min_timestamp_secs
        && min_ts > 0
    {
        match tx.timestamp {
            Some(tx_ts) if tx_ts > 0 => {
                if tx_ts < min_ts.saturating_sub(600) {
                    return ScruplePaymentVerification::StaleOrReplayed {
                        txid: tx.txid.clone(),
                        reason:
                            "Transaction timestamp predates this trade (historical TXID replay rejected)"
                                .to_string(),
                    };
                }
            }
            _ if tx.confirmations > 0 => {
                return ScruplePaymentVerification::StaleOrReplayed {
                    txid: tx.txid.clone(),
                    reason:
                        "Confirmed transaction is missing a valid block timestamp (cannot verify anti-replay window)"
                            .to_string(),
                };
            }
            _ => {}
        }
    }

    let target_hash = expected_addr_hash_hex.trim().to_ascii_lowercase();
    let mut matched_any = false;
    let mut received_grains: u64 = 0;

    for out in &tx.outputs {
        let ver_ok = match constraints.expected_addr_version {
            Some(ver) => out.addr_version == ver,
            None => true,
        };
        if ver_ok && out.addr_hash.trim().eq_ignore_ascii_case(&target_hash) {
            matched_any = true;
            received_grains = received_grains.saturating_add(out.amount);
        }
    }

    if tx.double_spend_detected {
        return ScruplePaymentVerification::DoubleSpendDetected {
            txid: tx.txid.clone(),
            received_grains,
        };
    }
    if !matched_any {
        return ScruplePaymentVerification::WrongAddress {
            txid: tx.txid.clone(),
        };
    }
    if received_grains < expected_grains {
        return ScruplePaymentVerification::Underpaid {
            txid: tx.txid.clone(),
            received_grains,
            expected_grains,
            confirmations: tx.confirmations,
        };
    }
    if tx.confirmations == 0 {
        return ScruplePaymentVerification::Unconfirmed {
            txid: tx.txid.clone(),
            received_grains,
        };
    }
    ScruplePaymentVerification::Confirmed {
        txid: tx.txid.clone(),
        received_grains,
        confirmations: tx.confirmations,
        block_height: tx.block_height,
        timestamp: tx.timestamp,
    }
}

/// Fetch `GET {base_url}/health`.
pub async fn get_health(base_url: &str) -> Result<ScrupleHealth, String> {
    let base = validate_electrum_url(base_url)?;
    let url = format!("{base}/health");
    let client = electrum_http_client(&base).await?;
    let req = client.request(Method::GET, &url);
    let resp = send_with_timeout(req, "Scruple Electrum /health").await?;
    let status = resp.status();
    if status.as_u16() == 429 {
        return Err("Scruple Electrum rate limit exceeded (HTTP 429). Retry shortly.".to_string());
    }
    let bytes = read_response_bytes_bounded(resp, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| format!("Failed reading /health response: {e}"))?;
    // `scruple-electrum` returns full health JSON on HTTP 503 when lagging > 10 blocks behind the node.
    if !status.is_success() && status.as_u16() != 503 {
        return Err(format!("Scruple Electrum /health failed (HTTP {status})."));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("Invalid /health JSON: {e}"))
}

/// Call `server.features` to inspect server network & genesis_hash.
pub async fn get_server_features(base_url: &str) -> Result<ScrupleServerFeatures, String> {
    let val = rpc_call(base_url, "server.features", json!([])).await?;
    serde_json::from_value(val).map_err(|e| format!("Invalid server.features JSON: {e}"))
}

/// Call `blockchain.transaction.get [txid, false]` to fetch canonical raw tx hex.
pub async fn get_raw_transaction(base_url: &str, txid: &str) -> Result<Option<String>, String> {
    let clean_txid = txid.trim().to_ascii_lowercase();
    match rpc_call(
        base_url,
        "blockchain.transaction.get",
        json!([clean_txid, false]),
    )
    .await
    {
        Ok(Value::Null) => Ok(None),
        Ok(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s)),
        Ok(_) => Err("Unexpected non-string raw transaction response".to_string()),
        Err(e) if e.to_ascii_lowercase().contains("not found") => Ok(None),
        Err(e) => Err(e),
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn bind_raw_tx_hex_outputs(
    expected_txid: &str,
    mut tx: ScrupleTransaction,
    raw_hex: &str,
) -> Result<ScrupleTransaction, String> {
    let (computed_txid, decoded_outputs) =
        nostrblue_protocol::scruple_types::decode_scruple_l1_tx_body_and_txid(raw_hex)?;
    let computed_hex = bytes_to_hex(&computed_txid);
    if !computed_hex.eq_ignore_ascii_case(expected_txid.trim()) {
        return Err(format!(
            "Raw Scruple transaction txid mismatch: expected {}, decoded {computed_hex}",
            expected_txid.trim()
        ));
    }
    tx.txid = computed_hex;
    tx.outputs = decoded_outputs
        .into_iter()
        .enumerate()
        .map(|(idx, o)| ScrupleTxOutput {
            index: idx as u32,
            amount: o.amount,
            address: String::new(),
            addr_hash: bytes_to_hex(&o.addr_hash),
            addr_version: o.addr_version,
        })
        .collect();
    Ok(tx)
}

/// Verify raw canonical Scruple tx hex (binding `txid` to actual decoded outputs) and
/// replace untrusted verbose JSON `outputs` with the cryptographically bound outputs.
async fn verify_and_bind_raw_tx_outputs(
    base_url: &str,
    expected_txid: &str,
    tx: ScrupleTransaction,
) -> Result<ScrupleTransaction, String> {
    let raw_hex = match tx.hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => h.to_string(),
        None => get_raw_transaction(base_url, expected_txid)
            .await?
            .ok_or_else(|| {
                format!(
                    "Scruple Electrum omitted raw hex for tx {expected_txid} (refusing untrusted JSON outputs)"
                )
            })?,
    };
    bind_raw_tx_hex_outputs(expected_txid, tx, &raw_hex)
}

/// Call `blockchain.transaction.get [txid, true]`.
/// Returns `Ok(None)` when the transaction does not exist on the node/mempool.
pub async fn get_transaction(
    base_url: &str,
    txid: &str,
) -> Result<Option<ScrupleTransaction>, String> {
    let clean_txid = txid.trim().to_ascii_lowercase();
    match rpc_call(
        base_url,
        "blockchain.transaction.get",
        json!([clean_txid, true]),
    )
    .await
    {
        Ok(Value::Null) => Ok(None),
        Ok(val) => {
            let tx: ScrupleTransaction = serde_json::from_value(val)
                .map_err(|e| format!("Invalid transaction JSON: {e}"))?;
            Ok(Some(tx))
        }
        Err(e) if e.to_ascii_lowercase().contains("not found") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Single HTTP batch `POST` calling `blockchain.address.get_history` and
/// `blockchain.address.get_mempool` to discover incoming payments to `address`.
pub async fn get_address_activity(
    base_url: &str,
    address: &str,
) -> Result<ScrupleAddressActivity, String> {
    let base = validate_electrum_url(base_url)?;
    let url = format!("{base}/");
    let body = json!([
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "blockchain.address.get_history",
            "params": [address.trim(), 0, 20]
        },
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "blockchain.address.get_mempool",
            "params": [address.trim()]
        }
    ]);
    let client = electrum_http_client(&base).await?;
    let req = client
        .request(Method::POST, &url)
        .header("Content-Type", "application/json")
        .json(&body);
    let resp = send_with_timeout(req, "Scruple Electrum batch address activity").await?;
    let status = resp.status();
    if status.as_u16() == 429 {
        return Err("Scruple Electrum rate limit exceeded (HTTP 429). Retry shortly.".to_string());
    }
    let bytes = read_response_bytes_bounded(resp, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| format!("Failed reading batch response: {e}"))?;
    if !status.is_success() {
        return Err(format!("Scruple Electrum batch failed (HTTP {status})."));
    }
    let arr: Vec<Value> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid JSON-RPC batch response: {e}"))?;

    let mut activity = ScrupleAddressActivity::default();
    for item in arr {
        let id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
            return Err(format_rpc_error(err));
        }
        let Some(res) = item.get("result") else {
            continue;
        };
        if id == 1 {
            if let Ok(hist) = serde_json::from_value::<AddressHistoryResponse>(res.clone()) {
                activity.history = hist.items;
            }
        } else if id == 2 {
            if let Ok(entries) = serde_json::from_value::<Vec<MempoolEntry>>(res.clone()) {
                for entry in entries {
                    if !entry.tx_hash.is_empty() {
                        activity.mempool_tx_hashes.push(entry.tx_hash);
                    }
                }
            } else if let Ok(hashes) = serde_json::from_value::<Vec<String>>(res.clone()) {
                activity.mempool_tx_hashes.extend(hashes);
            }
        }
    }
    Ok(activity)
}

/// End-to-end verification of an incoming XSL payment via `scruple-electrum`.
///
/// - When `txid_opt` is `Some(txid)`, inspects that exact transaction directly.
/// - When `txid_opt` is `None`, queries batched address activity (`get_mempool`
///   and `get_history`) and inspects the most recent incoming transactions to
///   auto-discover payment before the buyer even pastes a txid.
pub async fn verify_xsl_payment(
    base_url: &str,
    expected_address: &str,
    expected_addr_hash_hex: &str,
    expected_grains: u64,
    txid_opt: Option<&str>,
) -> Result<ScruplePaymentVerification, String> {
    verify_xsl_payment_strict(
        base_url,
        expected_address,
        expected_addr_hash_hex,
        expected_grains,
        txid_opt,
        &ScrupleVerifyConstraints::default(),
    )
    .await
}

/// End-to-end verification of an incoming XSL payment with strict anti-replay
/// (`min_timestamp_secs`, `excluded_txids`), `addr_version`, and Electrum
/// network verification.
pub async fn verify_xsl_payment_strict(
    base_url: &str,
    expected_address: &str,
    expected_addr_hash_hex: &str,
    expected_grains: u64,
    txid_opt: Option<&str>,
    constraints: &ScrupleVerifyConstraints<'_>,
) -> Result<ScruplePaymentVerification, String> {
    if expected_grains == 0 {
        return Err("Expected Scruple payment amount must be greater than 0 grains.".to_string());
    }
    if let Some(expected_net) = constraints.expected_network.filter(|s| !s.trim().is_empty()) {
        let features = get_server_features(base_url).await?;
        let reported_net = features.network.trim();
        if reported_net.is_empty() || !reported_net.eq_ignore_ascii_case(expected_net) {
            return Err(format!(
                "Scruple Electrum network mismatch: server reports '{}', expected '{}'",
                reported_net, expected_net
            ));
        }
        let pinned_net = match expected_net.trim().to_ascii_lowercase().as_str() {
            "mainnet" | "main" => Some(nostrblue_protocol::scruple_types::Network::Mainnet),
            "testnet" | "test" => Some(nostrblue_protocol::scruple_types::Network::Testnet),
            "devnet" | "dev" => Some(nostrblue_protocol::scruple_types::Network::Devnet),
            _ => None,
        };
        if let Some(net_enum) = pinned_net {
            let expected_genesis = bytes_to_hex(
                &nostrblue_protocol::scruple_types::expected_genesis_hash(net_enum),
            );
            match features.genesis_hash.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(actual_genesis) if actual_genesis.eq_ignore_ascii_case(&expected_genesis) => {}
                Some(actual_genesis) => {
                    return Err(format!(
                        "Scruple Electrum genesis_hash mismatch: server reports '{actual_genesis}', expected '{expected_genesis}'"
                    ));
                }
                None => {
                    return Err(
                        "Scruple Electrum server.features omitted required genesis_hash".to_string()
                    );
                }
            }
        }
    }
    if let Some(txid) = txid_opt.map(str::trim).filter(|s| !s.is_empty()) {
        return match get_transaction(base_url, txid).await? {
            Some(tx) => {
                let bound = verify_and_bind_raw_tx_outputs(base_url, txid, tx).await?;
                Ok(evaluate_tx_for_payment_with_constraints(
                    &bound,
                    expected_addr_hash_hex,
                    expected_grains,
                    constraints,
                ))
            }
            None => Ok(ScruplePaymentVerification::NotFound),
        };
    }

    let activity = get_address_activity(base_url, expected_address).await?;
    let mut candidate_txids: Vec<String> = Vec::new();
    for h in activity.mempool_tx_hashes {
        if !h.is_empty() && !candidate_txids.contains(&h) {
            candidate_txids.push(h);
        }
    }
    // Positive `net_delta` items are incoming payments (newest first).
    let mut incoming: Vec<&ScrupleAddressHistoryItem> = activity
        .history
        .iter()
        .filter(|i| i.net_delta > 0 && !i.tx_hash.is_empty())
        .collect();
    incoming.sort_by_key(|i| std::cmp::Reverse(i.timestamp.unwrap_or(i.height)));
    for item in incoming {
        if !candidate_txids.contains(&item.tx_hash) {
            candidate_txids.push(item.tx_hash.clone());
        }
    }

    let mut best = ScruplePaymentVerification::NotFound;
    for txid in candidate_txids.into_iter().take(MAX_ADDRESS_DISCOVERY_TXS) {
        if let Some(tx) = get_transaction(base_url, &txid).await? {
            let bound = verify_and_bind_raw_tx_outputs(base_url, &txid, tx).await?;
            let eval = evaluate_tx_for_payment_with_constraints(
                &bound,
                expected_addr_hash_hex,
                expected_grains,
                constraints,
            );
            if matches!(eval, ScruplePaymentVerification::DoubleSpendDetected { .. }) {
                return Ok(eval);
            }
            if verification_priority(&eval) > verification_priority(&best) {
                best = eval;
            }
        }
    }
    Ok(best)
}

fn verification_priority(v: &ScruplePaymentVerification) -> u8 {
    match v {
        ScruplePaymentVerification::NotFound => 0,
        ScruplePaymentVerification::StaleOrReplayed { .. } => 0,
        ScruplePaymentVerification::WrongAddress { .. } => 1,
        ScruplePaymentVerification::Underpaid { .. } => 2,
        ScruplePaymentVerification::Unconfirmed { .. } => 3,
        ScruplePaymentVerification::Confirmed { .. } => 4,
        ScruplePaymentVerification::DoubleSpendDetected { .. } => 5,
    }
}

async fn rpc_call(base_url: &str, method: &str, params: Value) -> Result<Value, String> {
    let base = validate_electrum_url(base_url)?;
    let url = format!("{base}/");
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let client = electrum_http_client(&base).await?;
    let req = client
        .request(Method::POST, &url)
        .header("Content-Type", "application/json")
        .json(&body);
    let resp = send_with_timeout(req, &format!("Scruple Electrum {method}")).await?;
    let status = resp.status();
    if status.as_u16() == 429 {
        return Err("Scruple Electrum rate limit exceeded (HTTP 429). Retry shortly.".to_string());
    }
    let bytes = read_response_bytes_bounded(resp, MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| format!("Failed reading {method} response: {e}"))?;
    if !status.is_success() {
        return Err(format!("Scruple Electrum {method} failed (HTTP {status})."));
    }
    let envelope: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JSON-RPC envelope: {e}"))?;
    if let Some(err) = envelope.get("error").filter(|v| !v.is_null()) {
        return Err(format_rpc_error(err));
    }
    envelope
        .get("result")
        .cloned()
        .ok_or_else(|| format!("JSON-RPC response for {method} missing 'result' field."))
}

fn format_rpc_error(err: &Value) -> String {
    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("Unknown Electrum RPC error");
    match code {
        -32003 => format!("Scruple Electrum rate limited ({code}): {msg}"),
        -32005 => format!("Scruple Electrum node is currently syncing ({code}): {msg}"),
        -32006 => format!("Scruple network mismatch ({code}): {msg}"),
        _ => format!("Scruple Electrum error ({code}): {msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ssrf_safe_electrum_and_explorer_urls() {
        assert_eq!(
            validate_electrum_url("https://electrum.scruple.money/").unwrap(),
            "https://electrum.scruple.money"
        );
        assert_eq!(
            validate_electrum_url("http://127.0.0.1:50001/").unwrap(),
            "http://127.0.0.1:50001"
        );
        assert!(validate_electrum_url("http://electrum.scruple.money").is_err());
        assert!(validate_electrum_url("ftp://example.com").is_err());
        // Reject internal hostnames and IPv6 transitional/special SSRF ranges.
        for bad in [
            "https://printer.local",
            "https://svc.internal",
            "https://router.home.arpa",
            "https://intranet",
            "https://192.0.0.1",
            "https://240.0.0.1",
            "https://[64:ff9b::127.0.0.1]",
            "https://[64:ff9b:1::10.0.0.1]",
            "https://[2002:7f00:0001::1]",
            "https://[2001:0000::1]",
            "https://[::127.0.0.1]",
            "https://[::ffff:169.254.169.254]",
        ] {
            assert!(
                validate_electrum_url(bad).is_err(),
                "expected {bad} to be rejected by SSRF validation"
            );
        }
        assert_eq!(
            tx_explorer_url("https://explorer.scruple.money", &"ab".repeat(32)).unwrap(),
            format!("https://explorer.scruple.money/tx/{}", "ab".repeat(32))
        );
    }

    #[test]
    fn deserializes_real_electrum_fixtures_and_evaluates_verification_matrix() {
        let health_json = r#"{
            "status": "ok",
            "network": "mainnet",
            "height": 4378,
            "node_height": 4378,
            "synced": true,
            "tip_hash": "0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff",
            "mempool_txs": 2
        }"#;
        let health: ScrupleHealth = serde_json::from_str(health_json).unwrap();
        assert_eq!(health.height, 4378);
        assert!(health.synced);

        let target_hash = "aa".repeat(32);
        let other_hash = "bb".repeat(32);
        let tx_json = format!(
            r#"{{
                "txid": "{}",
                "block_hash": "{}",
                "block_height": 4375,
                "confirmations": 4,
                "double_spend_detected": false,
                "fee": 1200,
                "status": "confirmed",
                "timestamp": 1760000000,
                "outputs": [
                    {{"index": 0, "amount": 1000000000, "address": "xsl1p...", "addr_hash": "{target_hash}", "addr_version": 1}},
                    {{"index": 1, "amount": 50000000, "address": "xsl1p...", "addr_hash": "{other_hash}", "addr_version": 1}}
                ]
            }}"#,
            "cc".repeat(32),
            "dd".repeat(32),
        );
        let mut tx: ScrupleTransaction = serde_json::from_str(&tx_json).unwrap();

        // 1. Confirmed exact match (10 XSL = 1_000_000_000 grains)
        assert!(matches!(
            evaluate_tx_for_payment(&tx, &target_hash, 1_000_000_000),
            ScruplePaymentVerification::Confirmed {
                received_grains: 1_000_000_000,
                confirmations: 4,
                block_height: Some(4375),
                ..
            }
        ));

        // 2. Underpaid (expected 20 XSL, got 10 XSL)
        assert!(matches!(
            evaluate_tx_for_payment(&tx, &target_hash, 2_000_000_000),
            ScruplePaymentVerification::Underpaid {
                received_grains: 1_000_000_000,
                expected_grains: 2_000_000_000,
                ..
            }
        ));

        // 3. Wrong address
        assert!(matches!(
            evaluate_tx_for_payment(&tx, &"ff".repeat(32), 1_000_000_000),
            ScruplePaymentVerification::WrongAddress { .. }
        ));

        // 4. Unconfirmed (0-conf mempool)
        tx.confirmations = 0;
        assert!(matches!(
            evaluate_tx_for_payment(&tx, &target_hash, 1_000_000_000),
            ScruplePaymentVerification::Unconfirmed {
                received_grains: 1_000_000_000,
                ..
            }
        ));

        // 5. DoubleSpendDetected overrides everything!
        tx.double_spend_detected = true;
        assert!(matches!(
            evaluate_tx_for_payment(&tx, &target_hash, 1_000_000_000),
            ScruplePaymentVerification::DoubleSpendDetected {
                received_grains: 1_000_000_000,
                ..
            }
        ));
    }

    #[test]
    fn deserializes_coinbase_null_fee_and_pre_genesis_null_tip_hash() {
        let health_json = r#"{
            "status": "degraded",
            "network": "mainnet",
            "height": 0,
            "node_height": 120,
            "synced": false,
            "tip_hash": null,
            "mempool_txs": 0
        }"#;
        let health: ScrupleHealth = serde_json::from_str(health_json).unwrap();
        assert_eq!(health.tip_hash, None);
        assert!(!health.synced);

        let coinbase_tx_json = format!(
            r#"{{
                "txid": "{}",
                "block_hash": "{}",
                "block_height": 1,
                "confirmations": 25,
                "double_spend_detected": false,
                "fee": null,
                "status": "confirmed",
                "timestamp": null,
                "outputs": [
                    {{"index": 0, "amount": 100000000, "address": "xsl1p...", "addr_hash": "{}", "addr_version": 1}}
                ]
            }}"#,
            "11".repeat(32),
            "22".repeat(32),
            "33".repeat(32),
        );
        let tx: ScrupleTransaction = serde_json::from_str(&coinbase_tx_json).unwrap();
        assert_eq!(tx.fee, None);

        let history_json = format!(
            r#"{{
                "items": [{{
                    "tx_hash": "{}",
                    "height": 1,
                    "fee": null,
                    "net_delta": 100000000,
                    "timestamp": null,
                    "is_coinbase": true,
                    "tx_index": null
                }}]
            }}"#,
            "11".repeat(32),
        );
        let hist: AddressHistoryResponse = serde_json::from_str(&history_json).unwrap();
        assert_eq!(hist.items.len(), 1);
        assert_eq!(hist.items[0].fee, None);
        assert!(hist.items[0].is_coinbase);
    }

    #[test]
    fn raw_tx_binding_replaces_forged_verbose_json_outputs_and_rejects_txid_mismatch() {
        // Real canonical Scruple L1 transaction wire format (`tx.rs`):
        // flag=0 (normal tx), 1 input outpoint (height=5, tx_idx=1, out_idx=0),
        // 1 output (addr_version=1, addr_hash=0xaa*32, amount=500 grains LEB128 varint).
        let mut raw = Vec::new();
        raw.push(0u8); // normal tx flag
        raw.push(1u8); // 1 input
        raw.push(5u8); // outpoint.height = 5
        raw.push(1u8); // outpoint.tx_index = 1
        raw.push(0u8); // outpoint.out_index = 0
        raw.push(1u8); // 1 output
        raw.push(1u8); // addr_version = 1 (SQIsign L1 single-sig)
        raw.extend_from_slice(&[0xaau8; 32]); // addr_hash
        raw.extend_from_slice(&[0xf4u8, 0x03u8]); // amount = 500 (LEB128)
        let raw_hex = bytes_to_hex(&raw);
        let (true_txid_bytes, _) =
            nostrblue_protocol::scruple_types::decode_scruple_l1_tx_body_and_txid(&raw_hex)
                .expect("raw tx must decode");
        let true_txid = bytes_to_hex(&true_txid_bytes);

        // Malicious Electrum server lies in JSON `outputs` claiming 1_000_000 grains to merchant (0xbb*32)
        // and addr_version=0!
        let forged_tx = ScrupleTransaction {
            txid: true_txid.clone(),
            block_hash: Some("22".repeat(32)),
            block_height: Some(10),
            confirmations: 6,
            double_spend_detected: false,
            fee: Some(10),
            status: "confirmed".to_string(),
            timestamp: Some(1_700_000_000),
            hex: Some(raw_hex.clone()),
            outputs: vec![ScrupleTxOutput {
                index: 0,
                amount: 1_000_000,
                address: "xsl1pforged".to_string(),
                addr_hash: "bb".repeat(32),
                addr_version: 0,
            }],
        };

        let bound = bind_raw_tx_hex_outputs(&true_txid, forged_tx.clone(), &raw_hex)
            .expect("matching txid binds decoded outputs");
        assert_eq!(bound.outputs.len(), 1);
        assert_eq!(bound.outputs[0].amount, 500);
        assert_eq!(bound.outputs[0].addr_hash, "aa".repeat(32));
        assert_eq!(bound.outputs[0].addr_version, 1);

        // Forged merchant target 0xbb*32 now fails evaluation!
        let verdict = evaluate_tx_for_payment_with_constraints(
            &bound,
            &"bb".repeat(32),
            1_000_000,
            &ScrupleVerifyConstraints::default(),
        );
        assert!(matches!(
            verdict,
            ScruplePaymentVerification::WrongAddress { .. }
        ));

        // Mismatched txid must fail closed
        assert!(bind_raw_tx_hex_outputs(&"99".repeat(32), forged_tx, &raw_hex).is_err());
    }

    /// `W1-P1-15`: when `min_timestamp_secs` is required, a confirmed tx (`confirmations >= 1`)
    /// with missing (`None`) or non-positive (`0` / negative) block timestamp must fail closed
    /// as `StaleOrReplayed` rather than bypassing the anti-replay window.
    #[test]
    fn confirmed_tx_missing_or_zero_timestamp_fails_closed_when_min_timestamp_required() {
        let target_hash = "aa".repeat(32);
        let base_tx = ScrupleTransaction {
            txid: "12".repeat(32),
            block_hash: Some("34".repeat(32)),
            block_height: Some(100),
            confirmations: 2,
            double_spend_detected: false,
            fee: Some(10),
            status: "confirmed".to_string(),
            timestamp: None,
            hex: None,
            outputs: vec![ScrupleTxOutput {
                index: 0,
                amount: 1_000_000,
                address: "xsl1ptest".to_string(),
                addr_hash: target_hash.clone(),
                addr_version: 1,
            }],
        };
        let constraints = ScrupleVerifyConstraints {
            expected_addr_version: Some(1),
            min_timestamp_secs: Some(1_750_000_000),
            excluded_txids: &[],
            expected_network: None,
        };

        // 1. Confirmed with `timestamp: None` -> StaleOrReplayed (fail closed).
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&base_tx, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::StaleOrReplayed { .. }
        ));

        // 2. Confirmed with `timestamp: Some(0)` or negative -> StaleOrReplayed.
        let mut zero_ts = base_tx.clone();
        zero_ts.timestamp = Some(0);
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&zero_ts, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::StaleOrReplayed { .. }
        ));

        let mut neg_ts = base_tx.clone();
        neg_ts.timestamp = Some(-10);
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&neg_ts, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::StaleOrReplayed { .. }
        ));

        // 3. Unconfirmed mempool tx (`confirmations == 0`) with `timestamp: None` remains `Unconfirmed`.
        let mut unconf = base_tx.clone();
        unconf.confirmations = 0;
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&unconf, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::Unconfirmed {
                received_grains: 1_000_000,
                ..
            }
        ));

        // 4. Confirmed with fresh timestamp within skew window succeeds; older timestamp is rejected.
        let mut fresh_ts = base_tx.clone();
        fresh_ts.timestamp = Some(1_750_000_000 - 300);
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&fresh_ts, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::Confirmed {
                received_grains: 1_000_000,
                confirmations: 2,
                ..
            }
        ));

        let mut stale_ts = base_tx;
        stale_ts.timestamp = Some(1_750_000_000 - 601);
        assert!(matches!(
            evaluate_tx_for_payment_with_constraints(&stale_ts, &target_hash, 1_000_000, &constraints),
            ScruplePaymentVerification::StaleOrReplayed { .. }
        ));
    }
}
