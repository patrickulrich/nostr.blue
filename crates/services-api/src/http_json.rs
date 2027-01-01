//! JSON over HTTP, as the AI credit services talk to their APIs: a request
//! with bearer headers and a JSON body, and an answer read as JSON.
//!
//! An error never quotes the body: it says how long the body was. A body
//! may carry a key, and an error is logged and shown.

use nostrblue_platform::http::{is_onion_host, is_proxy_active, REQUEST_TIMEOUT};
#[cfg(not(target_arch = "wasm32"))]
use nostrblue_platform::http::{
    pinned_http_client, read_response_bytes_bounded, resolve_and_validate_public_host,
    send_with_timeout,
};
#[cfg(all(target_arch = "wasm32", not(feature = "web")))]
use nostrblue_platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use reqwest::{Method, StatusCode};
use serde_json::Value;

const MAX_JSON_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Validate an outbound JSON API URL against SSRF, scheme downgrade, embedded
/// credentials, control characters, and clearnet `.onion` DNS leaks.
///
/// Permits `http(s)://*.onion` strictly when `allow_onion` is `true` (active
/// native Tor/SOCKS5h proxy); all clearnet hosts require `https://` and must
/// satisfy `nostrblue_protocol::validation::is_public_host`.
pub(crate) fn validate_json_target_url(raw: &str, allow_onion: bool) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("Invalid API URL".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid API URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Embedded credentials in API URL are not allowed".to_string());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "API URL missing host".to_string())?;
    let onion = is_onion_host(host);
    if onion {
        if !allow_onion {
            return Err("Tor/SOCKS5 proxy is required for .onion API endpoints".to_string());
        }
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(format!("Unsupported API URL scheme '{}'", parsed.scheme()));
        }
        return Ok(parsed);
    }
    if parsed.scheme() != "https" {
        return Err(format!(
            "Unsupported API URL scheme '{}': HTTPS is required",
            parsed.scheme()
        ));
    }
    if !nostrblue_protocol::validation::is_public_host(&parsed) {
        return Err("Private or local API endpoints are not allowed".to_string());
    }
    Ok(parsed)
}

#[cfg(all(target_arch = "wasm32", feature = "web"))]
pub(crate) mod wasm_fetch {
    use reqwest::StatusCode;
    use serde::Deserialize;
    use wasm_bindgen::JsValue;

    pub(crate) struct WasmNoRedirectResponse {
        pub status: StatusCode,
        pub body_len: usize,
        pub text: String,
        pub content_type: Option<String>,
        pub mcp_session_id: Option<String>,
        pub x_reason: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawJsFetchResult {
        ok: bool,
        status: Option<u16>,
        body_len: Option<usize>,
        text: Option<String>,
        content_type: Option<String>,
        mcp_session_id: Option<String>,
        x_reason: Option<String>,
        error: Option<String>,
    }

    #[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
    export async function nb_fetch_no_redirect_json(method, url, headersJson, bodyStr, hasBody, timeoutMs, maxBytes) {
        const ctrl = new AbortController();
        const timer = setTimeout(() => ctrl.abort(), timeoutMs);
        try {
            const hdrs = new Headers();
            const pairs = JSON.parse(headersJson || "[]");
            for (const pair of pairs) {
                if (Array.isArray(pair) && pair.length === 2) {
                    hdrs.append(String(pair[0]), String(pair[1]));
                }
            }
            const init = {
                method,
                mode: "cors",
                credentials: "omit",
                redirect: "error",
                headers: hdrs,
                signal: ctrl.signal,
            };
            if (hasBody) {
                init.body = bodyStr;
            }
            const resp = await fetch(url, init);
            if (resp.type === "opaqueredirect" || (resp.status >= 300 && resp.status < 400)) {
                return JSON.stringify({ ok: false, error: "Blocked HTTP redirect to protect bearer headers" });
            }
            const cl = resp.headers.get("content-length");
            if (cl) {
                const n = Number(cl.trim());
                if (Number.isFinite(n) && n > maxBytes) {
                    return JSON.stringify({ ok: false, error: `Response exceeds maximum allowed size (${n} > ${maxBytes} bytes)` });
                }
            }
            const buf = await resp.arrayBuffer();
            if (buf.byteLength > maxBytes) {
                return JSON.stringify({ ok: false, error: `Response exceeds maximum allowed size (${buf.byteLength} > ${maxBytes} bytes)` });
            }
            const text = new TextDecoder("utf-8", { fatal: false }).decode(buf);
            return JSON.stringify({
                ok: true,
                status: resp.status,
                bodyLen: buf.byteLength,
                text,
                contentType: resp.headers.get("content-type"),
                mcpSessionId: resp.headers.get("mcp-session-id"),
                xReason: resp.headers.get("x-reason"),
            });
        } catch (e) {
            const name = e && e.name ? String(e.name) : "";
            const msg = name === "AbortError"
                ? "Request timeout"
                : (e && e.message ? String(e.message) : String(e));
            return JSON.stringify({ ok: false, error: msg });
        } finally {
            clearTimeout(timer);
        }
    }
    "#)]
    extern "C" {
        async fn nb_fetch_no_redirect_json(
            method: &str,
            url: &str,
            headers_json: &str,
            body_str: &str,
            has_body: bool,
            timeout_ms: u32,
            max_bytes: u32,
        ) -> JsValue;
    }

