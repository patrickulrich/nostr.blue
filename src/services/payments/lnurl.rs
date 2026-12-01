use crate::platform::http::http_client;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip57::ZapRequestData;
use nostr_sdk::prelude::{Event, EventBuilder, EventId, IntoEventBuilder, PublicKey, RelayUrl};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use url::Url;
/// LNURL Pay Response
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnUrlPayResponse {
    pub callback: String,
    pub min_sendable: u64,
    pub max_sendable: u64,
    pub metadata: String,
    #[serde(default)]
    pub allows_nostr: bool,
    #[serde(rename = "nostrPubkey")]
    pub nostr_pubkey: Option<String>,
    pub tag: String,
    /// Maximum comment length allowed by the endpoint (LUD-12)
    #[serde(default)]
    pub comment_allowed: Option<u64>,
}
/// LNURL Invoice Response
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LnUrlInvoiceResponse {
    pub pr: String,
    #[serde(default)]
    pub success_action: Option<SuccessAction>,
    #[serde(default)]
    pub routes: Vec<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "tag")]
pub enum SuccessAction {
    #[serde(rename = "message")]
    Message { message: String },
    #[serde(rename = "url")]
    Url {
        url: String,
        description: Option<String>,
    },
}
/// Error type for LNURL operations
#[derive(Debug)]
pub enum LnUrlError {
    InvalidLud16(String),
    InvalidLud06(String),
    InvalidUrl(String),
    UntrustedDomain(String),
    FetchError(String),
    ParseError(String),
    NostrNotSupported,
    InvalidAmount,
}
impl std::fmt::Display for LnUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            LnUrlError::InvalidLud16(e) => write!(f, "Invalid lud16: {}", e),
            LnUrlError::InvalidLud06(e) => write!(f, "Invalid lud06: {}", e),
            LnUrlError::InvalidUrl(e) => write!(f, "Invalid URL: {}", e),
            LnUrlError::UntrustedDomain(e) => write!(f, "Untrusted LNURL domain: {}", e),
            LnUrlError::FetchError(e) => write!(f, "Fetch error: {}", e),
            LnUrlError::ParseError(e) => write!(f, "Parse error: {}", e),
            LnUrlError::NostrNotSupported => {
                write!(f, "LNURL endpoint does not support Nostr zaps")
            }
            LnUrlError::InvalidAmount => write!(f, "Invalid zap amount"),
        }
    }
}
/// Validate that a URL is safe for LNURL requests
/// Validates scheme and blocks private/local IP addresses to prevent SSRF attacks
pub(crate) fn validate_url(url: &str) -> Result<(), LnUrlError> {
    if !crate::utils::validation::is_valid_http_url(url) {
        return Err(LnUrlError::InvalidUrl(format!(
            "URL must be a valid HTTP/HTTPS URL: {}",
            url
        )));
    }
    let parsed = url::Url::parse(url)
        .map_err(|e| LnUrlError::InvalidUrl(format!("Failed to parse URL: {}", e)))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| LnUrlError::InvalidUrl("URL has no host".to_string()))?;
    let host_lower = host.to_lowercase();
    if let Some(url::Host::Ipv6(addr)) = parsed.host() {
        if addr.is_loopback() {
            return Err(LnUrlError::UntrustedDomain(format!(
                "Private/local addresses not allowed: {}",
                host
            )));
        }
        let segments = addr.segments();
        if (segments[0] & 0xffc0) == 0xfe80 {
            return Err(LnUrlError::UntrustedDomain(format!(
                "Private/local addresses not allowed: {}",
                host
            )));
        }
        if (segments[0] & 0xfe00) == 0xfc00 {
            return Err(LnUrlError::UntrustedDomain(format!(
                "Private/local addresses not allowed: {}",
                host
            )));
        }
    }
    if host_lower == "localhost"
        || host_lower.starts_with("127.")
        || host_lower.starts_with("10.")
        || host_lower.starts_with("192.168.")
        || host_lower.starts_with("169.254.")
        || host_lower.starts_with("172.16.")
        || host_lower.starts_with("172.17.")
        || host_lower.starts_with("172.18.")
        || host_lower.starts_with("172.19.")
        || host_lower.starts_with("172.20.")
        || host_lower.starts_with("172.21.")
        || host_lower.starts_with("172.22.")
        || host_lower.starts_with("172.23.")
        || host_lower.starts_with("172.24.")
        || host_lower.starts_with("172.25.")
        || host_lower.starts_with("172.26.")
        || host_lower.starts_with("172.27.")
        || host_lower.starts_with("172.28.")
        || host_lower.starts_with("172.29.")
        || host_lower.starts_with("172.30.")
        || host_lower.starts_with("172.31.")
    {
        return Err(LnUrlError::UntrustedDomain(format!(
            "Private/local addresses not allowed: {}",
            host
        )));
    }
    Ok(())
}
impl std::error::Error for LnUrlError {}

