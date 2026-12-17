//! JSON over HTTP, as the AI credit services talk to their APIs: a request
//! with bearer headers and a JSON body, and an answer read as JSON.
//!
//! An error never quotes the body: it says how long the body was. A body
//! may carry a key, and an error is logged and shown.

use nostrblue_platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use reqwest::{Method, StatusCode};
use serde_json::Value;

const MAX_JSON_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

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
pub async fn send(
    service: &str,
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<&Value>,
) -> Result<JsonResponse, String> {
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let mut request = client.request(method, url);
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
    let body = String::from_utf8_lossy(&bytes);
    let body_len = bytes.len();
    let value = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body).map_err(|e| {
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

/// [`send`], for an answer that succeeded: its body.
pub async fn send_ok(
    service: &str,
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<&Value>,
) -> Result<Value, String> {
    send(service, method, url, headers, body)
        .await?
        .into_value(service)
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
}