    /// Execute a browser `fetch()` with `redirect: "error"`, `AbortController`
    /// timeout, arbitrary request headers, and a hard response byte cap so
    /// bearer tokens (`Authorization`, `X-Cashu`, `x-credit-id`, `Mcp-Session-Id`)
    /// are never forwarded across 3xx redirects.
    pub(crate) async fn send_no_redirect_wasm(
        service: &str,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&str>,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<WasmNoRedirectResponse, String> {
        let headers_json = serde_json::to_string(headers)
            .map_err(|e| format!("Failed to serialize {service} headers: {e}"))?;
        let (body_str, has_body) = match body {
            Some(b) => (b, true),
            None => ("", false),
        };
        let raw = nb_fetch_no_redirect_json(
            method,
            url,
            &headers_json,
            body_str,
            has_body,
            timeout_ms,
            u32::try_from(max_bytes).unwrap_or(u32::MAX),
        )
        .await;
        let text_json = raw
            .as_string()
            .ok_or_else(|| format!("Failed to send {service} request: non-string fetch result"))?;
        let parsed: RawJsFetchResult = serde_json::from_str(&text_json)
            .map_err(|e| format!("Failed to decode {service} fetch result: {e}"))?;
        if !parsed.ok {
            return Err(format!(
                "Failed to send {service} request: {}",
                parsed.error.unwrap_or_else(|| "unknown error".to_string())
            ));
        }
        let status = parsed
            .status
            .and_then(|s| StatusCode::from_u16(s).ok())
            .ok_or_else(|| format!("Invalid HTTP status from {service}"))?;
        Ok(WasmNoRedirectResponse {
            status,
            body_len: parsed.body_len.unwrap_or(0),
            text: parsed.text.unwrap_or_default(),
            content_type: parsed.content_type,
            mcp_session_id: parsed.mcp_session_id,
            x_reason: parsed.x_reason,
        })
    }
}

/// An answer as it came: the status, the body as JSON (`Null` when it was
/// empty), and how long the body was.
#[derive(Debug)]
pub struct JsonResponse {
    pub status: StatusCode,
    pub value: Value,
    pub body_len: usize,
}

impl JsonResponse {
    /// The body, for a status that succeeded; for any other, the service's
    /// failure, with the body's length in place of its content.
    pub fn into_value(self, service: &str) -> Result<Value, String> {
        if !self.status.is_success() {
            return Err(format!(
                "{service} request failed ({}). {}",
                self.status,
                redacted_body(self.body_len)
            ));
        }
        Ok(self.value)
    }
}

/// Send `method` to `url` — with `headers`, and `body` as JSON when there
/// is one — for `service`, whose name is in the errors.
///
/// Enforces:
/// - Public-host & `.onion` proxy validation (never leaks clearnet `.onion` DNS).
/// - Native DNS-rebinding protection via `resolve_and_validate_public_host` +
///   `pinned_http_client` (with `Policy::none()` so bearer headers never follow redirects).
/// - WASM `fetch(..., { redirect: "error" })` so browsers never follow 3xx
///   redirects while carrying `Authorization`, `x-credit-id`, or `X-Cashu`.
pub async fn send(
    service: &str,
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<&Value>,
) -> Result<JsonResponse, String> {
    let parsed = validate_json_target_url(url, is_proxy_active())?;

    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    let (status, body_text, body_len) = {
        let mut req_headers = headers.to_vec();
        let body_json = match body {
            Some(v) => {
                if !req_headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    req_headers.push(("Content-Type".to_string(), "application/json".to_string()));
                }
                Some(
                    serde_json::to_string(v)
                        .map_err(|e| format!("Failed to serialize {service} request body: {e}"))?,
                )
            }
            None => None,
        };
        let resp = wasm_fetch::send_no_redirect_wasm(
            service,
            method.as_str(),
            parsed.as_str(),
            &req_headers,
            body_json.as_deref(),
            REQUEST_TIMEOUT.as_millis() as u32,
            MAX_JSON_RESPONSE_BYTES,
        )
        .await?;
        (resp.status, resp.text, resp.body_len)
    };

