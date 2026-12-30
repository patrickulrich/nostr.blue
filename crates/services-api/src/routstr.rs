use crate::http_json::{self, number_field, pretty_json, string_field, JsonResponse};
use nostr::prelude::Event;
use nostrblue_platform::http::validate_outbound_url;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

pub const ROUTSTR_DEFAULT_ORIGIN: &str = "https://api.routstr.com";
pub const ROUTSTR_BASE_URL: &str = "https://api.routstr.com/v1";
/// Decentralized Routstr provider announcement kind (NIP-89-style listing).
pub const ROUTSTR_PROVIDER_ANNOUNCEMENT_KIND: u16 = 38421;

/// Structured classification for common Routstr API error states so UI surfaces
/// can render actionable recovery hints without ever exposing raw secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutstrErrorKind {
    InsufficientBalance,
    MintUnreachable,
    TokenAlreadySpent,
    Unauthorized,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutstrBalance {
    pub balance_msats: Option<u64>,
    pub total_spent_msats: Option<u64>,
    pub total_requests: Option<u64>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutstrLightningInvoice {
    pub invoice_id: String,
    pub bolt11: Option<String>,
    pub amount_sats: Option<u64>,
    pub expires_at: Option<u64>,
    pub payment_hash: Option<String>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutstrInvoiceStatus {
    pub status: Option<String>,
    pub api_key: Option<String>,
    pub amount_sats: Option<u64>,
    pub paid_at: Option<u64>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutstrTopupResult {
    pub msats: Option<u64>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutstrRefundResult {
    pub token: Option<String>,
    pub sats: Option<u64>,
    pub msats: Option<u64>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutstrHistoryEntry {
    pub id: String,
    pub entry_type: String,
    pub model: Option<String>,
    pub amount_msats: Option<i64>,
    pub created_at: Option<u64>,
    pub status: Option<String>,
}

/// Decentralized Routstr node parsed from a Nostr Kind `38421` announcement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutstrNodeListing {
    pub event_id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub name: String,
    pub description: String,
    pub endpoints: Vec<String>,
    pub onion_endpoints: Vec<String>,
    pub mints: Vec<String>,
    pub models: Vec<String>,
    pub created_at: u64,
}

impl RoutstrNodeListing {
    /// Best reachable chat base URL (`.../v1`) for this device: prefers `.onion`
    /// only when a native Tor/SOCKS5 proxy is configured and no clearnet URL is
    /// requested, otherwise returns the first clearnet HTTPS endpoint.
    pub fn preferred_endpoint(&self, prefer_onion: bool) -> Option<String> {
        if prefer_onion && let Some(onion) = self.onion_endpoints.first() {
            return Some(onion.clone());
        }
        self.endpoints
            .first()
            .or_else(|| self.onion_endpoints.first())
            .cloned()
    }
}

/// Normalize a Routstr node URL into `(api_root, v1_base)` — stripping any
/// trailing `/` or `/v1` from the root so `/v1/...` and `/lightning/...` always
/// target the right path on custom or `.onion` nodes.
pub fn normalize_routstr_root(base_url: Option<&str>) -> String {
    let raw = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ROUTSTR_DEFAULT_ORIGIN);
    let trimmed = raw.trim_end_matches('/');
    let stripped = trimmed
        .strip_suffix("/v1")
        .or_else(|| trimmed.strip_suffix("/V1"))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if stripped.is_empty() {
        ROUTSTR_DEFAULT_ORIGIN.to_string()
    } else {
        stripped.to_string()
    }
}

/// Normalize a Routstr node URL into its OpenAI-compatible `.../v1` chat base URL.
pub fn routstr_v1_base_url(base_url: Option<&str>) -> String {
    format!("{}/v1", normalize_routstr_root(base_url))
}

/// Validate a custom Routstr node URL against SSRF and scheme downgrade.
/// Permits `http://*.onion` when a native Tor/SOCKS5 proxy is active.
pub fn validate_routstr_base_url(raw: &str) -> Result<String, String> {
    let parsed = validate_outbound_url(raw, true)?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Routstr node URL must not include a query string or fragment".to_string());
    }
    Ok(normalize_routstr_root(Some(parsed.as_str())))
}

/// Classify a non-success Routstr HTTP response into a structured error kind
/// and actionable user message without quoting raw secrets.
pub fn classify_routstr_error(status: StatusCode, value: &Value) -> (RoutstrErrorKind, String) {
    let detail_raw = value
        .get("detail")
        .and_then(|d| {
            d.as_str()
                .map(str::to_string)
                .or_else(|| d.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).map(str::to_string))
                .or_else(|| d.get("message").and_then(Value::as_str).map(str::to_string))
        })
        .or_else(|| {
            value
                .get("error")
                .and_then(|e| {
                    e.as_str()
                        .map(str::to_string)
                        .or_else(|| e.get("code").and_then(Value::as_str).map(str::to_string))
                        .or_else(|| e.get("message").and_then(Value::as_str).map(str::to_string))
                })
        })
        .unwrap_or_default();
    let lower = detail_raw.to_ascii_lowercase();

    if status == StatusCode::PAYMENT_REQUIRED
        || lower.contains("insufficient")
        || lower.contains("balance too low")
        || lower.contains("not enough")
    {
        return (
            RoutstrErrorKind::InsufficientBalance,
            "Routstr balance is too low for this request (402). Top up with Lightning or Cashu."
                .to_string(),
        );
    }
    if lower.contains("already spent") || lower.contains("token spent") || lower.contains("double spend") {
        return (
            RoutstrErrorKind::TokenAlreadySpent,
            "This Cashu token has already been spent.".to_string(),
        );
    }
    if status == StatusCode::SERVICE_UNAVAILABLE
        || lower.contains("mint_unreachable")
        || lower.contains("mint unreachable")
        || lower.contains("mint unavailable")
    {
        return (
            RoutstrErrorKind::MintUnreachable,
            "Routstr could not reach the Cashu mint (503). Retry in a moment or try another mint."
                .to_string(),
        );
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return (
            RoutstrErrorKind::Unauthorized,
            "Routstr rejected this API key (401/403). Check or replace your key in AI Settings."
                .to_string(),
        );
    }
    (
        RoutstrErrorKind::Other,
        format!("Routstr request failed ({status})."),
    )
}

/// Parse a Nostr Kind `38421` Routstr provider announcement event.
pub fn parse_routstr_node_event(event: &Event) -> Option<RoutstrNodeListing> {
    if event.kind.as_u16() != ROUTSTR_PROVIDER_ANNOUNCEMENT_KIND {
        return None;
    }
    let mut d_tag = String::new();
    let mut name = String::new();
    let mut description = String::new();
    let mut endpoints = Vec::new();
    let mut onion_endpoints = Vec::new();
    let mut mints = Vec::new();
    let mut models = Vec::new();

    if !event.content.trim().is_empty()
        && let Ok(parsed) = serde_json::from_str::<Value>(&event.content)
    {
        if let Some(n) = string_field(&parsed, &["name", "title"]) {
            name = n;
        }
        if let Some(about) = string_field(&parsed, &["description", "about"]) {
            description = about;
        }
        if let Some(urls) = parsed.get("urls").and_then(Value::as_array) {
            for u in urls.iter().filter_map(Value::as_str) {
                push_node_endpoint(u, &mut endpoints, &mut onion_endpoints);
            }
        }
        if let Some(u) = string_field(&parsed, &["url", "endpoint", "base_url"]) {
            push_node_endpoint(&u, &mut endpoints, &mut onion_endpoints);
        }
        if let Some(ms) = parsed.get("mints").and_then(Value::as_array) {
            for m in ms.iter().filter_map(Value::as_str) {
                let t = m.trim().trim_end_matches('/').to_string();
                if !t.is_empty() && !mints.contains(&t) {
                    mints.push(t);
                }
            }
        }
    }

    for tag in event.tags.iter() {
        let vals = tag.as_slice();
        if vals.len() < 2 {
            continue;
        }
        match vals[0].as_str() {
            "d" if d_tag.is_empty() => d_tag = vals[1].trim().to_string(),
            "name" | "title" if name.is_empty() => name = vals[1].trim().to_string(),
            "about" | "description" if description.is_empty() => {
                description = vals[1].trim().to_string();
            }
            "u" | "url" | "endpoint" => {
                push_node_endpoint(&vals[1], &mut endpoints, &mut onion_endpoints);
            }
            "mint" => {
                let m = vals[1].trim().trim_end_matches('/').to_string();
                if !m.is_empty() && !mints.contains(&m) {
                    mints.push(m);
                }
            }
            "m" | "model" => {
                let m = vals[1].trim().to_string();
                if !m.is_empty() && !models.contains(&m) {
                    models.push(m);
                }
            }
            _ => {}
        }
    }

    if endpoints.is_empty() && onion_endpoints.is_empty() {
        return None;
    }

    if name.is_empty() {
        name = endpoints
            .first()
            .or_else(|| onion_endpoints.first())
            .and_then(|u| Url::parse(u).ok())
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "Routstr Node".to_string());
    }

    Some(RoutstrNodeListing {
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        d_tag,
        name,
        description,
        endpoints,
        onion_endpoints,
        mints,
        models,
        created_at: event.created_at.as_secs(),
    })
}

