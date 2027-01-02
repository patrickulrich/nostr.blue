//! Platform HTTP transport, DNS SSRF validator, and wall-clock adapters for Scruple (`XSL`).
//!
//! - On native (`feature = "scruple_native"`): routes every HTTP call through
//!   `crate::platform::http` with SOCKS5/Tor proxy support and DNS-pinned SSRF checks.
//! - On Web WASM (`target_arch = "wasm32"`): HTTP transport runs inside `/scruple-worker.js`;
//!   this module exposes `verify_untrusted_gateway_dns` cleanly across all targets.

#[cfg(not(target_arch = "wasm32"))]
fn strip_host_brackets_and_dot(host: &str) -> &str {
    let trimmed = host.trim_end_matches('.');
    trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_loopback_host(host: &str) -> bool {
    let clean = strip_host_brackets_and_dot(host);
    clean.eq_ignore_ascii_case("localhost")
        || clean.to_ascii_lowercase().ends_with(".localhost")
        || clean
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
        || clean.parse::<std::net::Ipv6Addr>().is_ok_and(|ip| {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        })
}

/// Evaluate loopback & non-public IP literal SSRF policy BEFORE consulting proxy state.
///
/// Returns:
/// - `Ok(true)` if `host` is loopback and `allow_loopback == true` (caller routes directly via
///   unproxied local client for self-hosted `scruple-electrum`),
/// - `Ok(false)` if `host` is neither loopback nor a non-public IP literal,
/// - `Err(msg)` if `host` is a disallowed loopback host or any non-public IP literal.
#[cfg(not(target_arch = "wasm32"))]
fn check_host_policy(host: &str, allow_loopback: bool) -> Result<bool, String> {
    if is_loopback_host(host) {
        if !allow_loopback {
            return Err(format!(
                "Refusing loopback request to '{host}' on eCash transport (SSRF protection)"
            ));
        }
        return Ok(true);
    }
    let clean = strip_host_brackets_and_dot(host);
    if let Ok(ip) = clean.parse::<std::net::IpAddr>()
        && nostrblue_protocol::scruple_types::is_non_public_ip(ip)
    {
        return Err(format!(
            "Refusing non-public IP request to '{host}' (SSRF protection)"
        ));
    }
    Ok(false)
}

/// On native builds without a SOCKS5/Tor proxy, resolve DNS under strict concurrency/timeout
/// guards before joining an untrusted gateway URL and reject any hostname that resolves to a
/// private/loopback/link-local/NAT64/6to4/Teredo IP. When a Tor/SOCKS5 proxy is active, DNS
/// resolution happens remotely on the proxy so we skip local clearnet DNS lookup — after
/// unconditionally rejecting loopback and non-public IP literals upfront.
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
        let _ = check_host_policy(host, false)?;
        let clean_host = strip_host_brackets_and_dot(host);
        if crate::platform::http::is_full_proxy_active()
            || (clean_host.to_ascii_lowercase().ends_with(".onion")
                && crate::platform::http::is_proxy_active())
        {
            return Ok(());
        }
        let _ = crate::platform::http::resolve_and_validate_public_host(
            host,
            port,
            nostrblue_protocol::scruple_types::is_non_public_ip,
        )
        .await?;
        Ok(())
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
const MAX_AUTO_RETRY_AFTER_SECS: u64 = 10;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
const DEFAULT_RETRY_AFTER_SECS: u64 = 1;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
const MAX_REPORTED_RETRY_AFTER_SECS: u64 = 3_600;

/// Parse an HTTP `Retry-After` integer seconds header value (clamped to `[1, 3600]`).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
fn parse_retry_after_secs(header_val: Option<&str>) -> Option<u64> {
    let raw = header_val.map(str::trim).filter(|s| !s.is_empty())?;
    raw.parse::<u64>()
        .ok()
        .map(|secs| secs.clamp(1, MAX_REPORTED_RETRY_AFTER_SECS))
}

/// Decide whether an HTTP 429 should be auto-retried once (`<= 10s` token bucket backoff)
/// or returned immediately (`> 10s`, e.g. Mint Round-4 60s per-address unpaid quote cap).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
fn retry_after_auto_retry_delay_ms(retry_secs: Option<u64>) -> Option<u32> {
    let effective = retry_secs.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
    if effective <= MAX_AUTO_RETRY_AFTER_SECS {
        Some(effective.saturating_mul(1_000).clamp(250, 10_000) as u32)
    } else {
        None
    }
}

/// Preserve server-advertised `Retry-After` duration in HTTP 429 response bodies so
/// callers and UI banners display the exact wait window without changing `HttpResponse`.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "scruple_native", test)))]
fn annotate_rate_limit_body(body: Vec<u8>, retry_after_secs: Option<u64>) -> Vec<u8> {
    let Some(secs) = retry_after_secs else {
        return body;
    };
    if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&body)
        && let Some(obj) = val.as_object_mut()
        && let Some(detail) = obj.get("detail").and_then(|v| v.as_str())
    {
        let lower = detail.to_ascii_lowercase();
        if !lower.contains("retry after") && !lower.contains("retry_after") {
            obj.insert(
                "detail".to_string(),
                serde_json::Value::String(format!("{detail}; retry after {secs}s")),
            );
            if let Ok(bytes) = serde_json::to_vec(&val) {
                return bytes;
            }
        }
        return body;
    }
    let raw_text = String::from_utf8_lossy(&body).trim().to_string();
    let detail = if raw_text.is_empty() {
        format!("rate limited (HTTP 429); retry after {secs}s")
    } else if raw_text.to_ascii_lowercase().contains("retry after") {
        raw_text
    } else {
        format!("{raw_text}; retry after {secs}s")
    };
    serde_json::to_vec(&serde_json::json!({ "detail": detail })).unwrap_or(body)
}

