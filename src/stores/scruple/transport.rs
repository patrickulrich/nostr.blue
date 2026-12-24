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
        let client = crate::platform::http::http_client()
            .map_err(|e| TransportError::Network(format!("HTTP client error: {e}")))?;
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut req = client.get(url);
        #[cfg(not(target_arch = "wasm32"))]
        if privacy_unpooled {
            req = req.header(reqwest::header::CONNECTION, "close");
        }
        #[cfg(target_arch = "wasm32")]
        let _ = privacy_unpooled;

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
        let client = crate::platform::http::http_client()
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
        #[cfg(target_arch = "wasm32")]
        let _ = privacy_unpooled;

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