async fn ensure_success_response(
    response: reqwest::Response,
) -> Result<reqwest::Response, LnUrlError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    Err(LnUrlError::FetchError(format!("HTTP {}: {}", status, body)))
}
/// Convert lud16 (Lightning Address) to LNURL endpoint
/// Example: username@domain.com -> https://domain.com/.well-known/lnurlp/username
pub fn lud16_to_url(lud16: &str) -> Result<String, LnUrlError> {
    let parts: Vec<&str> = lud16.split('@').collect();
    if parts.len() != 2 {
        return Err(LnUrlError::InvalidLud16("Invalid format".to_string()));
    }
    let username = parts[0];
    let domain = parts[1];
    Ok(format!(
        "https://{}/.well-known/lnurlp/{}",
        domain, username
    ))
}
/// Decode lud06 (bech32-encoded LNURL) to URL
pub fn decode_lud06(lud06: &str) -> Result<String, LnUrlError> {
    let (hrp, data) = bech32::decode(lud06).map_err(|e| LnUrlError::InvalidLud06(e.to_string()))?;
    if hrp.as_str() != "lnurl" {
        return Err(LnUrlError::InvalidLud06("Invalid HRP".to_string()));
    }
    let url = String::from_utf8(data).map_err(|e| LnUrlError::InvalidLud06(e.to_string()))?;
    Ok(url)
}
/// Fetch LNURL pay information
pub async fn fetch_lnurl_pay_info(url: &str) -> Result<LnUrlPayResponse, LnUrlError> {
    validate_url(url)?;
    let client = http_client()
        .map_err(|e| LnUrlError::FetchError(format!("HTTP client init failed: {}", e)))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| LnUrlError::FetchError(e.to_string()))?;
    let response = ensure_success_response(response).await?;
    let pay_info: LnUrlPayResponse = response
        .json()
        .await
        .map_err(|e| LnUrlError::ParseError(e.to_string()))?;
    if !pay_info.allows_nostr {
        return Err(LnUrlError::NostrNotSupported);
    }
    Ok(pay_info)
}
/// Get LNURL pay info from lightning address (lud16 or lud06)
pub async fn get_lnurl_pay_info(
    lud16: Option<&str>,
    lud06: Option<&str>,
) -> Result<LnUrlPayResponse, LnUrlError> {
    let url = if let Some(lud16) = lud16 {
        lud16_to_url(lud16)?
    } else if let Some(lud06) = lud06 {
        decode_lud06(lud06)?
    } else {
        return Err(LnUrlError::InvalidLud16(
            "No lightning address provided".to_string(),
        ));
    };
    fetch_lnurl_pay_info(&url).await
}
/// Create a zap request event unsigned (to be signed by caller)
/// For addressable events (like Kind 36787 tracks), pass the event_coordinate
/// to include the 'a' tag per NIP-57.
pub fn create_zap_request_unsigned(
    recipient_pubkey: PublicKey,
    relays: Vec<RelayUrl>,
    amount_msats: u64,
    message: Option<String>,
    event_id: Option<EventId>,
    event_coordinate: Option<Coordinate>,
) -> EventBuilder {
    let mut data = ZapRequestData::new(recipient_pubkey, relays).amount(amount_msats);
    if let Some(msg) = message {
        data = data.message(msg);
    }
    if let Some(eid) = event_id {
        data = data.event_id(eid);
    }
    if let Some(coord) = event_coordinate {
        data = data.event_coordinate(coord);
    }
    data.into_event_builder()
}
/// Build an LNURL callback request URL, appending `params` to whatever
/// query string the callback already carries.
///
/// The callback is remote-controlled (it comes from the payee's LNURL
/// metadata) and may already contain parameters such as `?k1=`; appending a
/// second `?` produced a malformed URL that dropped the server's own
/// parameters. `Url::query_pairs_mut` merges and percent-encodes instead.
pub fn build_callback_url(
    callback_url: &str,
    params: &[(&str, &str)],
) -> Result<Url, LnUrlError> {
    let mut url = Url::parse(callback_url)
        .map_err(|e| LnUrlError::InvalidUrl(format!("Invalid LNURL callback URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(LnUrlError::InvalidUrl(format!(
            "Unsupported LNURL callback scheme: {}",
            url.scheme()
        )));
    }
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in params {
            query.append_pair(key, value);
        }
    }
    Ok(url)
}
/// Request a zap invoice from LNURL callback
pub async fn request_zap_invoice(
    callback_url: &str,
    amount_msats: u64,
    zap_request_event: &Event,
    lnurl: Option<&str>,
) -> Result<LnUrlInvoiceResponse, LnUrlError> {
    validate_url(callback_url)?;
    let zap_request_json = zap_request_event.as_json();
    let amount = amount_msats.to_string();
    // Values are passed raw: `query_pairs_mut` percent-encodes each pair.
    let mut params: Vec<(&str, &str)> = vec![
        ("amount", amount.as_str()),
        ("nostr", zap_request_json.as_str()),
    ];
    if let Some(lnurl_value) = lnurl {
        params.push(("lnurl", lnurl_value));
    }
    let url = build_callback_url(callback_url, &params)?;
    let client = http_client()
        .map_err(|e| LnUrlError::FetchError(format!("HTTP client init failed: {}", e)))?;
    let response = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|e| LnUrlError::FetchError(e.to_string()))?;
    let response = ensure_success_response(response).await?;
    let invoice: LnUrlInvoiceResponse = response
        .json()
        .await
        .map_err(|e| LnUrlError::ParseError(e.to_string()))?;
    Ok(invoice)
}
/// Get LNURL pay info and return callback details for zap
pub async fn prepare_zap(
    lud16: Option<&str>,
    lud06: Option<&str>,
    amount_sats: u64,
) -> Result<(LnUrlPayResponse, u64), LnUrlError> {
    if amount_sats == 0 {
        return Err(LnUrlError::InvalidAmount);
    }
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or(LnUrlError::InvalidAmount)?;
    let pay_info = get_lnurl_pay_info(lud16, lud06).await?;
    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        return Err(LnUrlError::InvalidAmount);
    }
    Ok((pay_info, amount_msats))
}
/// Fetch LNURL pay information without requiring Nostr zap support
/// Used for simple Lightning payments (not zaps)
pub async fn fetch_lnurl_pay_info_simple(url: &str) -> Result<LnUrlPayResponse, LnUrlError> {
    validate_url(url)?;
    let client = http_client()
        .map_err(|e| LnUrlError::FetchError(format!("HTTP client init failed: {}", e)))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| LnUrlError::FetchError(e.to_string()))?;
    let response = ensure_success_response(response).await?;
    let pay_info: LnUrlPayResponse = response
        .json()
        .await
        .map_err(|e| LnUrlError::ParseError(e.to_string()))?;
    Ok(pay_info)
}
/// Request a simple invoice (non-zap) from LNURL callback
/// Used for merchant payments where we don't need a zap receipt
pub async fn request_simple_invoice(
    callback_url: &str,
    amount_msats: u64,
    comment: Option<&str>,
) -> Result<LnUrlInvoiceResponse, LnUrlError> {
    validate_url(callback_url)?;
    let amount = amount_msats.to_string();
    let mut params: Vec<(&str, &str)> = vec![("amount", amount.as_str())];
    if let Some(c) = comment {
        params.push(("comment", c));
    }
    let url = build_callback_url(callback_url, &params)?;
    let client = http_client()
        .map_err(|e| LnUrlError::FetchError(format!("HTTP client init failed: {}", e)))?;
    let response = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|e| LnUrlError::FetchError(e.to_string()))?;
    let response = ensure_success_response(response).await?;
    let invoice: LnUrlInvoiceResponse = response
        .json()
        .await
        .map_err(|e| LnUrlError::ParseError(e.to_string()))?;
    Ok(invoice)
}
/// Get a Lightning invoice from a lud16 address for a specific amount
/// Returns the bolt11 invoice string
pub async fn get_invoice_from_lud16(
    lud16: &str,
    amount_sats: u64,
    comment: Option<&str>,
) -> Result<String, LnUrlError> {
    if amount_sats == 0 {
        return Err(LnUrlError::InvalidAmount);
    }
    let url = lud16_to_url(lud16)?;
    let pay_info = fetch_lnurl_pay_info_simple(&url).await?;
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or(LnUrlError::InvalidAmount)?;
    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        return Err(LnUrlError::InvalidAmount);
    }
    let invoice_response =
        request_simple_invoice(&pay_info.callback, amount_msats, comment).await?;
    Ok(invoice_response.pr)
}

