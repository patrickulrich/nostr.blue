//! Shared HTTP client with connection pooling and timeout.
//!
//! Consolidates the identical `http_client()` function previously duplicated
//! across 10 service modules. Provides a 15-second timeout on native platforms
//! (in the client) and on wasm (per request, in [`get_with_timeout`]: the
//! client there has no timeout of its own).
#![allow(clippy::disallowed_methods)] // Owns reqwest::Client construction so native proxy is honored everywhere.

/// How long a request is given before it is given up on.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Returns an HTTP client honoring the configured native SOCKS5/Tor proxy
/// (when set), falling back to a shared default pooled client.
///
/// On native platforms, [`REQUEST_TIMEOUT`] is configured on the client. On
/// WASM the client has no timeout of its own: [`get_with_timeout`] applies it
/// to each request.
pub fn http_client() -> Result<reqwest::Client, String> {
    http_client_cloned()
}

fn default_http_client() -> Result<&'static reqwest::Client, &'static reqwest::Error> {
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
enum ProxyClientState {
    Direct,
    Proxied(reqwest::Client),
    FailedClosed(String),
}

#[cfg(not(target_arch = "wasm32"))]
static PROXY_CLIENT: std::sync::LazyLock<std::sync::RwLock<ProxyClientState>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(ProxyClientState::Direct));

#[cfg(not(target_arch = "wasm32"))]
static PROXY_DOWNLOAD_CLIENT: std::sync::LazyLock<std::sync::RwLock<ProxyClientState>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(ProxyClientState::Direct));

#[cfg(not(target_arch = "wasm32"))]
static PROXY_STREAM_CLIENT: std::sync::LazyLock<std::sync::RwLock<ProxyClientState>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(ProxyClientState::Direct));

#[cfg(not(target_arch = "wasm32"))]
static PROXY_PRIVACY_CLIENT: std::sync::LazyLock<std::sync::RwLock<ProxyClientState>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(ProxyClientState::Direct));

/// Resolved native proxy configuration for WebSocket transports (e.g., Scruple Electrum WS)
/// that must route through SOCKS5h or fail closed without leaking clearnet DNS/traffic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Socks5ProxyTarget {
    Direct,
    Socks5h {
        host: String,
        port: u16,
        onion_only: bool,
    },
    /// An HTTP (non-SOCKS5) proxy is configured; raw WS sockets should fall back to proxied HTTP polling.
    NonSocksProxy,
    /// Proxy specification was invalid; callers MUST fail closed and never connect directly.
    FailedClosed(String),
}

#[cfg(not(target_arch = "wasm32"))]
static ACTIVE_SOCKS5_PROXY: std::sync::LazyLock<std::sync::RwLock<Socks5ProxyTarget>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Socks5ProxyTarget::Direct));

#[cfg(not(target_arch = "wasm32"))]
static FULL_PROXY_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Safe redirect policy for media and RSS downloads: max 5 redirects, rejecting
/// private/local hosts (SSRF), embedded credentials, and `https://` -> `http://`
/// scheme downgrades while permitting public `http://` -> `https://` and
/// `http://` -> `http://` podcast/enclosure redirects.
#[cfg(not(target_arch = "wasm32"))]
fn safe_download_redirect_policy(allow_onion_http: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("Too many redirects");
        }
        let had_https = attempt.previous().iter().any(|u| u.scheme() == "https");
        if had_https && attempt.url().scheme() == "http" {
            return attempt.error("Blocked insecure HTTPS-to-HTTP redirect downgrade");
        }
        let target = attempt.url().as_str();
        if let Err(reason) = nostrblue_protocol::validation::validate_public_media_download_url(
            target,
            allow_onion_http,
        ) {
            return attempt.error(format!("Blocked unsafe redirect target: {reason}"));
        }
        attempt.follow()
    })
}