fn push_node_endpoint(raw: &str, clearnet: &mut Vec<String>, onion: &mut Vec<String>) {
    let trimmed = raw.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return;
    }
    let normalized = normalize_routstr_root(Some(parsed.as_str()));
    let is_onion = parsed
        .host_str()
        .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"));
    if is_onion && matches!(parsed.scheme(), "http" | "https") {
        if !onion.contains(&normalized) {
            onion.push(normalized);
        }
    } else if parsed.scheme() == "https"
        && nostrblue_protocol::validation::is_public_host(&parsed)
        && !clearnet.contains(&normalized)
    {
        clearnet.push(normalized);
    }
}

pub async fn get_balance(api_key: &str) -> Result<RoutstrBalance, String> {
    get_balance_with_base(None, api_key).await
}

pub async fn get_balance_with_base(
    base_url: Option<&str>,
    api_key: &str,
) -> Result<RoutstrBalance, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/v1/balance/info");
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let value = send_request(Method::GET, &url, Some(headers), None).await?;
    Ok(RoutstrBalance {
        balance_msats: number_field(&value, &["balance"]).map(|n| n as u64),
        total_spent_msats: number_field(&value, &["total_spent"]).map(|n| n as u64),
        total_requests: number_field(&value, &["total_requests"]).map(|n| n as u64),
        raw_json: pretty_json(&value),
    })
}

