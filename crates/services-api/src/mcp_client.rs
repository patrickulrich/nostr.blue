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

use nostrblue_platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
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

fn is_forbidden_metadata_or_link_local(parsed: &url::Url) -> bool {
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_link_local() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_unspecified()
                || ip.is_unicast_link_local()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_link_local() || v4.is_unspecified())
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            lower == "metadata.google.internal"
                || lower.ends_with(".metadata.google.internal")
                || lower == "metadata.goog"
                || lower.ends_with(".metadata.goog")
                || lower == "instance-data"
        }
        None => true,
    }
}

/// Validate an MCP endpoint URL.
///
/// Public endpoints must use `https://` with no embedded credentials or
/// fragment. When `allow_private_http` is `true` (e.g. user-configured local
/// desktop MCP server), non-public hosts (`localhost`, RFC 1918, etc.) may use
/// plain `http://`. Link-local, unspecified, and cloud metadata endpoints are
/// always rejected.
pub fn validate_mcp_endpoint(raw: &str, allow_private_http: bool) -> Result<String, McpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(McpError::InvalidEndpoint("Endpoint URL is empty".to_string()));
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
/// returned string remains valid JSON when truncated.
pub fn format_bounded_tool_result(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    // Leave generous room for the JSON wrapper overhead (~96 bytes).
    let preview_budget = max_bytes.saturating_sub(256).max(64);
    let (preview, _) = truncate_tool_output_utf8(raw, preview_budget);
    json!({
        "truncated": true,
        "original_bytes": raw.len(),
        "preview": preview,
    })
    .to_string()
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

    if !status.is_success() {
        let body_snippet = read_response_bytes_bounded(resp, 4 * 1024)
            .await
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        let reason = x_reason.unwrap_or_else(|| {
            let trimmed = body_snippet.trim();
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

    let bytes = read_response_bytes_bounded(resp, MAX_MCP_RESPONSE_BYTES)
        .await
        .map_err(McpError::Network)?;
    let body = String::from_utf8(bytes)
        .map_err(|e| McpError::Parse(format!("Non-UTF-8 MCP response: {e}")))?;
    let result = parse_jsonrpc_body(&body, content_type.as_deref(), rpc_id)?;
    Ok((result, next_session_id))
}

/// Perform an MCP Streamable HTTP `initialize` handshake.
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
    fn endpoint_validation_enforces_https_and_ssrf_rules() {
        assert!(validate_mcp_endpoint("https://search.brainstorm.world/mcp/npub1test", false).is_ok());
        assert!(validate_mcp_endpoint("http://search.brainstorm.world/mcp", true).is_err());
        assert!(validate_mcp_endpoint("https://user:pass@example.com/mcp", true).is_err());
        assert!(validate_mcp_endpoint("https://example.com/mcp#frag", true).is_err());
        assert!(validate_mcp_endpoint("http://127.0.0.1:8787/mcp", false).is_err());
        assert!(validate_mcp_endpoint("http://127.0.0.1:8787/mcp", true).is_ok());
    }

    #[test]
    fn mcp_auth_debug_redacts_bearer_token() {
        let auth = McpAuth::Bearer("super-secret-mcp-token".to_string());
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("super-secret"));
        assert!(dbg.contains("[REDACTED]"));
    }
}
