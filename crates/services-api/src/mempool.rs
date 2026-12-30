//! Mempool.space API Client
//!
//! Fetches Bitcoin transaction and address data from mempool.space.
//! Supports custom endpoints for self-hosted instances.
use nostrblue_platform::http::http_client;
use serde::{Deserialize, Serialize};

/// Default mempool.space API endpoint
pub const DEFAULT_ENDPOINT: &str = "https://mempool.space/api";
/// Transaction data from mempool.space
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BitcoinTransaction {
    /// Transaction ID
    pub txid: String,
    /// Transaction version
    pub version: i32,
    /// Locktime
    pub locktime: u32,
    /// Inputs
    pub vin: Vec<TxInput>,
    /// Outputs
    pub vout: Vec<TxOutput>,
    /// Transaction size in bytes
    pub size: u32,
    /// Transaction weight
    pub weight: u32,
    /// Virtual size in vbytes
    pub vsize: u32,
    /// Transaction fee in satoshis
    pub fee: u64,
    /// Confirmation status
    pub status: TxStatus,
}
/// Transaction input
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TxInput {
    /// Previous transaction ID
    pub txid: String,
    /// Previous output index
    pub vout: u32,
    /// Previous output being spent
    pub prevout: Option<TxOutput>,
    /// Sequence number
    pub sequence: u64,
    /// Is this a coinbase input?
    #[serde(default)]
    pub is_coinbase: bool,
}
/// Transaction output
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TxOutput {
    /// Output value in satoshis
    pub value: u64,
    /// Output script pubkey (hex)
    pub scriptpubkey: String,
    /// Script pubkey assembly
    #[serde(default)]
    pub scriptpubkey_asm: String,
    /// Script type
    #[serde(default)]
    pub scriptpubkey_type: String,
    /// Output address (if applicable)
    pub scriptpubkey_address: Option<String>,
}
/// Transaction confirmation status
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TxStatus {
    /// Whether the transaction is confirmed
    pub confirmed: bool,
    /// Block height (if confirmed)
    pub block_height: Option<u64>,
    /// Block hash (if confirmed)
    pub block_hash: Option<String>,
    /// Block timestamp (if confirmed)
    pub block_time: Option<u64>,
}
/// Address information
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BitcoinAddress {
    /// The address
    pub address: String,
    /// Confirmed chain statistics
    pub chain_stats: AddressStats,
    /// Unconfirmed mempool statistics
    pub mempool_stats: AddressStats,
}
/// Address statistics
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AddressStats {
    /// Number of funded outputs
    pub funded_txo_count: u64,
    /// Total funded amount in satoshis
    pub funded_txo_sum: u64,
    /// Number of spent outputs
    pub spent_txo_count: u64,
    /// Total spent amount in satoshis
    pub spent_txo_sum: u64,
    /// Total transaction count
    pub tx_count: u64,
}
/// Validate a Bitcoin transaction ID (exact 64-character ASCII hex string).
pub fn is_valid_txid(txid: &str) -> bool {
    txid.len() == 64 && txid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validate a Bitcoin address (Bech32/Bech32m `bc1`/`tb1`/`bcrt1` or Base58Check
/// `1`/`3`/`m`/`n`/`2`), strictly rejecting `/`, `\`, `..`, `?`, `#`, and `%`.
pub fn is_valid_bitcoin_address(address: &str) -> bool {
    let len = address.len();
    if !(25..=90).contains(&len) || !address.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let lower = address.to_ascii_lowercase();
    if lower.starts_with("bc1") || lower.starts_with("tb1") || lower.starts_with("bcrt1") {
        let all_lower = address.bytes().all(|b| !b.is_ascii_uppercase());
        let all_upper = address.bytes().all(|b| !b.is_ascii_lowercase());
        if !(all_lower || all_upper) {
            return false;
        }
        let data_part = lower
            .strip_prefix("bcrt1")
            .or_else(|| lower.strip_prefix("bc1"))
            .or_else(|| lower.strip_prefix("tb1"))
            .unwrap_or("");
        return data_part.len() >= 6
            && data_part
                .bytes()
                .all(|b| b"qpzry9x8gf2tvdw0s3jn54khce6mua7l".contains(&b));
    }
    if (25..=35).contains(&len)
        && matches!(address.as_bytes()[0], b'1' | b'3' | b'm' | b'n' | b'2')
    {
        return address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'));
    }
    false
}

/// Build a safe Mempool web explorer URL (`{base}/{kind}/{value}`) after
/// strictly validating both the endpoint URL and the resource identifier.
pub fn build_mempool_web_url(endpoint: &str, kind: &str, value: &str) -> Option<String> {
    let trimmed = value.trim();
    let normalized = match kind {
        "tx" => {
            if !is_valid_txid(trimmed) {
                return None;
            }
            trimmed.to_ascii_lowercase()
        }
        "address" => {
            if !is_valid_bitcoin_address(trimmed) {
                return None;
            }
            trimmed.to_string()
        }
        "block" => {
            if !(is_valid_block_hash(trimmed)
                || (!trimmed.is_empty()
                    && trimmed.len() <= 10
                    && trimmed.bytes().all(|b| b.is_ascii_digit())))
            {
                return None;
            }
            trimmed.to_ascii_lowercase()
        }
        _ => return None,
    };
    let base = endpoint
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/api")
        .trim_end_matches('/');
    let parsed = url::Url::parse(base).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    let full = format!("{}/{}/{}", base, kind, normalized);
    nostrblue_protocol::validation::is_valid_http_url(&full).then_some(full)
}

const MAX_MEMPOOL_JSON_BYTES: usize = 4 * 1024 * 1024;

/// Fetch transaction details
pub async fn get_transaction(endpoint: &str, txid: &str) -> Result<BitcoinTransaction, String> {
    let trimmed = txid.trim();
    if !is_valid_txid(trimmed) {
        return Err("Invalid Bitcoin transaction ID".to_string());
    }
    let url = format!(
        "{}/tx/{}",
        endpoint.trim_end_matches('/'),
        trimmed.to_ascii_lowercase()
    );
    validate_mempool_url(&url)?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response =
        nostrblue_platform::http::send_with_timeout(client.get(&url), "mempool get_transaction")
            .await
            .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    nostrblue_platform::http::read_response_json_bounded::<BitcoinTransaction>(
        response,
        MAX_MEMPOOL_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("Failed to parse response: {}", e))
}
/// Fetch address information
pub async fn get_address(endpoint: &str, address: &str) -> Result<BitcoinAddress, String> {
    let trimmed = address.trim();
    if !is_valid_bitcoin_address(trimmed) {
        return Err("Invalid Bitcoin address".to_string());
    }
    let url = format!("{}/address/{}", endpoint.trim_end_matches('/'), trimmed);
    validate_mempool_url(&url)?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response =
        nostrblue_platform::http::send_with_timeout(client.get(&url), "mempool get_address")
            .await
            .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    nostrblue_platform::http::read_response_json_bounded::<BitcoinAddress>(
        response,
        MAX_MEMPOOL_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("Failed to parse response: {}", e))
}
const MAX_MEMPOOL_TEXT_BYTES: usize = 4 * 1024;

fn validate_mempool_url(url: &str) -> Result<(), String> {
    if !nostrblue_protocol::validation::is_valid_http_url(url) {
        return Err("Invalid mempool endpoint URL".to_string());
    }
    nostrblue_platform::http::validate_outbound_url(url, false)
        .map(|_| ())
        .map_err(|e| format!("Blocked mempool endpoint URL: {e}"))
}

fn is_valid_block_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Fetch the block hash at a given Bitcoin height (used by pure-Rust NIP-03 OTS verification).
pub async fn get_block_hash(endpoint: &str, height: u64) -> Result<String, String> {
    let url = format!("{}/block-height/{}", endpoint.trim_end_matches('/'), height);
    validate_mempool_url(&url)?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response =
        nostrblue_platform::http::send_with_timeout(client.get(&url), "mempool get_block_hash")
            .await
            .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let hash = nostrblue_platform::http::read_response_text_bounded(response, MAX_MEMPOOL_TEXT_BYTES)
        .await
        .map(|s| s.trim().to_ascii_lowercase())
        .map_err(|e| format!("Failed to read block hash: {}", e))?;
    if !is_valid_block_hash(&hash) {
        return Err("Invalid 64-hex Bitcoin block hash returned by mempool endpoint".to_string());
    }
    Ok(hash)
}

/// Fetch the raw 80-byte Bitcoin block header hex for a block hash (used by NIP-03 OTS verification).
pub async fn get_block_header_hex(endpoint: &str, block_hash: &str) -> Result<String, String> {
    let trimmed = block_hash.trim();
    if !is_valid_block_hash(trimmed) {
        return Err("Invalid Bitcoin block hash".to_string());
    }
    let url = format!(
        "{}/block/{}/header",
        endpoint.trim_end_matches('/'),
        trimmed.to_ascii_lowercase()
    );
    validate_mempool_url(&url)?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = nostrblue_platform::http::send_with_timeout(
        client.get(&url),
        "mempool get_block_header_hex",
    )
    .await
    .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let header_hex =
        nostrblue_platform::http::read_response_text_bounded(response, MAX_MEMPOOL_TEXT_BYTES)
            .await
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("Failed to read block header: {}", e))?;
    if header_hex.len() != 160 || !header_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid 80-byte Bitcoin block header hex returned by endpoint".to_string());
    }
    Ok(header_hex)
}