pub async fn get_balance_history(
    base_url: Option<&str>,
    api_key: &str,
) -> Result<Vec<RoutstrHistoryEntry>, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/v1/balance/history");
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let value = send_request(Method::GET, &url, Some(headers), None).await?;
    Ok(parse_balance_history(&value))
}

/// Format a signed millisatoshi history amount for display without truncating
/// sub-satoshi amounts to `0 sats`.
pub fn format_history_amount_msats(msats: i64) -> String {
    if msats == 0 {
        return "0 sats".to_string();
    }
    let sign = if msats < 0 { "-" } else { "" };
    let abs = msats.unsigned_abs();
    let whole = abs / 1000;
    let rem = abs % 1000;
    if rem == 0 {
        let unit = if whole == 1 { "sat" } else { "sats" };
        format!("{sign}{whole} {unit}")
    } else {
        let frac = format!("{rem:03}");
        let trimmed = frac.trim_end_matches('0');
        format!("{sign}{whole}.{trimmed} sats")
    }
}

fn parse_history_amount_msats(item: &Value) -> Option<i64> {
    if let Some(v) = number_field(item, &["amount_msats", "cost_msats", "msats", "delta_msats"])
        && v.is_finite()
    {
        return Some(v.round() as i64);
    }
    if let Some(s) = number_field(item, &["amount_sats", "sats", "cost_sats"])
        && s.is_finite()
    {
        return Some((s * 1000.0).round() as i64);
    }
    let amount = number_field(item, &["amount", "cost", "delta"]).filter(|v| v.is_finite())?;
    let unit = string_field(item, &["unit", "currency"]).map(|u| u.trim().to_ascii_lowercase());
    match unit.as_deref() {
        Some("sat" | "sats" | "satoshi" | "satoshis") => Some((amount * 1000.0).round() as i64),
        Some("btc") => Some((amount * 100_000_000_000.0).round() as i64),
        Some("msat" | "msats" | "millisat" | "millisats") | None => Some(amount.round() as i64),
        Some(_) => None,
    }
}