#[cfg(feature = "scruple_native")]
pub use native_transport::{PlatformScrupleClock, PlatformScrupleTransport};

#[cfg(feature = "scruple_native")]
mod native_transport {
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

    /// `nostrblue-scruple` native HTTP transport backed by `platform::http`.
    ///
    /// Defaults to `allow_loopback: false` (eCash/observer traffic). Use [`Self::electrum`]
    /// strictly for user-configured local `scruple-electrum` L1 endpoints.
    #[derive(Debug, Clone, Default)]
    pub struct PlatformScrupleTransport {
        allow_loopback: bool,
    }

    impl PlatformScrupleTransport {
        /// Transport for untrusted eCash gateways and Mode-2 observers (blocks loopback SSRF,
        /// including under Tor `.no_proxy`).
        pub const fn ecash() -> Self {
            Self {
                allow_loopback: false,
            }
        }

        /// Transport for user-configured L1 `scruple-electrum` endpoints (permits self-hosted
        /// local `localhost` / `127.0.0.1` / `[::1]` nodes).
        pub const fn electrum() -> Self {
            Self {
                allow_loopback: true,
            }
        }

        fn map_transport_error(url: &str, msg: String) -> TransportError {
            if msg == "Request timeout" || msg.to_ascii_lowercase().contains("timeout") {
                return TransportError::Timeout(format!("{url}: {msg}"));
            }
            TransportError::Network(format!("{url}: {msg}"))
        }

        async fn resolve_native_client(
            &self,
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

            // Evaluate loopback & non-public IP literal checks BEFORE `is_full_proxy_active()`
            // so an active Tor/SOCKS5 proxy's `.no_proxy("localhost,.localhost,127.0.0.1,::1")`
            // cannot bypass SSRF protection for eCash/observer traffic, while self-hosted local
            // Electrum remains directly reachable.
            let is_allowed_loopback =
                super::check_host_policy(host, self.allow_loopback).map_err(TransportError::Network)?;
            if is_allowed_loopback {
                return pinned_http_client(host, &[], privacy_unpooled, SCRUPLE_REQUEST_TIMEOUT)
                    .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")));
            }

            let clean_host = super::strip_host_brackets_and_dot(host);
            if is_full_proxy_active()
                || (clean_host.to_ascii_lowercase().ends_with(".onion") && is_proxy_active())
            {
                return if privacy_unpooled {
                    privacy_http_client()
                } else {
                    http_client()
                }
                .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")));
            }

            let addrs = resolve_and_validate_public_host(
                host,
                port,
                nostrblue_protocol::scruple_types::is_non_public_ip,
            )
            .await
            .map_err(TransportError::Network)?;
            pinned_http_client(host, &addrs, privacy_unpooled, SCRUPLE_REQUEST_TIMEOUT)
                .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")))
        }

        async fn send_get(
            &self,
            url: &str,
            privacy_unpooled: bool,
        ) -> Result<HttpResponse, TransportError> {
            const MAX_SCRUPLE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
            for attempt in 0..2u8 {
                let client = self.resolve_native_client(url, privacy_unpooled).await?;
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
                if status == 429 {
                    let retry_secs = super::parse_retry_after_secs(retry_after.as_deref());
                    if attempt == 0
                        && let Some(delay_ms) = super::retry_after_auto_retry_delay_ms(retry_secs)
                    {
                        crate::platform::timer::sleep_ms(delay_ms).await;
                        continue;
                    }
                    let body = crate::platform::http::read_response_bytes_bounded(
                        resp,
                        MAX_SCRUPLE_HTTP_BODY_BYTES,
                    )
                    .await
                    .map_err(|e| Self::map_transport_error(url, e))?;
                    return Ok(HttpResponse {
                        status,
                        body: super::annotate_rate_limit_body(body, retry_secs),
                    });
                }
                let body = crate::platform::http::read_response_bytes_bounded(
                    resp,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                return Ok(HttpResponse { status, body });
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
                let client = self.resolve_native_client(url, privacy_unpooled).await?;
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
                if status == 429 {
                    let retry_secs = super::parse_retry_after_secs(retry_after.as_deref());
                    if attempt == 0
                        && let Some(delay_ms) = super::retry_after_auto_retry_delay_ms(retry_secs)
                    {
                        crate::platform::timer::sleep_ms(delay_ms).await;
                        continue;
                    }
                    let body = crate::platform::http::read_response_bytes_bounded(
                        resp,
                        MAX_SCRUPLE_HTTP_BODY_BYTES,
                    )
                    .await
                    .map_err(|e| Self::map_transport_error(url, e))?;
                    return Ok(HttpResponse {
                        status,
                        body: super::annotate_rate_limit_body(body, retry_secs),
                    });
                }
                let body = crate::platform::http::read_response_bytes_bounded(
                    resp,
                    MAX_SCRUPLE_HTTP_BODY_BYTES,
                )
                .await
                .map_err(|e| Self::map_transport_error(url, e))?;
                return Ok(HttpResponse { status, body });
            }
            Err(TransportError::Network(format!(
                "{url}: rate limited (HTTP 429)"
            )))
        }
    }

