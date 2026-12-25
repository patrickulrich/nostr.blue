//! Platform HTTP transport and wall-clock adapters for `nostrblue-scruple`.
//!
//! Routes every HTTP call through `crate::platform::http::http_client()` so native
//! SOCKS5/Tor proxy settings and platform TLS roots are honored automatically, while
//! detecting opaque browser CORS blocks on Web WASM and surfacing `TransportError::CorsBlocked`.

use async_trait::async_trait;
use nostrblue_scruple::{HttpResponse, ScrupleClock, ScrupleTransport, TransportError};

/// `nostrblue-scruple` wall-clock adapter backed by `platform::timestamp::now_secs()`.
#[derive(Debug, Clone, Default)]
pub struct PlatformScrupleClock;

impl ScrupleClock for PlatformScrupleClock {
    fn now_secs(&self) -> u64 {
        crate::platform::timestamp::now_secs()
    }
}

/// `nostrblue-scruple` HTTP transport backed by `platform::http::http_client()`.
#[derive(Debug, Clone, Default)]
pub struct PlatformScrupleTransport;

impl PlatformScrupleTransport {
    fn map_transport_error(url: &str, msg: String) -> TransportError {
        #[cfg(target_arch = "wasm32")]
        {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("failed to fetch")
                || lower.contains("error sending request")
                || lower.contains("networkerror")
                || lower.contains("cors")
            {
                return TransportError::CorsBlocked {
                    url: url.to_string(),
                    detail: format!(
                        "{msg} (the federation gateway may not allow browser CORS requests — configure a CORS proxy URL in Federation Settings or use the Desktop/Android app)"
                    ),
                };
            }
        }
        if msg == "Request timeout" || msg.to_ascii_lowercase().contains("timeout") {
            return TransportError::Timeout(format!("{url}: {msg}"));
        }
        TransportError::Network(format!("{url}: {msg}"))
    }

    async fn send_get(&self, url: &str, privacy_unpooled: bool) -> Result<HttpResponse, TransportError> {
        const MAX_SCRUPLE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
        let client = if privacy_unpooled {
            crate::platform::http::privacy_http_client()
        } else {
            crate::platform::http::http_client()
        }
        .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")))?;
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut req = client.get(url);
        #[cfg(not(target_arch = "wasm32"))]
        if privacy_unpooled {
            req = req.header(reqwest::header::CONNECTION, "close");
        }

        let resp = crate::platform::http::send_with_timeout(req, "Scruple HTTP GET")
            .await
            .map_err(|e| Self::map_transport_error(url, e))?;
        let status = resp.status().as_u16();
        let body = crate::platform::http::read_response_bytes_bounded(resp, MAX_SCRUPLE_HTTP_BODY_BYTES)
            .await
            .map_err(|e| Self::map_transport_error(url, e))?;
        Ok(HttpResponse { status, body })
    }

    async fn send_post_json(
        &self,
        url: &str,
        body_json: &str,
        privacy_unpooled: bool,
    ) -> Result<HttpResponse, TransportError> {
        const MAX_SCRUPLE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
        let client = if privacy_unpooled {
            crate::platform::http::privacy_http_client()
        } else {
            crate::platform::http::http_client()
        }
        .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")))?;
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut req = client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_json.to_string());
        #[cfg(not(target_arch = "wasm32"))]
        if privacy_unpooled {
            req = req.header(reqwest::header::CONNECTION, "close");
        }

        let resp = crate::platform::http::send_with_timeout(req, "Scruple HTTP POST")
            .await
            .map_err(|e| Self::map_transport_error(url, e))?;
        let status = resp.status().as_u16();
        let body = crate::platform::http::read_response_bytes_bounded(resp, MAX_SCRUPLE_HTTP_BODY_BYTES)
            .await
            .map_err(|e| Self::map_transport_error(url, e))?;
        Ok(HttpResponse { status, body })
    }
}

/// On native builds without a SOCKS5/Tor proxy, resolve DNS before joining an untrusted
/// gateway URL and reject any hostname that resolves to a private/loopback/link-local IP.
/// When a Tor/SOCKS5 proxy is active, DNS resolution happens remotely on the proxy so we
/// skip local clearnet DNS lookup to avoid DNS leaks.
pub async fn verify_untrusted_gateway_dns(url: &str) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = url;
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::platform::http::is_proxy_active() {
            return Ok(());
        }
        let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid gateway URL: {e}"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "Gateway URL missing host".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("Failed to resolve gateway host '{host}': {e}"))?;
        let mut saw_any = false;
        for sock in addrs {
            saw_any = true;
            if nostrblue_scruple::ecash::is_non_public_ip(sock.ip()) {
                return Err(format!(
                    "Gateway host '{host}' resolved to non-public IP {} (blocked by SSRF protection)",
                    sock.ip()
                ));
            }
        }
        if !saw_any {
            return Err(format!("Gateway host '{host}' resolved to no addresses"));
        }
        Ok(())
    }
}

#[async_trait(?Send)]
impl ScrupleTransport for PlatformScrupleTransport {
    async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
        self.send_get(url, false).await
    }

    async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
        self.send_post_json(url, body_json, false).await
    }

    async fn privacy_get(&self, url: &str) -> Result<HttpResponse, TransportError> {
        self.send_get(url, true).await
    }

    async fn privacy_post_json(
        &self,
        url: &str,
        body_json: &str,
    ) -> Result<HttpResponse, TransportError> {
        self.send_post_json(url, body_json, true).await
    }
}