pub fn parse_balance_history(value: &Value) -> Vec<RoutstrHistoryEntry> {
    let items = value
        .get("history")
        .or_else(|| value.get("transactions"))
        .or_else(|| value.get("data"))
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let id = string_field(item, &["id", "request_id", "tx_id"])
                .unwrap_or_else(|| format!("entry-{idx}"));
            let entry_type = string_field(item, &["type", "kind", "action"])
                .unwrap_or_else(|| "usage".to_string());
            let model = string_field(item, &["model", "model_id"]);
            let amount_msats = parse_history_amount_msats(item);
            let created_at = number_field(item, &["created_at", "timestamp", "ts"])
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v as u64);
            let status = string_field(item, &["status"]);
            RoutstrHistoryEntry {
                id,
                entry_type,
                model,
                amount_msats,
                created_at,
                status,
            }
        })
        .collect()
}

pub async fn create_lightning_invoice_with_base(
    base_url: Option<&str>,
    amount_sats: u64,
    purpose: &str,
    api_key: Option<&str>,
) -> Result<RoutstrLightningInvoice, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/lightning/invoice");
    let mut headers = Vec::new();
    if let Some(key) = api_key {
        headers.push(("Authorization".to_string(), format!("Bearer {key}")));
    }
    let body = json!({ "amount_sats": amount_sats, "purpose": purpose });
    let value = send_request(Method::POST, &url, Some(headers), Some(body)).await?;
    let invoice_id = string_field(&value, &["invoice_id"])
        .ok_or_else(|| "Routstr invoice response missing invoice_id (<redacted response>)".to_string())?;
    Ok(RoutstrLightningInvoice {
        invoice_id,
        bolt11: string_field(&value, &["bolt11", "payment_request"]),
        amount_sats: number_field(&value, &["amount_sats"]).map(|n| n as u64),
        expires_at: number_field(&value, &["expires_at"]).map(|n| n as u64),
        payment_hash: string_field(&value, &["payment_hash"]),
        raw_json: pretty_json(&value),
    })
}

pub async fn get_lightning_invoice_status_with_base(
    base_url: Option<&str>,
    invoice_id: &str,
) -> Result<RoutstrInvoiceStatus, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/lightning/invoice/{invoice_id}/status");
    let value = send_request(Method::GET, &url, None, None).await?;
    Ok(parse_invoice_status(&value))
}

/// Build the JSON request body for `POST /lightning/recover`.
///
/// Routstr expects `{"bolt11": "<paid BOLT11 invoice>"}`; sending any other
/// field name causes HTTP 422.
fn build_recover_lightning_key_body(bolt11: &str) -> Result<Value, String> {
    let trimmed = bolt11.trim();
    let stripped = if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("lightning:") {
        trimmed[10..].trim()
    } else {
        trimmed
    };
    if stripped.is_empty() {
        return Err("Enter the paid BOLT11 Lightning invoice (lnbc...)".to_string());
    }
    let lower_prefix = stripped
        .get(..2)
        .map(|p| p.to_ascii_lowercase())
        .unwrap_or_default();
    if lower_prefix != "ln" {
        return Err(
            "Enter a valid BOLT11 Lightning invoice (starts with lnbc...), not a payment hash or invoice ID"
                .to_string(),
        );
    }
    Ok(json!({ "bolt11": stripped }))
}