#[cfg(feature = "mobile_platform")]
fn sync_android_okhttp_proxy(proxy_url: Option<&str>) {
    use jni::objects::JValue;
    let spec = proxy_url.unwrap_or("").to_string();
    let _ = crate::android_jni::with_attached_env(|env, context| {
        let class = crate::android_jni::main_activity_class(env, context)?;
        let j_spec = env.new_string(&spec).map_err(|e| e.to_string())?;
        env.call_static_method(
            class,
            "setOkHttpProxy",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&j_spec)],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn normalize_proxy_spec_for_reqwest(spec: &str) -> (bool, String) {
    if let Some(rest) = spec.strip_prefix("onion://") {
        (true, format!("socks5h://{rest}"))
    } else if let Some(rest) = spec.strip_prefix("socks5://") {
        // Always upgrade socks5:// -> socks5h:// so DNS resolution occurs on
        // the proxy rather than leaking clearnet queries from the host.
        (false, format!("socks5h://{rest}"))
    } else if spec.contains("://") {
        (false, spec.to_string())
    } else {
        (false, format!("socks5h://{spec}"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn build_proxy_for_spec(spec: &str) -> Result<reqwest::Proxy, String> {
    let (onion_only, normalized) = normalize_proxy_spec_for_reqwest(spec);
    let parsed = reqwest::Url::parse(&normalized)
        .map_err(|e| format!("Invalid proxy URL '{spec}': {e}"))?;
    if parsed.host_str().is_none() || parsed.port().is_none() {
        return Err(format!("Proxy URL '{spec}' must include both host and port"));
    }
    if onion_only {
        let proxy_target = normalized;
        Ok(reqwest::Proxy::custom(move |url| {
            if url.host_str().is_some_and(|h| h.ends_with(".onion")) {
                Some(proxy_target.clone())
            } else {
                None
            }
        }))
    } else {
        reqwest::Proxy::all(&normalized)
            .map_err(|e| format!("Invalid proxy URL '{spec}': {e}"))
    }
}

/// Configure (or clear) the native SOCKS5/HTTP proxy used by [`http_client`],
/// [`http_client_cloned`], [`download_http_client`], and [`get_with_timeout`].
///
/// Supports `socks5h://host:port`, `socks5://host:port` (upgraded to `socks5h://`),
/// `http://host:port`, bare `host:port` (treated as `socks5h://host:port`), and
/// `onion://host:port` (routes `.onion` HTTP requests through SOCKS5h while
/// leaving clearnet direct). Fails **closed** when given an invalid non-empty
/// proxy specification so traffic never silently falls back to direct clearnet.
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
        match raw {
            None => {
                *PROXY_CLIENT.write().unwrap_or_else(|e| e.into_inner()) = ProxyClientState::Direct;
                *PROXY_DOWNLOAD_CLIENT
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = ProxyClientState::Direct;
                *PROXY_STREAM_CLIENT
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = ProxyClientState::Direct;
                *PROXY_PRIVACY_CLIENT
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = ProxyClientState::Direct;
                *ACTIVE_SOCKS5_PROXY
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = Socks5ProxyTarget::Direct;
                FULL_PROXY_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                #[cfg(feature = "mobile_platform")]
                sync_android_okhttp_proxy(None);
                Ok(())
            }
            Some(spec) => {
                let is_onion_only = spec.starts_with("onion://");
                let (_, normalized_spec) = normalize_proxy_spec_for_reqwest(spec);
                let socks_target = reqwest::Url::parse(&normalized_spec).ok().and_then(|u| {
                    let scheme = u.scheme();
                    if scheme == "socks5h" || scheme == "socks5" {
                        Some(Socks5ProxyTarget::Socks5h {
                            host: u.host_str()?.to_string(),
                            port: u.port()?,
                            onion_only: is_onion_only,
                        })
                    } else {
                        Some(Socks5ProxyTarget::NonSocksProxy)
                    }
                });
                let build_res = (|| -> Result<(reqwest::Client, reqwest::Client, reqwest::Client, reqwest::Client), String> {
                    let proxy = build_proxy_for_spec(spec)?;
                    let built = reqwest::Client::builder()
                        .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                        .timeout(REQUEST_TIMEOUT)
                        .redirect(reqwest::redirect::Policy::none())
                        .proxy(proxy)
                        .build()
                        .map_err(|e| format!("Failed to build proxied HTTP client: {e}"))?;
                    let dl_proxy = build_proxy_for_spec(spec)?;
                    let built_dl = reqwest::Client::builder()
                        .connect_timeout(std::time::Duration::from_secs(30))
                        .read_timeout(std::time::Duration::from_secs(30))
                        .redirect(safe_download_redirect_policy(true))
                        .proxy(dl_proxy)
                        .build()
                        .map_err(|e| {
                            format!("Failed to build proxied download HTTP client: {e}")
                        })?;
                    let stream_proxy = build_proxy_for_spec(spec)?;
                    let built_stream = reqwest::Client::builder()
                        .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                        .connect_timeout(std::time::Duration::from_secs(30))
                        .read_timeout(std::time::Duration::from_secs(60))
                        .redirect(reqwest::redirect::Policy::none())
                        .proxy(stream_proxy)
                        .build()
                        .map_err(|e| {
                            format!("Failed to build proxied streaming HTTP client: {e}")
                        })?;
                    let privacy_proxy = build_proxy_for_spec(spec)?;
                    let built_privacy = reqwest::Client::builder()
                        .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                        .timeout(REQUEST_TIMEOUT)
                        .redirect(reqwest::redirect::Policy::none())
                        .pool_max_idle_per_host(0)
                        .proxy(privacy_proxy)
                        .build()
                        .map_err(|e| {
                            format!("Failed to build proxied privacy HTTP client: {e}")
                        })?;
                    Ok((built, built_dl, built_stream, built_privacy))
                })();
                match build_res {
                    Ok((built, built_dl, built_stream, built_privacy)) => {
                        *PROXY_CLIENT.write().unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::Proxied(built);
                        *PROXY_DOWNLOAD_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::Proxied(built_dl);
                        *PROXY_STREAM_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::Proxied(built_stream);
                        *PROXY_PRIVACY_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::Proxied(built_privacy);
                        *ACTIVE_SOCKS5_PROXY
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            socks_target.unwrap_or(Socks5ProxyTarget::NonSocksProxy);
                        FULL_PROXY_ACTIVE
                            .store(!is_onion_only, std::sync::atomic::Ordering::SeqCst);
                        #[cfg(feature = "mobile_platform")]
                        sync_android_okhttp_proxy(Some(spec));
                        Ok(())
                    }
                    Err(err) => {
                        // Fail CLOSED on any non-empty invalid proxy spec so
                        // subsequent requests never leak over direct clearnet.
                        *PROXY_CLIENT.write().unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::FailedClosed(err.clone());
                        *PROXY_DOWNLOAD_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::FailedClosed(err.clone());
                        *PROXY_STREAM_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::FailedClosed(err.clone());
                        *PROXY_PRIVACY_CLIENT
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            ProxyClientState::FailedClosed(err.clone());
                        *ACTIVE_SOCKS5_PROXY
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) =
                            Socks5ProxyTarget::FailedClosed(err.clone());
                        FULL_PROXY_ACTIVE
                            .store(!is_onion_only, std::sync::atomic::Ordering::SeqCst);
                        #[cfg(feature = "mobile_platform")]
                        sync_android_okhttp_proxy(Some(spec));
                        Err(err)
                    }
                }
            }
        }
    }
}

/// Return a cloned [`reqwest::Client`] honoring the active native proxy (when
/// configured), failing closed if a configured proxy is invalid, or falling
/// back to the shared default client when no proxy is configured.
pub fn http_client_cloned() -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match &*PROXY_CLIENT.read().unwrap_or_else(|e| e.into_inner()) {
            ProxyClientState::Proxied(proxied) => return Ok(proxied.clone()),
            ProxyClientState::FailedClosed(reason) => {
                return Err(format!("Proxy misconfigured — failing closed: {reason}"));
            }
            ProxyClientState::Direct => {}
        }
    }
    default_http_client()
        .cloned()
        .map_err(|e| format!("HTTP client init failed: {}", e))
}

/// Return a streaming media download [`reqwest::Client`] (30s connect/read stall
/// timeouts, no hard total deadline) that honors the active native proxy and
/// fails closed when the proxy is misconfigured.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_http_client() -> Result<reqwest::Client, String> {
    match &*PROXY_DOWNLOAD_CLIENT
        .read()
        .unwrap_or_else(|e| e.into_inner())
    {
        ProxyClientState::Proxied(proxied) => return Ok(proxied.clone()),
        ProxyClientState::FailedClosed(reason) => {
            return Err(format!("Proxy misconfigured — failing closed: {reason}"));
        }
        ProxyClientState::Direct => {}
    }
    static DEFAULT_DL: std::sync::OnceLock<Result<reqwest::Client, reqwest::Error>> =
        std::sync::OnceLock::new();
    match DEFAULT_DL.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(30))
            .read_timeout(std::time::Duration::from_secs(30))
            .redirect(safe_download_redirect_policy(false))
            .build()
    }) {
        Ok(client) => Ok(client.clone()),
        Err(e) => Err(format!("Download HTTP client init failed: {e}")),
    }
}