    #[async_trait(?Send)]
    impl ScrupleTransport for PlatformScrupleTransport {
        async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
            self.send_get(url, false).await
        }

        async fn post_json(
            &self,
            url: &str,
            body_json: &str,
        ) -> Result<HttpResponse, TransportError> {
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

        async fn verify_untrusted_gateway_dns(&self, url: &str) -> Result<(), String> {
            super::verify_untrusted_gateway_dns(url).await
        }

        async fn sleep_ms(&self, ms: u64) {
            crate::platform::timer::sleep_ms(ms.min(u32::MAX as u64) as u32).await;
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn host_policy_blocks_ecash_loopback_and_allows_electrum_loopback() {
        for raw in [
            "https://localhost:8080/v1/info",
            "https://sub.localhost/v1/info",
            "https://127.0.0.1/v1/info",
            "https://127.1/v1/info",
            "https://0177.0.0.1/v1/info",
            "https://0x7f.0.0.1/v1/info",
            "https://[::1]/v1/info",
            "https://[::ffff:127.0.0.1]/v1/info",
        ] {
            let parsed = reqwest::Url::parse(raw).unwrap();
            let host = parsed.host_str().unwrap();
            assert!(
                check_host_policy(host, false).is_err(),
                "eCash transport must reject loopback URL {raw} (host={host})"
            );
            assert!(
                check_host_policy(host, true).unwrap(),
                "Electrum transport must allow local loopback URL {raw} (host={host})"
            );
        }

        // Non-public non-loopback IPs (RFC1918, metadata, RFC 2765 ::ffff:0:0:0/96) are rejected on BOTH.
        for raw in [
            "https://10.0.0.1/v1/info",
            "https://169.254.169.254/latest/meta-data",
            "https://[::ffff:0:127.0.0.1]/v1/info",
            "https://[::ffff:0:7f00:1]/v1/info",
        ] {
            let parsed = reqwest::Url::parse(raw).unwrap();
            let host = parsed.host_str().unwrap();
            assert!(check_host_policy(host, false).is_err());
            assert!(check_host_policy(host, true).is_err());
        }

        // Public hostnames pass through to proxy/DNS validation (`Ok(false)`).
        let pub_url = reqwest::Url::parse("https://scruple.grownostr.org/v1/info").unwrap();
        assert!(!check_host_policy(pub_url.host_str().unwrap(), false).unwrap());
        assert!(!check_host_policy(pub_url.host_str().unwrap(), true).unwrap());
    }

    #[test]
    fn mint_round4_retry_after_policy_distinguishes_short_bucket_from_60s_cap() {
        assert_eq!(parse_retry_after_secs(None), None);
        assert_eq!(parse_retry_after_secs(Some("")), None);
        assert_eq!(parse_retry_after_secs(Some("0")), Some(1));
        assert_eq!(parse_retry_after_secs(Some("5")), Some(5));
        assert_eq!(parse_retry_after_secs(Some("60")), Some(60));
        assert_eq!(parse_retry_after_secs(Some("99999")), Some(3_600));

        // <= 10s token-bucket backoff retries once; 60s per-address unpaid melt cap fast-fails.
        assert_eq!(retry_after_auto_retry_delay_ms(None), Some(1_000));
        assert_eq!(retry_after_auto_retry_delay_ms(Some(4)), Some(4_000));
        assert_eq!(retry_after_auto_retry_delay_ms(Some(10)), Some(10_000));
        assert_eq!(retry_after_auto_retry_delay_ms(Some(60)), None);

        let body = br#"{"detail":"active unpaid melt quote limit reached (per-address cap reached)"}"#.to_vec();
        let annotated = annotate_rate_limit_body(body, Some(60));
        let parsed: serde_json::Value = serde_json::from_slice(&annotated).unwrap();
        assert_eq!(
            parsed["detail"].as_str().unwrap(),
            "active unpaid melt quote limit reached (per-address cap reached); retry after 60s"
        );
    }
}
