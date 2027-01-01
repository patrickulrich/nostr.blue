//! Zero-dependency Streamable HTTP MCP (Model Context Protocol) client.
//!
//! Implements the MCP Streamable HTTP JSON-RPC 2.0 transport
//! (`protocolVersion: "2025-03-26"`), handling both `application/json` and
//! `text/event-stream` (SSE) responses, optional `Mcp-Session-Id` session
//! headers, optional `Authorization: Bearer` headers, bounded downloads
//! (`MAX_MCP_RESPONSE_BYTES = 256 KiB`), and UTF-8-safe LLM output truncation
//! (`MAX_TOOL_OUTPUT_BYTES = 16 KiB`).
//!
//! Routes all HTTP traffic through `nostrblue_platform::http::http_client()`
//! so native SOCKS5/Tor proxy configuration applies automatically.

use nostrblue_platform::http::{is_onion_host, is_proxy_active, REQUEST_TIMEOUT};
#[cfg(not(target_arch = "wasm32"))]
use nostrblue_platform::http::{
    pinned_http_client, read_response_bytes_bounded, resolve_and_validate_public_host,
    send_with_timeout,
};
#[cfg(all(target_arch = "wasm32", not(feature = "web")))]
use nostrblue_platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};

/// Supported MCP Streamable HTTP protocol version.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
/// Hard download ceiling for any single MCP response (256 KiB).
pub const MAX_MCP_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum byte length of a single tool result forwarded into LLM context (16 KiB).
pub const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;

static NEXT_RPC_ID: AtomicU64 = AtomicU64::new(1);

/// Authentication mode for an MCP Streamable HTTP endpoint.
///
/// Manual `Debug` redacts bearer tokens so credentials never leak into logs or
/// panic payloads.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum McpAuth {
    #[default]
    None,
    Bearer(String),
}

impl fmt::Debug for McpAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("McpAuth::None"),
            Self::Bearer(_) => f.write_str("McpAuth::Bearer([REDACTED])"),
        }
    }
}

/// Typed error returned by Streamable HTTP MCP requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpError {
    InvalidEndpoint(String),
    Http { status: u16, reason: String },
    JsonRpc { code: i64, message: String },
    Parse(String),
    Network(String),
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint(msg) => write!(f, "Invalid MCP endpoint: {msg}"),
            Self::Http { status, reason } => write!(f, "MCP HTTP {status}: {reason}"),
            Self::JsonRpc { code, message } => write!(f, "MCP JSON-RPC error {code}: {message}"),
            Self::Parse(msg) => write!(f, "MCP parse error: {msg}"),
            Self::Network(msg) => write!(f, "MCP network error: {msg}"),
        }
    }
}

impl std::error::Error for McpError {}

/// Server metadata + optional session ID returned by `initialize`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServerInfo {
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub session_id: Option<String>,
}

/// Tool schema returned by `tools/list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default = "default_object_schema")]
    pub input_schema: Value,
}

fn default_object_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

/// Result returned by `tools/call`.
#[derive(Clone, Debug, PartialEq)]
pub struct McpCallResult {
    pub content: Value,
    pub text: String,
    pub is_error: bool,
    pub truncated: bool,
}

fn is_forbidden_metadata_or_link_local_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_link_local()
        || ip.is_unspecified()
        || o[0] == 0
        // Alibaba Cloud IMDS (`100.100.100.200`)
        || o == [100, 100, 100, 200]
        || o[0] >= 224
}

fn is_forbidden_metadata_or_link_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_metadata_or_link_local_ipv4(v4),
        IpAddr::V6(v6) => {
            if v6.is_unspecified() {
                return true;
            }
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_metadata_or_link_local_ipv4(v4);
            }
            // Block deprecated IPv4-compatible IPv6 (`::/96`, e.g. `::a9fe:a9fe`)
            // while still permitting `::1` loopback when `allow_private_http == true`.
            #[allow(deprecated)]
            if v6.to_ipv4().is_some() && !v6.is_loopback() {
                return true;
            }
            // AWS IPv6 IMDS (`fd00:ec2::254`)
            if v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
                return true;
            }
            let s = v6.segments();
            let is_link_local = (s[0] & 0xffc0) == 0xfe80;
            let is_site_local = (s[0] & 0xffc0) == 0xfec0;
            let is_multicast = (s[0] & 0xff00) == 0xff00;
            let is_nat64 = (s[0] == 0x0064
                && s[1] == 0xff9b
                && s[2] == 0
                && s[3] == 0
                && s[4] == 0
                && s[5] == 0)
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001);
            let is_ipv4_translated =
                s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0xffff && s[5] == 0;
            let is_6to4 = s[0] == 0x2002;
            let is_teredo = s[0] == 0x2001 && s[1] == 0x0000;
            is_link_local
                || is_site_local
                || is_multicast
                || is_nat64
                || is_ipv4_translated
                || is_6to4
                || is_teredo
        }
    }
}