/// Check whether a Lightning Address (lud16) is reachable by fetching its
/// LNURL-pay metadata without generating an invoice. Returns `Ok(())` if
/// the address resolves and the pay endpoint responds.
pub async fn check_lud16_reachable(lud16: &str) -> Result<(), String> {
    let url = lud16_to_url(lud16).map_err(|e| e.to_string())?;
    fetch_lnurl_pay_info_simple(&url).await.map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// LNURL provider keys for zap-receipt verification (NIP-57)
// ---------------------------------------------------------------------------
//
// A kind-9735 zap receipt is only trustworthy when it is signed by the
// zapped profile's LNURL provider (`nostrPubkey` in that provider's pay
// metadata). The verifier in `utils::nips::nip57_verify` runs synchronously
// inside relay-stream tasks and render paths, so it reads this plain
// process-wide cache; the cache is filled asynchronously because resolving a
// key needs the recipient's kind-0 `lud16`/`lud06` plus one HTTP round trip.

/// Positive and definitive-negative resolutions are kept as long as the
/// NIP-05 status cache.
const LNURL_PUBKEY_TTL: std::time::Duration = std::time::Duration::from_secs(8 * 60 * 60);
/// A failed resolution (profile not cached yet, transport error) is retried
/// sooner so receipts start counting as soon as the data is available.
const LNURL_PUBKEY_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LnurlPubkeyState {
    /// Resolved from the provider's pay metadata. `None` means the recipient
    /// has no LNURL or their provider publishes no `nostrPubkey`: no receipt
    /// can then be valid for this recipient.
    Provider(Option<PublicKey>),
    /// Resolution attempted and failed; eligible for another attempt after
    /// [`LNURL_PUBKEY_RETRY`].
    Unresolved,
}

struct LnurlNostrPubkeyEntry {
    state: LnurlPubkeyState,
    checked_at: std::time::Instant,
}

/// Outcome of a provider-key lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LnurlPubkeyLookup {
    /// Resolved: `Some(key)` when the provider publishes a `nostrPubkey`,
    /// `None` when it does not.
    Known(Option<PublicKey>),
    /// Not resolved yet.
    Unknown,
}