/// Recover a lost Routstr API key using a previously paid BOLT11 Lightning
/// invoice via `POST /lightning/recover`.
pub async fn recover_lightning_key(
    base_url: Option<&str>,
    bolt11: &str,
) -> Result<RoutstrInvoiceStatus, String> {
    let body = build_recover_lightning_key_body(bolt11)?;
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/lightning/recover");
    let value = send_request(Method::POST, &url, None, Some(body)).await?;
    Ok(parse_invoice_status(&value))
}

fn parse_invoice_status(value: &Value) -> RoutstrInvoiceStatus {
    RoutstrInvoiceStatus {
        status: string_field(value, &["status"]),
        api_key: string_field(value, &["api_key"]),
        amount_sats: number_field(value, &["amount_sats"]).map(|n| n as u64),
        paid_at: number_field(value, &["paid_at"]).map(|n| n as u64),
        raw_json: pretty_json(value),
    }
}

pub async fn topup_with_cashu_with_base(
    base_url: Option<&str>,
    api_key: &str,
    cashu_token: &str,
) -> Result<RoutstrTopupResult, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/v1/balance/topup");
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let body = json!({ "cashu_token": cashu_token });
    let value = send_request(Method::POST, &url, Some(headers), Some(body)).await?;
    Ok(RoutstrTopupResult {
        msats: number_field(&value, &["msats"]).map(|n| n as u64),
        raw_json: pretty_json(&value),
    })
}

pub async fn create_key_from_cashu_with_base(
    base_url: Option<&str>,
    cashu_token: &str,
) -> Result<String, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let base = format!("{root}/v1/balance/create");
    let mut url = Url::parse(&base).map_err(|e| format!("Invalid Routstr URL: {e}"))?;
    // NOTE: The Cashu token travels as a GET query parameter because the Routstr
    // `/balance/create` endpoint is GET-only upstream.
    url.query_pairs_mut()
        .append_pair("initial_balance_token", cashu_token);
    let url = url.to_string();
    let value = send_request(Method::GET, &url, None, None).await?;
    string_field(&value, &["api_key"])
        .ok_or_else(|| "Routstr balance/create response missing api_key (<redacted response>)".to_string())
}

pub async fn refund(api_key: &str) -> Result<RoutstrRefundResult, String> {
    refund_with_base(None, api_key).await
}

pub async fn refund_with_base(
    base_url: Option<&str>,
    api_key: &str,
) -> Result<RoutstrRefundResult, String> {
    let root = normalize_routstr_root(base_url);
    validate_routstr_base_url(&root)?;
    let url = format!("{root}/v1/balance/refund");
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let value = send_request(Method::POST, &url, Some(headers), None).await?;
    Ok(RoutstrRefundResult {
        token: string_field(&value, &["token", "cashu_token"]),
        sats: number_field(&value, &["sats"]).map(|n| n as u64),
        msats: number_field(&value, &["msats"]).map(|n| n as u64),
        raw_json: pretty_json(&value),
    })
}