fn is_forbidden_metadata_or_link_local(parsed: &url::Url) -> bool {
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => is_forbidden_metadata_or_link_local_ipv4(ip),
        Some(url::Host::Ipv6(ip)) => is_forbidden_metadata_or_link_local_ip(IpAddr::V6(ip)),
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            lower == "metadata"
                || lower == "metadata.google.internal"
                || lower.ends_with(".metadata.google.internal")
                || lower == "metadata.goog"
                || lower.ends_with(".metadata.goog")
                || lower == "metadata.azure.com"
                || lower.ends_with(".metadata.azure.com")
                || lower == "instance-data"
                || lower == "instance-data.ec2.internal"
                || lower.ends_with(".ec2.internal")
        }
        None => true,
    }
}

fn validate_mcp_endpoint_with_proxy(
    raw: &str,
    allow_private_http: bool,
    allow_onion: bool,
) -> Result<String, McpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(McpError::InvalidEndpoint("Endpoint URL is empty".to_string()));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::InvalidEndpoint(
            "Endpoint URL must not contain whitespace or control characters".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| McpError::InvalidEndpoint("Must be an absolute URL".to_string()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(McpError::InvalidEndpoint(
            "Endpoint URL must not contain embedded credentials".to_string(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(McpError::InvalidEndpoint(
            "Endpoint URL must not contain a fragment".to_string(),
        ));
    }
    if is_forbidden_metadata_or_link_local(&parsed) {
        return Err(McpError::InvalidEndpoint(
            "Link-local, unspecified, and cloud metadata MCP endpoints are not permitted"
                .to_string(),
        ));
    }
    if parsed.host_str().is_some_and(is_onion_host) {
        if !allow_onion {
            return Err(McpError::InvalidEndpoint(
                ".onion MCP endpoints require an active Tor/SOCKS5 proxy".to_string(),
            ));
        }
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(McpError::InvalidEndpoint(
                "Endpoint URL must use https:// (or http:// for .onion/local dev servers)"
                    .to_string(),
            ));
        }
        return Ok(parsed.to_string());
    }
    let is_public = nostrblue_protocol::validation::is_public_host(&parsed);
    match parsed.scheme() {
        "https" => {
            if !is_public && !allow_private_http {
                return Err(McpError::InvalidEndpoint(
                    "Private/local MCP endpoints are not permitted here".to_string(),
                ));
            }
            Ok(parsed.to_string())
        }
        "http" if allow_private_http && !is_public => Ok(parsed.to_string()),
        "http" => Err(McpError::InvalidEndpoint(
            "Public MCP endpoints must use https://".to_string(),
        )),
        _ => Err(McpError::InvalidEndpoint(
            "Endpoint URL must use https:// (or http:// for local dev servers)".to_string(),
        )),
    }
}

/// Validate an MCP endpoint URL.
///
/// Public endpoints must use `https://` with no embedded credentials or
/// fragment. When `allow_private_http` is `true` (e.g. user-configured local
/// desktop MCP server), non-public hosts (`localhost`, RFC 1918, etc.) may use
/// plain `http://`. Link-local, unspecified, IPv6-transition/tunnel, and cloud
/// metadata endpoints are ALWAYS rejected; `.onion` endpoints require an active
/// native Tor/SOCKS5 proxy.
pub fn validate_mcp_endpoint(raw: &str, allow_private_http: bool) -> Result<String, McpError> {
    validate_mcp_endpoint_with_proxy(raw, allow_private_http, is_proxy_active())
}

/// Truncate `input` to at most `max_bytes` bytes on a valid UTF-8 char
/// boundary. Returns `(slice_owned, was_truncated)`.
pub fn truncate_tool_output_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

/// Bound any serialized tool output to `max_bytes` while guaranteeing the
/// returned string remains valid JSON (whenever `max_bytes >= 2`) and NEVER
/// exceeds `max_bytes`, even under worst-case 6x JSON control-character
/// escaping (`\u0000`) or tiny `max_bytes` budgets (`P2-11`).
pub fn format_bounded_tool_result(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let empty_wrapper = json!({
        "truncated": true,
        "original_bytes": raw.len(),
        "preview": "",
    })
    .to_string();
    if empty_wrapper.len() > max_bytes {
        let minimal = r#"{"truncated":true}"#;
        if minimal.len() <= max_bytes {
            return minimal.to_string();
        }
        if max_bytes >= 2 {
            return "{}".to_string();
        }
        return String::new();
    }

    let preview_escaped_budget = max_bytes - empty_wrapper.len();
    let mut lo = 0usize;
    let mut hi = raw.len().min(preview_escaped_budget);
    while hi > 0 && !raw.is_char_boundary(hi) {
        hi -= 1;
    }

    let mut best = 0usize;
    while lo <= hi {
        let mid_raw = lo + (hi - lo) / 2;
        let mut mid = mid_raw;
        while mid > lo && !raw.is_char_boundary(mid) {
            mid -= 1;
        }
        if mid == lo && mid_raw > lo {
            let mut up = mid_raw;
            while up < hi && !raw.is_char_boundary(up) {
                up += 1;
            }
            mid = up;
        }
        // `serde_json::to_string(&str)` adds 2 surrounding quote bytes which are
        // already counted in `empty_wrapper` (`"preview":""`).
        let escaped_len = serde_json::to_string(&raw[..mid])
            .map(|s| s.len().saturating_sub(2))
            .unwrap_or(usize::MAX);
        if escaped_len <= preview_escaped_budget {
            best = mid;
            if mid == hi {
                break;
            }
            let mut next = mid + 1;
            while next < hi && !raw.is_char_boundary(next) {
                next += 1;
            }
            lo = next;
        } else {
            if mid == 0 {
                break;
            }
            let mut prev = mid - 1;
            while prev > lo && !raw.is_char_boundary(prev) {
                prev -= 1;
            }
            if prev >= mid {
                break;
            }
            hi = prev;
        }
    }

    let wrapped = json!({
        "truncated": true,
        "original_bytes": raw.len(),
        "preview": &raw[..best],
    })
    .to_string();
    debug_assert!(wrapped.len() <= max_bytes);
    wrapped
}

#[derive(Deserialize)]
struct JsonRpcResponse {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<JsonRpcErrorBody>,
}

#[derive(Deserialize)]
struct JsonRpcErrorBody {
    code: i64,
    message: String,
}

/// Parse either a plain `application/json` JSON-RPC 2.0 body or an SSE
/// `text/event-stream` stream containing JSON-RPC `data:` frames.
fn parse_jsonrpc_body(
    body: &str,
    content_type: Option<&str>,
    expected_id: u64,
) -> Result<Value, McpError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(McpError::Parse("Empty MCP response body".to_string()));
    }
    let looks_sse = content_type
        .map(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false)
        || trimmed.starts_with("event:")
        || trimmed.starts_with("data:");

    if looks_sse {
        let frames = extract_sse_data_frames(trimmed);
        let mut fallback: Option<JsonRpcResponse> = None;
        for frame in frames {
            let Ok(rpc) = serde_json::from_str::<JsonRpcResponse>(&frame) else {
                continue;
            };
            let matches_id = rpc
                .id
                .as_ref()
                .and_then(|v| v.as_u64())
                .is_some_and(|id| id == expected_id);
            if matches_id {
                return unwrap_rpc_response(rpc);
            }
            if rpc.result.is_some() || rpc.error.is_some() {
                fallback = Some(rpc);
            }
        }
        if let Some(rpc) = fallback {
            return unwrap_rpc_response(rpc);
        }
        return Err(McpError::Parse(
            "SSE response did not contain a valid JSON-RPC payload".to_string(),
        ));
    }

    let rpc: JsonRpcResponse = serde_json::from_str(trimmed)
        .map_err(|e| McpError::Parse(format!("Invalid JSON-RPC response: {e}")))?;
    unwrap_rpc_response(rpc)
}