/// Return a long-lived streaming [`reqwest::Client`] suitable for SSE streams
/// (e.g., AI chat completions).
///
/// On native targets this uses 30s connect + 60s chunk-read stall timeouts
/// with NO hard total-request ceiling, disables redirects, and honors the
/// active SOCKS5/Tor proxy (failing closed when misconfigured). On WASM it
/// returns the standard fetch-backed client.
pub fn streaming_http_client() -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match &*PROXY_STREAM_CLIENT
            .read()
            .unwrap_or_else(|e| e.into_inner())
        {
            ProxyClientState::Proxied(proxied) => return Ok(proxied.clone()),
            ProxyClientState::FailedClosed(reason) => {
                return Err(format!("Proxy misconfigured — failing closed: {reason}"));
            }
            ProxyClientState::Direct => {}
        }
        static DEFAULT_STREAM: std::sync::OnceLock<Result<reqwest::Client, reqwest::Error>> =
            std::sync::OnceLock::new();
        match DEFAULT_STREAM.get_or_init(|| {
            reqwest::Client::builder()
                .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                .connect_timeout(std::time::Duration::from_secs(30))
                .read_timeout(std::time::Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()
        }) {
            Ok(client) => Ok(client.clone()),
            Err(e) => Err(format!("Streaming HTTP client init failed: {e}")),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        http_client_cloned()
    }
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
            // Strip the URL so sensitive query-string bearer tokens (e.g. Cashu
            // tokens on GET endpoints) never leak into error banners or logs.
            format!("Failed to {error_context}: {}", e.without_url())
        }
    })
}

