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
    fn map_reqwest_error(url: &str, err: reqwest::Error) -> TransportError {
        let msg = err.to_string();
        #[cfg(target_arch = "wasm32")]
        {
            // Browser `fetch()` surfaces missing CORS headers as an opaque network
            // TypeError (`error sending request` / `Failed to fetch`) with no HTTP status.
            let lower = msg.to_ascii_lowercase();
            if err.status().is_none()
                && (lower.contains("failed to fetch")
                    || lower.contains("error sending request")
                    || lower.contains("networkerror")
                    || lower.contains("cors"))
            {
                return TransportError::CorsBlocked {
                    url: url.to_string(),
                    detail: format!(
                        "{msg} (the federation gateway may not allow browser CORS requests — configure a CORS proxy URL in Federation Settings or use the Desktop/Android app)"
                    ),
                };
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if err.is_timeout() {
            return TransportError::Timeout(format!("{url}: {msg}"));
        }
        TransportError::Network(format!("{url}: {msg}"))
    }

    async fn send_get(&self, url: &str, privacy_unpooled: bool) -> Result<HttpResponse, TransportError> {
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

        let resp = req
            .send()
            .await
            .map_err(|e| Self::map_reqwest_error(url, e))?;
        let status = resp.status().as_u16();
        let body = resp
            .bytes()
            .await
            .map_err(|e| Self::map_reqwest_error(url, e))?
            .to_vec();
        Ok(HttpResponse { status, body })
    }

    async fn send_post_json(
        &self,
        url: &str,
        body_json: &str,
        privacy_unpooled: bool,
    ) -> Result<HttpResponse, TransportError> {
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

        let resp = req
            .send()
            .await
            .map_err(|e| Self::map_reqwest_error(url, e))?;
        let status = resp.status().as_u16();
        let body = resp
            .bytes()
            .await
            .map_err(|e| Self::map_reqwest_error(url, e))?
            .to_vec();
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