fn unwrap_rpc_response(rpc: JsonRpcResponse) -> Result<Value, McpError> {
    if let Some(err) = rpc.error {
        return Err(McpError::JsonRpc {
            code: err.code,
            message: err.message,
        });
    }
    rpc.result
        .ok_or_else(|| McpError::Parse("JSON-RPC response missing result and error".to_string()))
}

/// Extract concatenated `data:` payloads per SSE event block.
fn extract_sse_data_frames(body: &str) -> Vec<String> {
    let mut frames = Vec::new();
    let mut current_data: Vec<&str> = Vec::new();
    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !current_data.is_empty() {
                frames.push(current_data.join("\n"));
                current_data.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            current_data.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if !current_data.is_empty() {
        frames.push(current_data.join("\n"));
    }
    frames
}

async fn post_jsonrpc(
    endpoint: &str,
    session_id: Option<&str>,
    auth: &McpAuth,
    method: &str,
    params: Value,
    allow_private_http: bool,
) -> Result<(Value, Option<String>), McpError> {
    let valid_url = validate_mcp_endpoint(endpoint, allow_private_http)?;
    let rpc_id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let payload = json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "method": method,
        "params": params,
    });

    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    let (status, content_type, next_session_id, x_reason, body) = {
        let mut req_headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/event-stream".to_string(),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "MCP-Protocol-Version".to_string(),
                MCP_PROTOCOL_VERSION.to_string(),
            ),
        ];
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req_headers.push(("Mcp-Session-Id".to_string(), sid.to_string()));
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req_headers.push(("Authorization".to_string(), format!("Bearer {trimmed}")));
            }
        }
        let body_json = serde_json::to_string(&payload)
            .map_err(|e| McpError::Parse(format!("Failed to serialize MCP payload: {e}")))?;
        let resp = crate::http_json::wasm_fetch::send_no_redirect_wasm(
            "MCP",
            "POST",
            &valid_url,
            &req_headers,
            Some(&body_json),
            REQUEST_TIMEOUT.as_millis() as u32,
            MAX_MCP_RESPONSE_BYTES,
        )
        .await
        .map_err(McpError::Network)?;
        let next_sid = resp
            .mcp_session_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (resp.status, resp.content_type, next_sid, resp.x_reason, resp.text)
    };

    #[cfg(not(target_arch = "wasm32"))]
    let (status, content_type, next_session_id, x_reason, body) = {
        let parsed = url::Url::parse(&valid_url)
            .map_err(|e| McpError::InvalidEndpoint(format!("Invalid URL: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| McpError::InvalidEndpoint("Endpoint URL missing host".to_string()))?;
        let client = if is_onion_host(host) {
            pinned_http_client(host, &[], false, REQUEST_TIMEOUT).map_err(McpError::Network)?
        } else {
            let port = parsed.port_or_known_default().ok_or_else(|| {
                McpError::InvalidEndpoint("Endpoint URL missing port".to_string())
            })?;
            let require_public =
                !allow_private_http || nostrblue_protocol::validation::is_public_host(&parsed);
            let addrs = resolve_and_validate_public_host(host, port, |ip| {
                is_forbidden_metadata_or_link_local_ip(ip)
                    || (require_public && !nostrblue_protocol::validation::is_public_ip(ip))
            })
            .await
            .map_err(McpError::InvalidEndpoint)?;
            pinned_http_client(host, &addrs, false, REQUEST_TIMEOUT).map_err(McpError::Network)?
        };
        let mut req = client
            .post(&valid_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION)
            .json(&payload);

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req = req.header("Authorization", format!("Bearer {trimmed}"));
            }
        }

        let resp = send_with_timeout(req, "call MCP server")
            .await
            .map_err(McpError::Network)?;

        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let next_session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let x_reason = resp
            .headers()
            .get("x-reason")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        let body = if status.is_success() {
            let bytes = read_response_bytes_bounded(resp, MAX_MCP_RESPONSE_BYTES)
                .await
                .map_err(McpError::Network)?;
            String::from_utf8(bytes)
                .map_err(|e| McpError::Parse(format!("Non-UTF-8 MCP response: {e}")))?
        } else {
            read_response_bytes_bounded(resp, 4 * 1024)
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        (status, content_type, next_session_id, x_reason, body)
    };

    #[cfg(all(target_arch = "wasm32", not(feature = "web")))]
    let (status, content_type, next_session_id, x_reason, body) = {
        let _ = REQUEST_TIMEOUT;
        let client = http_client().map_err(McpError::Network)?;
        let mut req = client
            .post(&valid_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION)
            .json(&payload);

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req = req.header("Authorization", format!("Bearer {trimmed}"));
            }
        }

        let resp = send_with_timeout(req, "call MCP server")
            .await
            .map_err(McpError::Network)?;

        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let next_session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let x_reason = resp
            .headers()
            .get("x-reason")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = if status.is_success() {
            let bytes = read_response_bytes_bounded(resp, MAX_MCP_RESPONSE_BYTES)
                .await
                .map_err(McpError::Network)?;
            String::from_utf8(bytes)
                .map_err(|e| McpError::Parse(format!("Non-UTF-8 MCP response: {e}")))?
        } else {
            read_response_bytes_bounded(resp, 4 * 1024)
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        (status, content_type, next_session_id, x_reason, body)
    };

    if !status.is_success() {
        let reason = x_reason.unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                status.canonical_reason().unwrap_or("HTTP error").to_string()
            } else {
                truncate_tool_output_utf8(trimmed, 240).0
            }
        });
        return Err(McpError::Http {
            status: status.as_u16(),
            reason,
        });
    }

    let result = parse_jsonrpc_body(&body, content_type.as_deref(), rpc_id)?;
    Ok((result, next_session_id))
}

