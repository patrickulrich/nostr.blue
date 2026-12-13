//! Shared HTTP client with connection pooling and timeout.
//!
//! Consolidates the identical `http_client()` function previously duplicated
//! across 10 service modules. Provides a 15-second timeout on native platforms
//! (in the client) and on wasm (per request, in [`get_with_timeout`]: the
//! client there has no timeout of its own).

/// How long a request is given before it is given up on.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Returns a shared, lazily-initialized HTTP client.
///
/// On native platforms, [`REQUEST_TIMEOUT`] is configured on the client. On
/// WASM the client has no timeout of its own: [`get_with_timeout`] applies it
/// to each request.
pub(crate) fn http_client() -> Result<&'static reqwest::Client, &'static reqwest::Error> {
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
        let deadline = crate::platform::timer::sleep(REQUEST_TIMEOUT).fuse();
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

/// GET `url`: [`send_with_timeout`] around a GET.
pub async fn get_with_timeout(url: &str, error_context: &str) -> Result<reqwest::Response, String> {
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    send_with_timeout(client.get(url), error_context).await
}