static LNURL_PUBKEY_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<PublicKey, LnurlNostrPubkeyEntry>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
/// Recipients with a resolution attempt in flight (deduplicates callers).
static LNURL_PUBKEY_IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<HashSet<PublicKey>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn entry_is_fresh(entry: &LnurlNostrPubkeyEntry) -> bool {
    let ttl = match entry.state {
        LnurlPubkeyState::Provider(_) => LNURL_PUBKEY_TTL,
        LnurlPubkeyState::Unresolved => LNURL_PUBKEY_RETRY,
    };
    entry.checked_at.elapsed() < ttl
}

/// Synchronous lookup used by the zap-receipt verifier.
pub fn cached_lnurl_pubkey(recipient: &PublicKey) -> LnurlPubkeyLookup {
    match lock(&LNURL_PUBKEY_CACHE).get(recipient) {
        Some(entry) if entry_is_fresh(entry) => match entry.state {
            LnurlPubkeyState::Provider(key) => LnurlPubkeyLookup::Known(key),
            LnurlPubkeyState::Unresolved => LnurlPubkeyLookup::Unknown,
        },
        _ => LnurlPubkeyLookup::Unknown,
    }
}

/// True when `recipient` has no fresh resolution and no attempt in flight.
fn resolution_due(recipient: &PublicKey) -> bool {
    if lock(&LNURL_PUBKEY_IN_FLIGHT).contains(recipient) {
        return false;
    }
    match lock(&LNURL_PUBKEY_CACHE).get(recipient) {
        Some(entry) => !entry_is_fresh(entry),
        None => true,
    }
}