    #[cfg(not(target_arch = "wasm32"))]
    let (status, body_text, body_len) = {
        let host = parsed
            .host_str()
            .ok_or_else(|| "API URL missing host".to_string())?;
        let client = if is_onion_host(host) {
            pinned_http_client(host, &[], false, REQUEST_TIMEOUT)?
        } else {
            let port = parsed
                .port_or_known_default()
                .ok_or_else(|| "API URL missing port".to_string())?;
            let addrs = resolve_and_validate_public_host(
                host,
                port,
                nostrblue_protocol::validation::is_non_public_ip,
            )
            .await?;
            pinned_http_client(host, &addrs, false, REQUEST_TIMEOUT)?
        };
        let mut request = client.request(method, parsed.as_str());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").json(body);
        }
        let response = send_with_timeout(request, &format!("send {service} request")).await?;
        let status = response.status();
        let bytes = read_response_bytes_bounded(response, MAX_JSON_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to read {service} response: {e}"))?;
        let body_len = bytes.len();
        let body_text = String::from_utf8_lossy(&bytes).into_owned();
        (status, body_text, body_len)
    };

    #[cfg(all(target_arch = "wasm32", not(feature = "web")))]
    let (status, body_text, body_len) = {
        let _ = REQUEST_TIMEOUT;
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let mut request = client.request(method, parsed.as_str());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").json(body);
        }
        let response = send_with_timeout(request, &format!("send {service} request")).await?;
        let status = response.status();
        let bytes = read_response_bytes_bounded(response, MAX_JSON_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to read {service} response: {e}"))?;
        let body_len = bytes.len();
        let body_text = String::from_utf8_lossy(&bytes).into_owned();
        (status, body_text, body_len)
    };

    let value = if body_text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body_text).map_err(|e| {
            format!(
                "Failed to parse {service} response: {}. {}",
                e,
                redacted_body(body_len)
            )
        })?
    };
    Ok(JsonResponse {
        status,
        value,
        body_len,
    })
}

/// What an error says about a body it will not repeat.
pub fn redacted_body(body_len: usize) -> String {
    format!("Response body redacted ({body_len}) bytes.")
}

/// The first of `keys` under which `value` holds a string that is not
/// blank, trimmed.
pub fn string_field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)?
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

/// The first of `keys` under which `value` holds a number — or a string
/// that reads as one.
pub fn number_field(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let found = value.get(*key)?;
        found
            .as_f64()
            .or_else(|| found.as_str().and_then(|text| text.parse().ok()))
    })
}

/// `value` as it is shown to the reader.
pub fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An error says how long the body was, never what it said.
    #[test]
    fn a_redacted_body_shows_its_length_not_its_content() {
        let body = "{\"secret\":\"sk-live-123\"}";
        let summary = redacted_body(body.len());
        assert_eq!(summary, format!("Response body redacted ({}) bytes.", body.len()));
        assert!(!summary.contains("sk-live-123"));
    }

    /// The first key with a non-blank string wins, trimmed; a number may
    /// come as text.
    #[test]
    fn fields_are_read_from_the_first_key_that_holds_one() {
        let value = serde_json::json!({
            "credit_id": "  abc  ",
            "api_key": "   ",
            "usage_limit_usd": 12.5,
            "amount": "7",
            "paid": "soon",
        });
        assert_eq!(string_field(&value, &["missing", "credit_id"]).as_deref(), Some("abc"));
        assert_eq!(string_field(&value, &["api_key"]), None);
        assert_eq!(number_field(&value, &["usage_limit_usd"]), Some(12.5));
        assert_eq!(number_field(&value, &["amount"]), Some(7.0));
        assert_eq!(number_field(&value, &["paid"]), None);
        assert_eq!(number_field(&value, &["missing"]), None);
    }

    /// A status that is not a success is the service's failure, with the
    /// body's length.
    #[test]
    fn a_failed_status_is_the_services_failure() {
        let response = JsonResponse {
            status: StatusCode::PAYMENT_REQUIRED,
            value: Value::Null,
            body_len: 31,
        };
        let error = response.into_value("PPQ").unwrap_err();
        assert_eq!(error, "PPQ request failed (402 Payment Required). Response body redacted (31) bytes.");
        let ok = JsonResponse {
            status: StatusCode::OK,
            value: serde_json::json!({"id": "a"}),
            body_len: 9,
        };
        assert_eq!(ok.into_value("PPQ").unwrap(), serde_json::json!({"id": "a"}));
    }

    #[test]
    fn target_url_validation_blocks_ssrf_plaintext_and_unproxied_onion() {
        assert!(validate_json_target_url("https://api.ppq.ai/v1/balance", false).is_ok());
        assert!(validate_json_target_url("http://example123456.onion/v1/info", true).is_ok());
        assert!(validate_json_target_url("https://example123456.onion/v1/info", true).is_ok());

        for bad in [
            "",
            "http://api.ppq.ai/v1/balance",
            "https://169.254.169.254/latest/meta-data",
            "https://127.0.0.1:8080/v1",
            "https://[::1]/v1",
            "https://[fd00:ec2::254]/latest",
            "https://10.0.0.1/v1",
            "https://user:pass@api.ppq.ai/v1",
            "http://example123456.onion/v1/info",
            "https://example123456.onion/v1/info",
        ] {
            assert!(
                validate_json_target_url(bad, false).is_err(),
                "must reject unsafe or unproxied URL: {bad}"
            );
        }
    }
}