async fn send_request(
    method: Method,
    url: &str,
    headers: Option<Vec<(String, String)>>,
    body: Option<Value>,
) -> Result<Value, String> {
    let no_headers = Vec::new();
    let headers = headers.as_ref().unwrap_or(&no_headers);
    let JsonResponse { status, value, body_len } =
        http_json::send("Routstr", method, url, headers, body.as_ref()).await?;
    if !status.is_success() {
        let (kind, msg) = classify_routstr_error(status, &value);
        return Err(match kind {
            RoutstrErrorKind::Other => {
                format!("{msg} {}", http_json::redacted_body(body_len))
            }
            _ => msg,
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Tag};

    #[test]
    fn normalizes_routstr_roots_and_v1_paths() {
        assert_eq!(normalize_routstr_root(None), "https://api.routstr.com");
        assert_eq!(
            normalize_routstr_root(Some("https://node.example.com/v1/")),
            "https://node.example.com"
        );
        assert_eq!(
            routstr_v1_base_url(Some("https://node.example.com")),
            "https://node.example.com/v1"
        );
        assert_eq!(
            routstr_v1_base_url(Some("https://node.example.com/v1")),
            "https://node.example.com/v1"
        );
    }

    #[test]
    fn classifies_structured_routstr_errors() {
        let (kind, msg) = classify_routstr_error(
            StatusCode::PAYMENT_REQUIRED,
            &json!({"detail": "Insufficient balance"}),
        );
        assert_eq!(kind, RoutstrErrorKind::InsufficientBalance);
        assert!(msg.contains("402"));

        let (kind, _) = classify_routstr_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"detail": "mint_unreachable"}),
        );
        assert_eq!(kind, RoutstrErrorKind::MintUnreachable);

        let (kind, _) = classify_routstr_error(
            StatusCode::BAD_REQUEST,
            &json!({"detail": "Cashu token already spent"}),
        );
        assert_eq!(kind, RoutstrErrorKind::TokenAlreadySpent);
    }

    #[test]
    fn parses_kind_38421_node_announcement() {
        let keys = Keys::generate();
        let event = EventBuilder::new(
            Kind::Custom(ROUTSTR_PROVIDER_ANNOUNCEMENT_KIND),
            r#"{"name":"Sovereign Node","description":"Fast open-weights inference"}"#,
        )
        .tags(vec![
            Tag::identifier("sovereign-1"),
            Tag::custom("u", ["https://ai.sovereign.test/v1".to_string()]),
            Tag::custom("u", ["http://sovereignnode1234.onion".to_string()]),
            Tag::custom("mint", ["https://mint.minibits.cash/Bitcoin".to_string()]),
            Tag::custom("m", ["deepseek/deepseek-r1".to_string()]),
        ])
        .finalize(&keys)
        .unwrap();

        let listing = parse_routstr_node_event(&event).unwrap();
        assert_eq!(listing.name, "Sovereign Node");
        assert_eq!(listing.endpoints, vec!["https://ai.sovereign.test"]);
        assert_eq!(listing.onion_endpoints, vec!["http://sovereignnode1234.onion"]);
        assert_eq!(listing.mints, vec!["https://mint.minibits.cash/Bitcoin"]);
        assert_eq!(listing.models, vec!["deepseek/deepseek-r1"]);
        assert_eq!(
            listing.preferred_endpoint(false).as_deref(),
            Some("https://ai.sovereign.test")
        );
        assert_eq!(
            listing.preferred_endpoint(true).as_deref(),
            Some("http://sovereignnode1234.onion")
        );
    }

    #[test]
    fn parses_balance_history_entries() {
        let value = json!({
            "history": [
                {
                    "id": "req-1",
                    "type": "chat",
                    "model": "gpt-4o-mini",
                    "cost_msats": 4200,
                    "created_at": 1750000100,
                    "status": "completed"
                }
            ]
        });
        let entries = parse_balance_history(&value);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "req-1");
        assert_eq!(entries[0].amount_msats, Some(4200));
        assert_eq!(entries[0].model.as_deref(), Some("gpt-4o-mini"));

        // Routstr v1/balance/history returns `amount` + `unit` (`msat` / `sat`).
        let v1_payload = json!({
            "transactions": [
                { "id": "tx-msat", "type": "debit", "amount": -450, "unit": "msat", "model": "openai/gpt-4o" },
                { "id": "tx-sat", "type": "topup", "amount": 250, "unit": "sat" },
                { "id": "tx-default", "type": "usage", "amount": 1500 },
                { "id": "tx-fiat", "type": "other", "amount": 5, "unit": "usd" }
            ]
        });
        let v1_entries = parse_balance_history(&v1_payload);
        assert_eq!(v1_entries.len(), 4);
        assert_eq!(v1_entries[0].amount_msats, Some(-450));
        assert_eq!(v1_entries[1].amount_msats, Some(250_000));
        assert_eq!(v1_entries[2].amount_msats, Some(1500));
        assert_eq!(v1_entries[3].amount_msats, None);

        assert_eq!(format_history_amount_msats(0), "0 sats");
        assert_eq!(format_history_amount_msats(1000), "1 sat");
        assert_eq!(format_history_amount_msats(4200), "4.2 sats");
        assert_eq!(format_history_amount_msats(-450), "-0.45 sats");
    }

    #[test]
    fn parses_balance_msats() {
        let value: Value = serde_json::from_str(
            r#"{"api_key":"sk-abc","balance":8500000,"reserved":0,"total_requests":42,"total_spent":1500000}"#,
        )
        .unwrap();
        let balance = RoutstrBalance {
            balance_msats: number_field(&value, &["balance"]).map(|n| n as u64),
            total_spent_msats: number_field(&value, &["total_spent"]).map(|n| n as u64),
            total_requests: number_field(&value, &["total_requests"]).map(|n| n as u64),
            raw_json: pretty_json(&value),
        };
        assert_eq!(balance.balance_msats, Some(8500000));
        assert_eq!(balance.total_spent_msats, Some(1500000));
        assert_eq!(balance.total_requests, Some(42));
    }

    #[test]
    fn parses_invoice_status_with_api_key() {
        let value: Value = serde_json::from_str(
            r#"{"status":"paid","api_key":"sk-paid-key","amount_sats":1000,"paid_at":1750000500}"#,
        )
        .unwrap();
        let status = parse_invoice_status(&value);
        assert_eq!(status.status.as_deref(), Some("paid"));
        assert_eq!(status.api_key.as_deref(), Some("sk-paid-key"));
    }

    #[test]
    fn parses_invoice_status_pending() {
        let value: Value = serde_json::from_str(
            r#"{"status":"pending","api_key":null,"amount_sats":1000,"paid_at":null}"#,
        )
        .unwrap();
        let status = parse_invoice_status(&value);
        assert_eq!(status.status.as_deref(), Some("pending"));
        assert!(status.api_key.is_none());
    }

    #[test]
    fn parses_refund_with_string_sats() {
        let value: Value = serde_json::from_str(
            r#"{"token":"cashuAeyJ0b2tlbiI6...","sats":"1000"}"#,
        )
        .unwrap();
        let refund = RoutstrRefundResult {
            token: string_field(&value, &["token", "cashu_token"]),
            sats: number_field(&value, &["sats"]).map(|n| n as u64),
            msats: number_field(&value, &["msats"]).map(|n| n as u64),
            raw_json: pretty_json(&value),
        };
        assert_eq!(refund.token.as_deref(), Some("cashuAeyJ0b2tlbiI6..."));
        assert_eq!(refund.sats, Some(1000));
        assert!(refund.msats.is_none());
    }

    #[test]
    fn parses_topup_result() {
        let value: Value = serde_json::from_str(r#"{"msats":1000000}"#).unwrap();
        let topup = RoutstrTopupResult {
            msats: number_field(&value, &["msats"]).map(|n| n as u64),
            raw_json: pretty_json(&value),
        };
        assert_eq!(topup.msats, Some(1000000));
    }

    #[test]
    fn recover_lightning_key_body_sends_only_bolt11_field() {
        let invoice = "lnbc10u1p3exampleinvoice";
        let body = build_recover_lightning_key_body(&format!("  lightning:{invoice}  "))
            .expect("valid BOLT11 with lightning: URI prefix");
        let obj = body.as_object().expect("JSON object body");
        assert_eq!(obj.len(), 1);
        assert_eq!(obj.get("bolt11").and_then(Value::as_str), Some(invoice));
        assert!(!obj.contains_key("payment_hash"));
        assert!(!obj.contains_key("invoice_id"));

        // Uppercase BOLT11 (e.g. from QR codes) is accepted
        let upper = build_recover_lightning_key_body("LNBC10U1P3EXAMPLE").expect("uppercase BOLT11");
        assert_eq!(
            upper.get("bolt11").and_then(Value::as_str),
            Some("LNBC10U1P3EXAMPLE")
        );

        // Empty strings and raw hex payment hashes are rejected
        assert!(build_recover_lightning_key_body("").is_err());
        assert!(build_recover_lightning_key_body("   ").is_err());
        assert!(build_recover_lightning_key_body(&"ab".repeat(32)).is_err());
    }
}