/// Build a JSON-RPC 2.0 notification object (strictly omitting `"id"`).
fn build_notification_payload(method: &str, params: Option<Value>) -> Value {
    match params {
        Some(p) => json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": p,
        }),
        None => json!({
            "jsonrpc": "2.0",
            "method": method,
        }),
    }
}

/// Whether an HTTP status code is valid for an MCP Streamable HTTP JSON-RPC
/// notification (`200 OK`, `202 Accepted`, or `204 No Content`, including empty
/// response bodies).
fn is_accepted_notification_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 200 | 202 | 204)
}

/// Send a JSON-RPC 2.0 notification (no `"id"` field) over MCP Streamable HTTP,
/// carrying `Mcp-Session-Id`, `MCP-Protocol-Version`, and optional auth header,
/// and accepting HTTP `200`/`202`/`204` responses with empty bodies.
pub async fn post_notification(
    endpoint: &str,
    session_id: Option<&str>,
    auth: &McpAuth,
    method: &str,
    params: Option<Value>,
    allow_private_http: bool,
) -> Result<(), McpError> {
    let valid_url = validate_mcp_endpoint(endpoint, allow_private_http)?;
    let payload = build_notification_payload(method, params);

    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    let (status, x_reason, body) = {
        let mut req_headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/event-stream".to_string(),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "MCP-Protocol-Version".to_string(),
                MCP_PROTOCOL_VERSION.to_string(),
            ),
        ];
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req_headers.push(("Mcp-Session-Id".to_string(), sid.to_string()));
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req_headers.push(("Authorization".to_string(), format!("Bearer {trimmed}")));
            }
        }
        let body_json = serde_json::to_string(&payload)
            .map_err(|e| McpError::Parse(format!("Failed to serialize MCP notification: {e}")))?;
        let resp = crate::http_json::wasm_fetch::send_no_redirect_wasm(
            "MCP",
            "POST",
            &valid_url,
            &req_headers,
            Some(&body_json),
            REQUEST_TIMEOUT.as_millis() as u32,
            4 * 1024,
        )
        .await
        .map_err(McpError::Network)?;
        (resp.status, resp.x_reason, resp.text)
    };

    #[cfg(not(target_arch = "wasm32"))]
    let (status, x_reason, body) = {
        let parsed = url::Url::parse(&valid_url)
            .map_err(|e| McpError::InvalidEndpoint(format!("Invalid URL: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| McpError::InvalidEndpoint("Endpoint URL missing host".to_string()))?;
        let client = if is_onion_host(host) {
            pinned_http_client(host, &[], false, REQUEST_TIMEOUT).map_err(McpError::Network)?
        } else {
            let port = parsed.port_or_known_default().ok_or_else(|| {
                McpError::InvalidEndpoint("Endpoint URL missing port".to_string())
            })?;
            let require_public =
                !allow_private_http || nostrblue_protocol::validation::is_public_host(&parsed);
            let addrs = resolve_and_validate_public_host(host, port, |ip| {
                is_forbidden_metadata_or_link_local_ip(ip)
                    || (require_public && !nostrblue_protocol::validation::is_public_ip(ip))
            })
            .await
            .map_err(McpError::InvalidEndpoint)?;
            pinned_http_client(host, &addrs, false, REQUEST_TIMEOUT).map_err(McpError::Network)?
        };
        let mut req = client
            .post(&valid_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION)
            .json(&payload);

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req = req.header("Authorization", format!("Bearer {trimmed}"));
            }
        }

        let resp = send_with_timeout(req, "notify MCP server")
            .await
            .map_err(McpError::Network)?;

        let status = resp.status();
        let x_reason = resp
            .headers()
            .get("x-reason")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = if is_accepted_notification_status(status) {
            String::new()
        } else {
            read_response_bytes_bounded(resp, 4 * 1024)
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        (status, x_reason, body)
    };

    #[cfg(all(target_arch = "wasm32", not(feature = "web")))]
    let (status, x_reason, body) = {
        let _ = REQUEST_TIMEOUT;
        let client = http_client().map_err(McpError::Network)?;
        let mut req = client
            .post(&valid_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION)
            .json(&payload);

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let McpAuth::Bearer(token) = auth {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req = req.header("Authorization", format!("Bearer {trimmed}"));
            }
        }

        let resp = send_with_timeout(req, "notify MCP server")
            .await
            .map_err(McpError::Network)?;

        let status = resp.status();
        let x_reason = resp
            .headers()
            .get("x-reason")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = if is_accepted_notification_status(status) {
            String::new()
        } else {
            read_response_bytes_bounded(resp, 4 * 1024)
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        (status, x_reason, body)
    };

    if !is_accepted_notification_status(status) {
        let reason = x_reason.unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                status.canonical_reason().unwrap_or("HTTP error").to_string()
            } else {
                truncate_tool_output_utf8(trimmed, 240).0
            }
        });
        return Err(McpError::Http {
            status: status.as_u16(),
            reason,
        });
    }

    Ok(())
}