/// Truncate a txid or address for display
pub fn truncate_bitcoin_id(id: &str) -> String {
    nostrblue_protocol::format::truncate_mid(id, 8, 8, "...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mempool_validators_accept_valid_ids_and_reject_traversal() {
        let valid_tx = "4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b";
        assert!(is_valid_txid(valid_tx));
        assert!(is_valid_txid(&valid_tx.to_uppercase()));
        assert!(!is_valid_txid("../../v1/fees/recommended"));
        assert!(!is_valid_txid(&format!("{valid_tx}?evil=1")));
        assert!(!is_valid_txid("short"));

        assert!(is_valid_bitcoin_address("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa"));
        assert!(is_valid_bitcoin_address(
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"
        ));
        assert!(!is_valid_bitcoin_address("bc1q../evil"));
        assert!(!is_valid_bitcoin_address("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa/txs"));
        assert!(!is_valid_bitcoin_address("bc1qMixEdCaSe01234567890123456789012345"));
        assert!(!is_valid_bitcoin_address("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa?x=1"));
        assert!(!is_valid_bitcoin_address("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa%2f.."));

        assert_eq!(
            build_mempool_web_url(DEFAULT_ENDPOINT, "tx", valid_tx).as_deref(),
            Some("https://mempool.space/tx/4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b")
        );
        assert_eq!(
            build_mempool_web_url(DEFAULT_ENDPOINT, "tx", "../../admin"),
            None
        );
        assert_eq!(
            build_mempool_web_url(DEFAULT_ENDPOINT, "address", "../v1/fees"),
            None
        );
        assert_eq!(
            build_mempool_web_url("javascript:alert(1)", "tx", valid_tx),
            None
        );
    }
}