/// GET `url`: [`send_with_timeout`] around a GET (respects configured native proxy).
pub async fn get_with_timeout(url: &str, error_context: &str) -> Result<reqwest::Response, String> {
    let client = http_client_cloned()?;
    send_with_timeout(client.get(url), error_context).await
}

/// Read an HTTP response body into memory while enforcing a hard byte ceiling.
///
/// On native targets this streams chunk-by-chunk and aborts as soon as the
/// ceiling would be exceeded; on WASM (`reqwest` without `chunk()`) it rejects
/// oversized `Content-Length` headers upfront and validates the decoded length.
pub async fn read_response_bytes_bounded(
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64 {
            return Err(format!(
                "Response exceeds maximum allowed size ({len} > {max_bytes} bytes)"
            ));
        }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut out = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Failed to read response body: {}", e.without_url()))?
        {
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(format!(
                    "Response exceeded maximum allowed size ({max_bytes} bytes)"
                ));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Failed to read response body: {}", e.without_url()))?;
        if bytes.len() > max_bytes {
            return Err(format!(
                "Response exceeded maximum allowed size ({} > {max_bytes} bytes)",
                bytes.len()
            ));
        }
        Ok(bytes.to_vec())
    }
}

/// Return a connection-isolated HTTP client (`pool_max_idle_per_host(0)`, redirects disabled)
/// honoring the configured native SOCKS5/Tor proxy and failing closed when invalid.
/// Prevents TCP/TLS keep-alive socket correlation across privacy-sensitive eCash calls
/// (`/v1/mint`, `/v1/swap`, `/v1/checkstate`, `/v1/restore`).
pub fn privacy_http_client() -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match &*PROXY_PRIVACY_CLIENT
            .read()
            .unwrap_or_else(|e| e.into_inner())
        {
            ProxyClientState::Proxied(proxied) => return Ok(proxied.clone()),
            ProxyClientState::FailedClosed(reason) => {
                return Err(format!("Proxy misconfigured — failing closed: {reason}"));
            }
            ProxyClientState::Direct => {}
        }
        static DEFAULT_PRIVACY: std::sync::OnceLock<Result<reqwest::Client, reqwest::Error>> =
            std::sync::OnceLock::new();
        match DEFAULT_PRIVACY.get_or_init(|| {
            reqwest::Client::builder()
                .user_agent("Mozilla/5.0 (compatible; NostrBlueBot/1.0)")
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .pool_max_idle_per_host(0)
                .build()
        }) {
            Ok(client) => Ok(client.clone()),
            Err(e) => Err(format!("Privacy HTTP client init failed: {e}")),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        http_client_cloned()
    }
}