/// Perform an MCP Streamable HTTP `initialize` handshake followed by the
/// required `notifications/initialized` notification.
pub async fn initialize(
    endpoint: &str,
    auth: &McpAuth,
    allow_private_http: bool,
) -> Result<McpServerInfo, McpError> {
    let params = json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "nostr.blue",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    let (result, session_id) =
        post_jsonrpc(endpoint, None, auth, "initialize", params, allow_private_http).await?;
    if let Err(err) = post_notification(
        endpoint,
        session_id.as_deref(),
        auth,
        "notifications/initialized",
        None,
        allow_private_http,
    )
    .await
    {
        log::warn!("MCP notifications/initialized warning: {err}");
    }
    let server_info = result.get("serverInfo");
    Ok(McpServerInfo {
        server_name: server_info
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        server_version: server_info
            .and_then(|v| v.get("version"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        protocol_version: result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        session_id,
    })
}

/// Discover tools advertised by an MCP Streamable HTTP server via `tools/list`.
pub async fn list_tools(
    endpoint: &str,
    session_id: Option<&str>,
    auth: &McpAuth,
    allow_private_http: bool,
) -> Result<Vec<McpToolSpec>, McpError> {
    let (result, _) = post_jsonrpc(
        endpoint,
        session_id,
        auth,
        "tools/list",
        json!({}),
        allow_private_http,
    )
    .await?;
    let tools_val = result
        .get("tools")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    serde_json::from_value::<Vec<McpToolSpec>>(tools_val)
        .map_err(|e| McpError::Parse(format!("Invalid tools/list payload: {e}")))
}

/// Invoke an MCP tool via `tools/call` and return bounded, UTF-8-safe output.
pub async fn call_tool(
    endpoint: &str,
    session_id: Option<&str>,
    auth: &McpAuth,
    name: &str,
    arguments: Value,
    allow_private_http: bool,
) -> Result<McpCallResult, McpError> {
    let params = json!({
        "name": name,
        "arguments": arguments,
    });
    let (result, _) = post_jsonrpc(
        endpoint,
        session_id,
        auth,
        "tools/call",
        params,
        allow_private_http,
    )
    .await?;
    let is_error = result
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let content = result
        .get("content")
        .cloned()
        .unwrap_or_else(|| result.clone());

    let raw_text = extract_tool_result_text(&content);
    let (text, truncated) = truncate_tool_output_utf8(&raw_text, MAX_TOOL_OUTPUT_BYTES);
    Ok(McpCallResult {
        content,
        text,
        is_error,
        truncated,
    })
}

/// Extract concatenated human/JSON text from an MCP `content` array (or
/// fallback to serialized JSON if structured).
fn extract_tool_result_text(content: &Value) -> String {
    if let Some(arr) = content.as_array() {
        let mut chunks = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                chunks.push(t.to_string());
            } else {
                chunks.push(item.to_string());
            }
        }
        if !chunks.is_empty() {
            return chunks.join("\n");
        }
    }
    if let Some(s) = content.as_str() {
        s.to_string()
    } else {
        content.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_jsonrpc_and_errors() {
        let ok_body = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[{"name":"events_search","description":"Search events","inputSchema":{"type":"object"}}]}}"#;
        let res = parse_jsonrpc_body(ok_body, Some("application/json"), 7).unwrap();
        let tools: Vec<McpToolSpec> =
            serde_json::from_value(res.get("tools").unwrap().clone()).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "events_search");

        let err_body = r#"{"jsonrpc":"2.0","id":8,"error":{"code":-32601,"message":"Method not found"}}"#;
        let err = parse_jsonrpc_body(err_body, Some("application/json"), 8).unwrap_err();
        assert_eq!(
            err,
            McpError::JsonRpc {
                code: -32601,
                message: "Method not found".to_string()
            }
        );
    }

    #[test]
    fn parses_sse_event_stream_jsonrpc_frames() {
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":1}}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"total\\\":156364}\"}],\"isError\":false}}\n\n"
        );
        let res = parse_jsonrpc_body(sse, Some("text/event-stream; charset=utf-8"), 42).unwrap();
        let text = extract_tool_result_text(res.get("content").unwrap());
        assert_eq!(text, r#"{"total":156364}"#);
    }

    #[test]
    fn truncation_preserves_utf8_boundaries_and_valid_json() {
        let emoji_heavy = "⚡".repeat(6000); // 18,000 bytes (3 bytes each)
        let (cut, was_truncated) = truncate_tool_output_utf8(&emoji_heavy, 100);
        assert!(was_truncated);
        assert!(cut.len() <= 100);
        assert_eq!(cut.len() % 3, 0);

        let wrapped = format_bounded_tool_result(&emoji_heavy, MAX_TOOL_OUTPUT_BYTES);
        assert!(wrapped.len() <= MAX_TOOL_OUTPUT_BYTES);
        let parsed: Value = serde_json::from_str(&wrapped).expect("wrapped output must be valid JSON");
        assert_eq!(parsed["truncated"], Value::Bool(true));
        assert_eq!(parsed["original_bytes"], json!(emoji_heavy.len()));
    }

    #[test]
    fn format_bounded_tool_result_respects_max_bytes_with_control_chars_and_tiny_limits() {
        // Control characters (`\x00`..`\x1f`) expand 6x (`\u0000`) when JSON-escaped.
        // Exceed MAX_TOOL_OUTPUT_BYTES (16 KiB) so even the largest cap exercises truncation.
        let control_heavy = "\x00\x01\x1f\"\\\n".repeat(3000);
        for max_bytes in [80usize, 128, 256, 512, 1024, MAX_TOOL_OUTPUT_BYTES] {
            let out = format_bounded_tool_result(&control_heavy, max_bytes);
            assert!(
                out.len() <= max_bytes,
                "control-char output len {} exceeded max_bytes {}",
                out.len(),
                max_bytes
            );
            let parsed: Value =
                serde_json::from_str(&out).expect("bounded control-char output must be valid JSON");
            assert_eq!(parsed["truncated"], Value::Bool(true));
            assert_eq!(parsed["original_bytes"], json!(control_heavy.len()));
        }

        // Mixed multibyte UTF-8 + control chars must never split a codepoint or exceed max_bytes.
        let mixed = "⚡\x00\x07\"日本語\"\t".repeat(300);
        for max_bytes in [70usize, 95, 140, 300] {
            let out = format_bounded_tool_result(&mixed, max_bytes);
            assert!(out.len() <= max_bytes);
            let parsed: Value =
                serde_json::from_str(&out).expect("bounded mixed output must be valid JSON");
            assert_eq!(parsed["truncated"], Value::Bool(true));
        }

        // Tiny max_bytes smaller than the full wrapper must still never exceed max_bytes.
        for tiny in [0usize, 1, 2, 10, 18, 32, 48] {
            let out = format_bounded_tool_result(&control_heavy, tiny);
            assert!(
                out.len() <= tiny,
                "tiny max_bytes={tiny}: got len {}",
                out.len()
            );
            if tiny >= 2 {
                serde_json::from_str::<Value>(&out)
                    .expect("tiny bounded output with max_bytes >= 2 must remain valid JSON");
            }
        }
    }

    #[test]
    fn endpoint_validation_enforces_https_and_ssrf_rules() {
        assert!(validate_mcp_endpoint("https://search.brainstorm.world/mcp/npub1test", false).is_ok());
        assert!(validate_mcp_endpoint("http://search.brainstorm.world/mcp", true).is_err());
        assert!(validate_mcp_endpoint("https://user:pass@example.com/mcp", true).is_err());
        assert!(validate_mcp_endpoint("https://example.com/mcp#frag", true).is_err());
        assert!(validate_mcp_endpoint("http://127.0.0.1:8787/mcp", false).is_err());
        assert!(validate_mcp_endpoint("http://127.0.0.1:8787/mcp", true).is_ok());
        assert!(validate_mcp_endpoint("http://[::1]:8787/mcp", true).is_ok());
        assert!(validate_mcp_endpoint("https://[::1]:8787/mcp", false).is_err());

        // Cloud IMDS, 0.0.0.0/8, IPv6-compatible/mapped/translated/NAT64/6to4/Teredo,
        // and metadata domains MUST be rejected even when `allow_private_http == true`.
        for blocked in [
            "http://169.254.169.254/latest/meta-data",
            "https://169.254.169.254/latest/meta-data",
            "http://0.1.2.3/mcp",
            "http://100.100.100.200/latest/meta-data",
            "http://[fd00:ec2::254]/latest/meta-data",
            "http://[::a9fe:a9fe]/latest/meta-data",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[64:ff9b::169.254.169.254]/latest/meta-data",
            "http://[64:ff9b:1::169.254.169.254]/latest/meta-data",
            "http://[::ffff:0:169.254.169.254]/latest/meta-data",
            "http://[2002:a9fe:a9fe::1]/latest/meta-data",
            "http://[2001:0000:4136:e378::1]/mcp",
            "http://[fe80::1]/mcp",
            "https://metadata/computeMetadata/v1",
            "https://metadata.google.internal/computeMetadata/v1",
            "https://instance-data.ec2.internal/latest",
            "https://metadata.azure.com/metadata/instance",
        ] {
            assert!(
                validate_mcp_endpoint_with_proxy(blocked, true, false).is_err(),
                "cloud metadata / link-local / transition IP must be blocked even with allow_private_http: {blocked}"
            );
        }

        // Unproxied .onion endpoints (both http and https) MUST be blocked to prevent DNS leaks.
        assert!(validate_mcp_endpoint_with_proxy("http://example123456.onion/mcp", true, false).is_err());
        assert!(validate_mcp_endpoint_with_proxy("https://example123456.onion/mcp", true, false).is_err());
        assert!(validate_mcp_endpoint_with_proxy("http://example123456.onion/mcp", false, true).is_ok());
        assert!(validate_mcp_endpoint_with_proxy("https://example123456.onion/mcp", false, true).is_ok());
    }

    #[test]
    fn mcp_auth_debug_redacts_bearer_token() {
        let auth = McpAuth::Bearer("super-secret-mcp-token".to_string());
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("super-secret"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn notification_payload_omits_id_and_accepts_200_202_204() {
        let initialized = build_notification_payload("notifications/initialized", None);
        assert_eq!(initialized["jsonrpc"], "2.0");
        assert_eq!(initialized["method"], "notifications/initialized");
        assert!(
            initialized.get("id").is_none(),
            "JSON-RPC 2.0 notifications MUST NOT contain an id field"
        );
        assert!(initialized.get("params").is_none());

        let with_params = build_notification_payload(
            "notifications/roots/list_changed",
            Some(json!({"reason": "updated"})),
        );
        assert!(with_params.get("id").is_none());
        assert_eq!(with_params["params"]["reason"], "updated");

        assert!(is_accepted_notification_status(reqwest::StatusCode::OK));
        assert!(is_accepted_notification_status(reqwest::StatusCode::ACCEPTED));
        assert!(is_accepted_notification_status(reqwest::StatusCode::NO_CONTENT));
        assert!(!is_accepted_notification_status(reqwest::StatusCode::BAD_REQUEST));
        assert!(!is_accepted_notification_status(reqwest::StatusCode::UNAUTHORIZED));
        assert!(!is_accepted_notification_status(reqwest::StatusCode::NOT_FOUND));
        assert!(!is_accepted_notification_status(reqwest::StatusCode::METHOD_NOT_ALLOWED));
        assert!(!is_accepted_notification_status(reqwest::StatusCode::INTERNAL_SERVER_ERROR));
    }
}