fn begin_resolution(recipient: &PublicKey) -> bool {
    lock(&LNURL_PUBKEY_IN_FLIGHT).insert(*recipient)
}

fn finish_resolution(recipient: &PublicKey, state: LnurlPubkeyState) {
    lock(&LNURL_PUBKEY_CACHE).insert(
        *recipient,
        LnurlNostrPubkeyEntry {
            state,
            checked_at: std::time::Instant::now(),
        },
    );
    lock(&LNURL_PUBKEY_IN_FLIGHT).remove(recipient);
}

/// One fetch attempt for `recipient`'s provider key.
async fn fetch_provider_key(recipient: &PublicKey) -> LnurlPubkeyState {
    let hex = recipient.to_hex();
    let metadata = match crate::stores::profiles::get_profile(&hex) {
        Some(metadata) => metadata,
        None => {
            // Ask the profile pipeline for the kind-0 so the next attempt
            // (triggered by the next receipt for this recipient) can succeed.
            crate::stores::profiles::queue_profile_request(hex);
            return LnurlPubkeyState::Unresolved;
        }
    };
    let lud16 = metadata.lud16.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let lud06 = metadata.lud06.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if lud16.is_none() && lud06.is_none() {
        // No LNURL at all: nothing can issue a valid receipt for this profile.
        return LnurlPubkeyState::Provider(None);
    }
    match get_lnurl_pay_info(lud16, lud06).await {
        Ok(info) => LnurlPubkeyState::Provider(
            info.nostr_pubkey
                .as_deref()
                .and_then(|key| PublicKey::parse(key).ok()),
        ),
        Err(e) => {
            log::debug!("LNURL provider key lookup failed for {hex}: {e}");
            LnurlPubkeyState::Unresolved
        }
    }
}

/// Resolve `recipient`'s provider key unless it is already cached. At most
/// one attempt is made per call; concurrent callers for the same recipient
/// collapse into the first attempt.
pub async fn resolve_lnurl_pubkey(recipient: &PublicKey) -> LnurlPubkeyLookup {
    if let known @ LnurlPubkeyLookup::Known(_) = cached_lnurl_pubkey(recipient) {
        return known;
    }
    if begin_resolution(recipient) {
        let state = fetch_provider_key(recipient).await;
        finish_resolution(recipient, state);
    }
    cached_lnurl_pubkey(recipient)
}