/// Inspect the active native SOCKS5/Tor proxy configuration for WebSocket transports.
pub fn active_socks5_proxy() -> Socks5ProxyTarget {
    #[cfg(target_arch = "wasm32")]
    {
        Socks5ProxyTarget::Direct
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        ACTIVE_SOCKS5_PROXY
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Whether a native SOCKS5/HTTP proxy is currently configured (including `.onion`-only
/// and fail-closed invalid configurations).
pub fn is_proxy_active() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        !matches!(
            *PROXY_CLIENT.read().unwrap_or_else(|e| e.into_inner()),
            ProxyClientState::Direct
        )
    }
}

/// Whether a full-traffic native SOCKS5/Tor proxy is active (excludes `.onion`-only mode).
///
/// Used to fail closed on silent clearnet metadata leaks (centralized third-party
/// stats/discovery APIs, automatic background NIP-05/LNURL probing, and direct
/// UDP WebTransport audio sessions that bypass TCP SOCKS5 proxies).
pub fn is_full_proxy_active() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        FULL_PROXY_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Validate a remote outbound HTTP(S) URL against SSRF, embedded credentials,
/// and scheme downgrade. Allows `http://*.onion` only when `allow_onion_http`
/// is true AND a native proxy is currently configured.
pub fn validate_outbound_url(raw: &str, allow_onion_http: bool) -> Result<reqwest::Url, String> {
    nostrblue_protocol::validation::validate_public_outbound_url(
        raw,
        allow_onion_http && is_proxy_active(),
    )
}

/// Validate a remote media/feed download URL (podcast RSS, chapters, transcripts,
/// enclosures) against SSRF and embedded credentials while permitting public
/// clearnet `http://` URLs.
pub fn validate_media_download_url(
    raw: &str,
    allow_onion_http: bool,
) -> Result<reqwest::Url, String> {
    nostrblue_protocol::validation::validate_public_media_download_url(
        raw,
        allow_onion_http && is_proxy_active(),
    )
}

/// Return an HTTP client that safely follows up to 5 public-host redirects
/// (forbidding SSRF targets and HTTPS-to-HTTP downgrades) and honors the active
/// native proxy. On WASM, returns the standard fetch-backed client.
pub fn redirect_following_http_client() -> Result<reqwest::Client, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        download_http_client()
    }
    #[cfg(target_arch = "wasm32")]
    {
        http_client_cloned()
    }
}

/// Read an HTTP response body as UTF-8 text while enforcing a hard byte ceiling.
pub async fn read_response_text_bounded(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_response_bytes_bounded(resp, max_bytes).await?;
    String::from_utf8(bytes).map_err(|e| format!("Response body is not valid UTF-8: {e}"))
}

/// Read and deserialize an HTTP JSON response body while enforcing a hard byte ceiling.
pub async fn read_response_json_bounded<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let bytes = read_response_bytes_bounded(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Failed to parse JSON response: {e}"))
}
