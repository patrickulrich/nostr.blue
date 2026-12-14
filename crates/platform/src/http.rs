//! Shared HTTP client with connection pooling and timeout.
//!
//! Consolidates the identical `http_client()` function previously duplicated
//! across 10 service modules. Provides a 15-second timeout on native platforms
//! (in the client) and on wasm (per request, in [`get_with_timeout`]: the
//! client there has no timeout of its own).

/// How long a request is given before it is given up on.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Returns a shared, lazily-initialized default HTTP client (no proxy override).
///
/// On native platforms, [`REQUEST_TIMEOUT`] is configured on the client. On
/// WASM the client has no timeout of its own: [`get_with_timeout`] applies it
/// to each request.
pub fn http_client() -> Result<&'static reqwest::Client, &'static reqwest::Error> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, reqwest::Error>> =
        std::sync::OnceLock::new();
    match CLIENT.get_or_init(|| {
        let builder = reqwest::Client::builder();
        #[cfg(not(target_arch = "wasm32"))]
        let builder = builder
            .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        builder.build()
    }) {
        Ok(client) => Ok(client),
        Err(e) => Err(e),
    }
}

#[cfg(not(target_arch = "wasm32"))]
static PROXY_CLIENT: std::sync::LazyLock<std::sync::RwLock<Option<reqwest::Client>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(None));

/// Configure (or clear) the native SOCKS5/HTTP proxy used by [`http_client_cloned`]
/// and [`get_with_timeout`].
///
/// Supports `socks5h://host:port`, `socks5://host:port`, `http://host:port`,
/// bare `host:port` (treated as `socks5h://host:port`), and `onion://host:port`
/// (routes `.onion` HTTP requests through SOCKS5h while leaving clearnet direct).
/// No-op on WASM (browsers own their network proxy).
pub fn set_http_proxy(proxy_url: Option<&str>) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = proxy_url;
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let raw = proxy_url.map(str::trim).filter(|s| !s.is_empty());
        let next_client = match raw {
            None => None,
            Some(spec) => {
                let (onion_only, normalized) = if let Some(rest) = spec.strip_prefix("onion://") {
                    (true, format!("socks5h://{rest}"))
                } else if spec.contains("://") {
                    (false, spec.to_string())
                } else {
                    (false, format!("socks5h://{spec}"))
                };
                let proxy = if onion_only {
                    let proxy_target = normalized.clone();
                    reqwest::Proxy::custom(move |url| {
                        if url.host_str().is_some_and(|h| h.ends_with(".onion")) {
                            Some(proxy_target.clone())
                        } else {
                            None
                        }
                    })
                } else {
                    reqwest::Proxy::all(&normalized)
                        .map_err(|e| format!("Invalid proxy URL '{spec}': {e}"))?
                };
                let built = reqwest::Client::builder()
                    .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                    .timeout(REQUEST_TIMEOUT)
                    .redirect(reqwest::redirect::Policy::none())
                    .proxy(proxy)
                    .build()
                    .map_err(|e| format!("Failed to build proxied HTTP client: {e}"))?;
                Some(built)
            }
        };
        *PROXY_CLIENT.write().unwrap_or_else(|e| e.into_inner()) = next_client;
        Ok(())
    }
}

/// Return a cloned [`reqwest::Client`] honoring the active native proxy (when
/// configured), falling back to the shared default [`http_client`].
pub fn http_client_cloned() -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(proxied) = PROXY_CLIENT
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Ok(proxied.clone());
        }
    }
    http_client()
        .cloned()
        .map_err(|e| format!("HTTP client init failed: {}", e))
}

/// Send `request`, giving up after [`REQUEST_TIMEOUT`] with "Request
/// timeout". `error_context` names what the request was for, for every
/// other failure ("Failed to fetch books: …"). The response comes back as
/// it is, success or not: the status is the caller's to read.
pub async fn send_with_timeout(
    request: reqwest::RequestBuilder,
    error_context: &str,
) -> Result<reqwest::Response, String> {
    #[cfg(target_arch = "wasm32")]
    let response = {
        // The browser's fetch cannot be timed out through the client: the
        // request is raced against the clock.
        use futures::FutureExt;
        let request = request.send().fuse();
        let deadline = crate::timer::sleep(REQUEST_TIMEOUT).fuse();
        futures::pin_mut!(request, deadline);
        futures::select! {
            response = request => response,
            _ = deadline => return Err("Request timeout".to_string()),
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    let response = request.timeout(REQUEST_TIMEOUT).send().await;
    response.map_err(|e| {
        if e.is_timeout() {
            "Request timeout".to_string()
        } else {
            format!("Failed to {error_context}: {e}")
        }
    })
}

/// GET `url`: [`send_with_timeout`] around a GET (respects configured native proxy).
pub async fn get_with_timeout(url: &str, error_context: &str) -> Result<reqwest::Response, String> {
    let client = http_client_cloned()?;
    send_with_timeout(client.get(url), error_context).await
}
