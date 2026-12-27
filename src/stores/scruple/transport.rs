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

    fn parse_retry_after_ms(header_val: Option<&str>) -> u64 {
        const MAX_RETRY_AFTER_MS: u64 = 10_000;
        const DEFAULT_RETRY_AFTER_MS: u64 = 1_000;
        let Some(raw) = header_val.map(str::trim).filter(|s| !s.is_empty()) else {
            return DEFAULT_RETRY_AFTER_MS;
        };
        raw.parse::<u64>()
            .ok()
            .map(|secs| secs.saturating_mul(1_000).clamp(250, MAX_RETRY_AFTER_MS))
            .unwrap_or(DEFAULT_RETRY_AFTER_MS)
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn resolve_native_client(
        url: &str,
        privacy_unpooled: bool,
    ) -> Result<reqwest::Client, TransportError> {
        use crate::platform::http::{
            http_client, is_full_proxy_active, is_proxy_active, pinned_http_client,
            privacy_http_client, resolve_and_validate_public_host, SCRUPLE_REQUEST_TIMEOUT,
        };
        let parsed = reqwest::Url::parse(url)
            .map_err(|e| TransportError::Network(format!("Invalid request URL: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| TransportError::Network("Request URL missing host".into()))?;
        let port = parsed.port_or_known_default().unwrap_or(443);

        // Only skip local DNS SSRF validation when THIS target host is actually proxied
        // (full SOCKS5h proxy, or `.onion` host under `onion://` proxy).
        if is_full_proxy_active() || (host.ends_with(".onion") && is_proxy_active()) {
            return if privacy_unpooled {
                privacy_http_client()
            } else {
                http_client()
            }
            .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")));
        }

        // Permit explicit local dev/test loopback URLs (already gated by URL policy upstream);
        // pin all non-loopback hosts to validated public IPs to eliminate DNS-rebinding TOCTOU.
        let is_loopback_host = host.eq_ignore_ascii_case("localhost")
            || host == "127.0.0.1"
            || host == "::1"
            || host == "[::1]";
        if is_loopback_host {
            return pinned_http_client(host, &[], privacy_unpooled, SCRUPLE_REQUEST_TIMEOUT)
                .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")));
        }
        let addrs = resolve_and_validate_public_host(
            host,
            port,
            nostrblue_scruple::ecash::is_non_public_ip,
        )
        .await
        .map_err(TransportError::Network)?;
        pinned_http_client(host, &addrs, privacy_unpooled, SCRUPLE_REQUEST_TIMEOUT)
            .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")))
    }

    async fn send_get(&self, url: &str, privacy_unpooled: bool) -> Result<HttpResponse, TransportError> {
        const MAX_SCRUPLE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
        for attempt in 0..2u8 {
            #[cfg(target_arch = "wasm32")]
            {
                let _ = privacy_unpooled;
                let (status, retry_after, body) = crate::platform::http::send_no_redirect_wasm(
                    "GET",
                    url,
                    None,
                    crate::platform::http::SCRUPLE_REQUEST_TIMEOUT,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                if status == 429 && attempt == 0 {
                    crate::platform::timer::sleep_ms(Self::parse_retry_after_ms(
                        retry_after.as_deref(),
                    ) as u32)
                    .await;
                    continue;
                }
                return Ok(HttpResponse { status, body });
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let client = Self::resolve_native_client(url, privacy_unpooled).await?;
                let mut req = client.get(url);
                if privacy_unpooled {
                    req = req.header(reqwest::header::CONNECTION, "close");
                }
                let resp = crate::platform::http::send_with_custom_timeout(
                    req,
                    crate::platform::http::SCRUPLE_REQUEST_TIMEOUT,
                    "Scruple HTTP GET",
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                let status = resp.status().as_u16();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                if status == 429 && attempt == 0 {
                    crate::platform::timer::sleep_ms(Self::parse_retry_after_ms(
                        retry_after.as_deref(),
                    ) as u32)
                    .await;
                    continue;
                }
                let body = crate::platform::http::read_response_bytes_bounded(
                    resp,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                return Ok(HttpResponse { status, body });
            }
        }
        Err(TransportError::Network(format!(
            "{url}: rate limited (HTTP 429)"
        )))
    }

    async fn send_post_json(
        &self,
        url: &str,
        body_json: &str,
        privacy_unpooled: bool,
    ) -> Result<HttpResponse, TransportError> {
        const MAX_SCRUPLE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
        for attempt in 0..2u8 {
            #[cfg(target_arch = "wasm32")]
            {
                let _ = privacy_unpooled;
                let (status, retry_after, body) = crate::platform::http::send_no_redirect_wasm(
                    "POST",
                    url,
                    Some(body_json),
                    crate::platform::http::SCRUPLE_REQUEST_TIMEOUT,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                if status == 429 && attempt == 0 {
                    crate::platform::timer::sleep_ms(Self::parse_retry_after_ms(
                        retry_after.as_deref(),
                    ) as u32)
                    .await;
                    continue;
                }
                return Ok(HttpResponse { status, body });
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let client = Self::resolve_native_client(url, privacy_unpooled).await?;
                let mut req = client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body_json.to_string());
                if privacy_unpooled {
                    req = req.header(reqwest::header::CONNECTION, "close");
                }
                let resp = crate::platform::http::send_with_custom_timeout(
                    req,
                    crate::platform::http::SCRUPLE_REQUEST_TIMEOUT,
                    "Scruple HTTP POST",
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                let status = resp.status().as_u16();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                if status == 429 && attempt == 0 {
                    crate::platform::timer::sleep_ms(Self::parse_retry_after_ms(
                        retry_after.as_deref(),
                    ) as u32)
                    .await;
                    continue;
                }
                let body = crate::platform::http::read_response_bytes_bounded(
                    resp,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                return Ok(HttpResponse { status, body });
            }
        }
        Err(TransportError::Network(format!(
            "{url}: rate limited (HTTP 429)"
        )))
    }
}

/// On native builds without a SOCKS5/Tor proxy, resolve DNS under strict concurrency/timeout
/// guards before joining an untrusted gateway URL and reject any hostname that resolves to a
/// private/loopback/link-local/NAT64/6to4/Teredo IP. When a Tor/SOCKS5 proxy is active, DNS
/// resolution happens remotely on the proxy so we skip local clearnet DNS lookup.
pub async fn verify_untrusted_gateway_dns(url: &str) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = url;
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid gateway URL: {e}"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "Gateway URL missing host".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        if crate::platform::http::is_full_proxy_active()
            || (host.ends_with(".onion") && crate::platform::http::is_proxy_active())
        {
            return Ok(());
        }
        let _ = crate::platform::http::resolve_and_validate_public_host(
            host,
            port,
            nostrblue_scruple::ecash::is_non_public_ip,
        )
        .await?;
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
