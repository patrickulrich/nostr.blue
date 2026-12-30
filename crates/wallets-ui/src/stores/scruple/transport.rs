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
}