/// Schedule a background resolution for synchronous callers (the live
/// relay stream and display paths). Deduplicated and rate-limited by
/// [`LNURL_PUBKEY_RETRY`]; bumps [`LNURL_PUBKEY_VERSION`] when a key
/// becomes known so reactive display paths can re-evaluate their receipts.
pub fn request_lnurl_pubkey_resolution(recipient: &PublicKey) {
    if !resolution_due(recipient) {
        return;
    }
    let recipient = *recipient;
    crate::platform::spawn::spawn_forever_catch_unwind("lnurl_pubkey_resolution", async move {
        let before = cached_lnurl_pubkey(&recipient);
        let after = resolve_lnurl_pubkey(&recipient).await;
        if before != after {
            *LNURL_PUBKEY_VERSION.write() += 1;
        }
    });
}

/// Seed the cache with a known provider key (or a definitive `None`).
/// Test-only: production code fills the cache through
/// [`resolve_lnurl_pubkey`].
#[cfg(test)]
pub(crate) fn remember_lnurl_pubkey_for_tests(recipient: PublicKey, key: Option<PublicKey>) {
    lock(&LNURL_PUBKEY_CACHE).insert(
        recipient,
        LnurlNostrPubkeyEntry {
            state: LnurlPubkeyState::Provider(key),
            checked_at: std::time::Instant::now(),
        },
    );
}

/// Drop a recipient's cache entry. Test-only.
#[cfg(test)]
pub(crate) fn forget_lnurl_pubkey_for_tests(recipient: &PublicKey) {
    lock(&LNURL_PUBKEY_CACHE).remove(recipient);
}

/// Bumped whenever a provider key becomes known. Display paths that verify
/// receipts synchronously read this so a receipt that was pending resolution
/// is re-evaluated once its recipient's key is cached.
pub static LNURL_PUBKEY_VERSION: dioxus::prelude::GlobalSignal<u64> =
    dioxus::prelude::Signal::global(|| 0);

#[cfg(test)]
mod callback_url_tests {
    use super::*;

    fn pairs(url: &Url) -> Vec<(String, String)> {
        url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
    }

    #[test]
    fn callback_with_existing_query_keeps_both_parameters() {
        let url = build_callback_url(
            "https://lnurl.example/callback?k1=abc123",
            &[("amount", "21000"), ("nostr", r#"{"kind":9734}"#)],
        )
        .unwrap();
        assert_eq!(url.path(), "/callback");
        assert_eq!(
            pairs(&url),
            vec![
                ("k1".to_string(), "abc123".to_string()),
                ("amount".to_string(), "21000".to_string()),
                ("nostr".to_string(), r#"{"kind":9734}"#.to_string()),
            ]
        );
    }

    #[test]
    fn callback_without_query_gets_a_single_question_mark() {
        let url = build_callback_url("https://lnurl.example/callback", &[("amount", "1000")]).unwrap();
        assert_eq!(url.as_str(), "https://lnurl.example/callback?amount=1000");
    }

    #[test]
    fn values_are_percent_encoded_and_round_trip() {
        let zap_request = r#"{"content":"zap & \"tip\" é","tags":[["p","abc"]]}"#;
        let url = build_callback_url(
            "https://lnurl.example/cb",
            &[("nostr", zap_request), ("lnurl", "lnurl1dpjk")],
        )
        .unwrap();
        let decoded = pairs(&url);
        // The `&` inside the content must stay encoded: exactly two pairs.
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0], ("nostr".to_string(), zap_request.to_string()));
        assert_eq!(decoded[1], ("lnurl".to_string(), "lnurl1dpjk".to_string()));
    }

    #[test]
    fn non_http_schemes_and_garbage_are_rejected() {
        assert!(build_callback_url("ws://relay.example/x", &[("amount", "1")]).is_err());
        assert!(build_callback_url("javascript:alert(1)", &[("amount", "1")]).is_err());
        assert!(build_callback_url("not a url", &[("amount", "1")]).is_err());
        assert!(build_callback_url("http://plain.example/cb", &[("amount", "1")]).is_ok());
    }
}
